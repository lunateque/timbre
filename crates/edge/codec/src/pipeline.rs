//! End-to-end streaming transcode pipeline (`decode -> downmix -> resample -> encode`).

use std::fs::File;
use std::time::Duration;

use timbre_kernel::Fallible;
use timbre_kernel::media::TargetCodec;

use crate::decode::{AudioFileDecoder, probe_for_offset, samples_to_duration};
use crate::dsp::{
    choose_output_bitrate, choose_output_channels, choose_output_rate, downmix_interleaved,
};
use crate::encode_aac::StreamingAacEncoder;
use crate::encode_mp3::{StreamingMp3Encoder, plan_cbr_mp3};
use crate::encode_opus::{StreamingOpusEncoder, audio_pre_skip, plan_cbr_opus};
use crate::resample::{Resampler, exact_output_frames};

const MAX_EXACT_DURATION_SECS: u64 = 24 * 60 * 60;

fn bounded_expected_out(remaining_in: u64, in_rate: u32, out_rate: u32) -> Option<u64> {
    if in_rate == 0 || remaining_in / u64::from(in_rate) > MAX_EXACT_DURATION_SECS {
        return None;
    }
    Some(exact_output_frames(remaining_in, in_rate, out_rate))
}

/// Configuration for probing or running a streaming transcode.
#[derive(Clone, Debug)]
pub struct TranscodeConfig {
    /// Target output codec.
    pub target: TargetCodec,
    /// Target bitrate in kbps (normalized/clamped to legal codec range).
    pub bitrate_kbps: u32,
    /// Optional client sample-rate ceiling in Hz.
    pub max_sample_rate: Option<u32>,
    /// Optional client channel ceiling (`1..=2`).
    pub max_channels: Option<u8>,
    /// Start offset into the source track.
    pub time_offset: Duration,
    /// Compute an exact `Content-Length` when supported (`Opus` CBR and `Mp3` CBR).
    pub estimate_content_length: bool,
    /// Container format hint (e.g. `"flac"`, `"mp3"`, `"mp4"`, `"ogg"`).
    pub container_hint: String,
    /// Codec hint (e.g. `"flac"`, `"opus"`, `"aac"`).
    pub codec_hint: String,
}

/// Output stream properties determined before or at the start of transcoding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProbeInfo {
    /// HTTP MIME type for the encoded stream.
    pub mime: &'static str,
    /// Exact total byte length when known (never set for AAC).
    pub content_length: Option<u64>,
    /// Encoded output sample rate in Hz.
    pub output_sample_rate: u32,
    /// Encoded output channel count (`1..=2`).
    pub output_channels: u8,
    /// Effective output bitrate in kbps after codec clamping/rounding.
    pub output_bitrate_kbps: u32,
    /// Actual start offset into the source track after container seeking.
    pub actual_start: Duration,
}

/// Output of one blocking pipeline step.
#[derive(Debug)]
pub struct StepResult {
    /// Encoded bytes ready for delivery (may be empty only when `eof == true`).
    pub bytes: Vec<u8>,
    /// `true` once the encoder has been finalized and no more bytes remain.
    pub eof: bool,
    /// `true` if an exact-length backstop had to pad or cut a lying input container.
    pub length_mismatch: bool,
}

/// Probe container headers and predict exact output parameters without decoding
/// audio (used for `HEAD` requests).
///
/// # Errors
/// Returns `codec.io`, `codec.unsupported`, or `codec.invalid`.
pub fn probe_head_only(file: File, cfg: &TranscodeConfig) -> Fallible<ProbeInfo> {
    let need_exact = cfg.estimate_content_length && !matches!(cfg.target, TargetCodec::Aac);
    let probed = probe_for_offset(file, &cfg.container_hint, cfg.time_offset, need_exact)?;

    let out_rate = choose_output_rate(probed.sample_rate, cfg.target, cfg.max_sample_rate);
    let out_channels = choose_output_channels(probed.channels, cfg.max_channels);
    let out_bitrate = choose_output_bitrate(
        cfg.target,
        Some(cfg.bitrate_kbps),
        cfg.bitrate_kbps,
        out_rate,
        out_channels,
    );

    let content_length = if need_exact {
        if let Some(total_in) = probed.total_samples {
            let remaining_in = total_in.saturating_sub(probed.actual_start_sample);
            match bounded_expected_out(remaining_in, probed.sample_rate, out_rate) {
                Some(expected_out) => match cfg.target {
                    TargetCodec::Opus => {
                        let pre_skip = audio_pre_skip(out_channels)?;
                        plan_cbr_opus(expected_out, pre_skip, out_bitrate)
                            .map(|(_, _, bytes)| bytes)
                    }
                    TargetCodec::Mp3 => {
                        let (_, bytes) =
                            plan_cbr_mp3(expected_out, out_rate, out_channels, out_bitrate)?;
                        Some(bytes)
                    }
                    TargetCodec::Aac => None,
                },
                None => None,
            }
        } else {
            None
        }
    } else {
        None
    };

    Ok(ProbeInfo {
        mime: cfg.target.mime(),
        content_length,
        output_sample_rate: out_rate,
        output_channels: out_channels,
        output_bitrate_kbps: out_bitrate,
        actual_start: samples_to_duration(probed.actual_start_sample, probed.sample_rate),
    })
}

enum StreamingEncoder {
    Opus(Box<StreamingOpusEncoder>),
    Mp3(Box<StreamingMp3Encoder>),
    Aac(Box<StreamingAacEncoder>),
}

impl StreamingEncoder {
    fn push_pcm(&mut self, interleaved: &[f32], out: &mut Vec<u8>) -> Fallible<()> {
        match self {
            Self::Opus(e) => e.push_pcm(interleaved, out),
            Self::Mp3(e) => e.push_pcm(interleaved, out),
            Self::Aac(e) => e.push_pcm(interleaved, out),
        }
    }

    fn finish(&mut self, out: &mut Vec<u8>) -> Fallible<()> {
        match self {
            Self::Opus(e) => e.finish(out),
            Self::Mp3(e) => e.finish(out),
            Self::Aac(e) => e.finish(out),
        }
    }

    fn at_exact_limit(&self) -> bool {
        match self {
            Self::Opus(e) => e.at_exact_limit(),
            Self::Mp3(e) => e.at_exact_limit(),
            Self::Aac(_) => false,
        }
    }

    fn length_mismatch(&self) -> bool {
        match self {
            Self::Opus(e) => e.length_mismatch(),
            Self::Mp3(e) => e.length_mismatch(),
            Self::Aac(_) => false,
        }
    }
}

/// Step-driven streaming transcode pipeline (`Send + 'static`).
pub struct TranscodePipeline {
    decoder: AudioFileDecoder,
    in_channels: usize,
    out_channels: usize,
    resampler: Option<Resampler>,
    encoder: StreamingEncoder,
    decoded_buf: Vec<f32>,
    downmix_buf: Vec<f32>,
    resample_buf: Vec<f32>,
    out_buf: Vec<u8>,
    eof: bool,
    reported_mismatch: bool,
}

impl TranscodePipeline {
    /// Open the source file, validate limits, seek, plan exact length if requested,
    /// and encode the first chunk eagerly.
    ///
    /// # Errors
    /// Returns `codec.io`, `codec.unsupported`, `codec.invalid`, `codec.unseekable`, or `codec.encode`.
    pub fn open_and_prime(
        file: File,
        cfg: &TranscodeConfig,
        target_chunk_bytes: usize,
    ) -> Fallible<(ProbeInfo, Self, StepResult)> {
        let need_exact = cfg.estimate_content_length && !matches!(cfg.target, TargetCodec::Aac);
        let decoder =
            AudioFileDecoder::open(file, &cfg.container_hint, cfg.time_offset, need_exact)?;

        let in_rate = decoder.sample_rate();
        let in_channels = decoder.channels();
        let out_rate = choose_output_rate(in_rate, cfg.target, cfg.max_sample_rate);
        let out_channels = choose_output_channels(in_channels, cfg.max_channels);
        let out_bitrate = choose_output_bitrate(
            cfg.target,
            Some(cfg.bitrate_kbps),
            cfg.bitrate_kbps,
            out_rate,
            out_channels,
        );

        let expected_out = if need_exact {
            decoder.total_samples().and_then(|total| {
                let remaining = total.saturating_sub(decoder.actual_start_sample());
                bounded_expected_out(remaining, in_rate, out_rate)
            })
        } else {
            None
        };

        let mut out_buf = Vec::with_capacity(target_chunk_bytes.max(4096));
        let (encoder, content_length) = match cfg.target {
            TargetCodec::Opus => {
                let pre_skip = audio_pre_skip(out_channels)?;
                let exact = expected_out.and_then(|n| plan_cbr_opus(n, pre_skip, out_bitrate));
                let (exact_target, content_length) = match exact {
                    Some((k, g, bytes)) => (Some((k, g)), Some(bytes)),
                    None => (None, None),
                };
                let serial = derive_serial(in_rate, out_channels, out_bitrate, cfg.time_offset);
                let enc = StreamingOpusEncoder::new(
                    out_channels,
                    in_rate,
                    out_bitrate,
                    exact_target,
                    serial,
                    &mut out_buf,
                )?;
                (StreamingEncoder::Opus(Box::new(enc)), content_length)
            }
            TargetCodec::Mp3 => {
                let (target_frames, content_length) = match expected_out {
                    Some(n) => {
                        let (k, bytes) = plan_cbr_mp3(n, out_rate, out_channels, out_bitrate)?;
                        (Some(k), Some(bytes))
                    }
                    None => (None, None),
                };
                let enc =
                    StreamingMp3Encoder::new(out_rate, out_channels, out_bitrate, target_frames)?;
                (StreamingEncoder::Mp3(Box::new(enc)), content_length)
            }
            TargetCodec::Aac => {
                let enc = StreamingAacEncoder::new(out_rate, out_channels, out_bitrate);
                (StreamingEncoder::Aac(Box::new(enc)), None)
            }
        };

        let resampler = if in_rate == out_rate {
            None
        } else {
            Some(Resampler::new(in_rate, out_rate, out_channels)?)
        };

        let probe = ProbeInfo {
            mime: cfg.target.mime(),
            content_length,
            output_sample_rate: out_rate,
            output_channels: out_channels,
            output_bitrate_kbps: out_bitrate,
            actual_start: samples_to_duration(decoder.actual_start_sample(), in_rate),
        };

        let mut pipeline = Self {
            decoder,
            in_channels: usize::from(in_channels),
            out_channels: usize::from(out_channels),
            resampler,
            encoder,
            decoded_buf: Vec::new(),
            downmix_buf: Vec::new(),
            resample_buf: Vec::new(),
            out_buf,
            eof: false,
            reported_mismatch: false,
        };

        let first = pipeline.next_step(target_chunk_bytes)?;
        Ok((probe, pipeline, first))
    }

    /// Decode and encode until at least `target_bytes` are buffered or EOF is reached.
    ///
    /// # Errors
    /// Returns `codec.io`, `codec.invalid`, or `codec.encode`.
    pub fn next_step(&mut self, target_bytes: usize) -> Fallible<StepResult> {
        let goal = target_bytes.max(1);
        if self.eof {
            let bytes = std::mem::take(&mut self.out_buf);
            return Ok(StepResult {
                bytes,
                eof: true,
                length_mismatch: false,
            });
        }

        while self.out_buf.len() < goal {
            let got_pcm = self.decoder.read_next_pcm(&mut self.decoded_buf)?;
            if !got_pcm {
                self.finish_stream()?;
                break;
            }
            if self.encoder.at_exact_limit() {
                // Source yielded more audio than its header promised: push once to trigger
                // mismatch flag, then finalize cleanly at the exact packet/frame budget.
                downmix_interleaved(
                    &self.decoded_buf,
                    self.in_channels,
                    self.out_channels,
                    &mut self.downmix_buf,
                );
                self.encoder
                    .push_pcm(&self.downmix_buf, &mut self.out_buf)?;
                self.finish_stream()?;
                break;
            }
            downmix_interleaved(
                &self.decoded_buf,
                self.in_channels,
                self.out_channels,
                &mut self.downmix_buf,
            );
            if let Some(resampler) = &mut self.resampler {
                self.resample_buf.clear();
                resampler.process(&self.downmix_buf, &mut self.resample_buf);
                if !self.resample_buf.is_empty() {
                    self.encoder
                        .push_pcm(&self.resample_buf, &mut self.out_buf)?;
                }
            } else {
                self.encoder
                    .push_pcm(&self.downmix_buf, &mut self.out_buf)?;
            }
        }

        let mismatch_now = self.encoder.length_mismatch() && !self.reported_mismatch;
        if mismatch_now {
            self.reported_mismatch = true;
        }
        let bytes = std::mem::take(&mut self.out_buf);
        Ok(StepResult {
            bytes,
            eof: self.eof,
            length_mismatch: mismatch_now,
        })
    }

    fn finish_stream(&mut self) -> Fallible<()> {
        if let Some(resampler) = &mut self.resampler {
            self.resample_buf.clear();
            resampler.finish(&mut self.resample_buf);
            if !self.resample_buf.is_empty() {
                self.encoder
                    .push_pcm(&self.resample_buf, &mut self.out_buf)?;
            }
        }
        self.encoder.finish(&mut self.out_buf)?;
        self.eof = true;
        Ok(())
    }
}

fn derive_serial(in_rate: u32, out_channels: u8, out_bitrate: u32, offset: Duration) -> u32 {
    let mut h = 0x811c_9dc5u32;
    for word in [
        in_rate,
        u32::from(out_channels),
        out_bitrate,
        u32::try_from(offset.as_secs() & 0xFFFF_FFFF).unwrap_or(0),
    ] {
        h ^= word;
        h = h.wrapping_mul(0x0100_0193);
    }
    if h == 0 { 1 } else { h }
}

const _: fn() = || {
    fn assert_send<T: Send + 'static>() {}
    assert_send::<TranscodePipeline>();
};
