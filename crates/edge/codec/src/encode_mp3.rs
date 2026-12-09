//! Streaming CBR MP3 encoder built directly on `rusty_mp3::Mp3Encode`.
//!
//! Avoids whole-file buffering by flushing the bit reservoir in bounded chunks
//! (4 frames first for low TTFB, then 38 frames ~1 s) for MPEG-1 CBR <= 256 kbps,
//! and using reservoir-free `encode_frame` for 320 kbps and MPEG-2/2.5. Never
//! writes a 0-frame Xing/Info header.

use rusty_mp3::Mp3Encode;
use rusty_mp3::frame::ChannelMode;
use rusty_mp3::header::{FrameHeader, MpegVersion};
use timbre_kernel::Fallible;
use timbre_kernel::media::TargetCodec;

use crate::dsp::{choose_output_bitrate, sanitize};
use crate::failures;

const FIRST_RESERVOIR_FLUSH_FRAMES: usize = 4;
const STEADY_RESERVOIR_FLUSH_FRAMES: usize = 38;
const RESERVOIR_GAIN: f32 = 0.2;
const MAX_EXACT_PAD_FRAMES: u64 = 500; // ~13 s at 44.1/48 kHz (<= 520 KiB)

/// Single guard selecting chunked bit reservoir vs reservoir-free encoding.
pub(crate) fn use_chunked_reservoir(header: &FrameHeader) -> bool {
    header.version == MpegVersion::V1 && header.bitrate_kbps <= 256
}

/// Build the CBR Layer III frame header (`padding = false`, bitrate rounded down).
pub(crate) fn build_mp3_header(
    sample_rate: u32,
    channels: u8,
    requested_kbps: u32,
) -> Fallible<FrameHeader> {
    let version = match sample_rate {
        32_000 | 44_100 | 48_000 => MpegVersion::V1,
        16_000 | 22_050 | 24_000 => MpegVersion::V2,
        8_000 | 11_025 | 12_000 => MpegVersion::V2_5,
        _ => {
            return Err(failures::unsupported(format!(
                "unsupported MP3 sample rate: {sample_rate}"
            )));
        }
    };
    let bitrate_kbps = choose_output_bitrate(
        TargetCodec::Mp3,
        Some(requested_kbps),
        requested_kbps,
        sample_rate,
        channels,
    );
    let channel_mode = if channels >= 2 {
        ChannelMode::Stereo
    } else {
        ChannelMode::Mono
    };
    Ok(FrameHeader {
        version,
        crc_protected: false,
        bitrate_kbps,
        sample_rate,
        padding: false,
        channel_mode,
        copyright: false,
        original: true,
        emphasis: 0,
    })
}

/// Exact MP3 frame count and total byte size for `expected_samples` output PCM frames.
///
/// # Errors
/// Returns `codec.unsupported` for unsupported sample rates or `codec.encode` on overflow.
pub fn plan_cbr_mp3(
    expected_samples: u64,
    sample_rate: u32,
    channels: u8,
    requested_kbps: u32,
) -> Fallible<(u64, u64)> {
    let header = build_mp3_header(sample_rate, channels, requested_kbps)?;
    if expected_samples == 0 {
        return Ok((0, 0));
    }
    let spf = u64::try_from(header.version.samples_per_frame())
        .map_err(|_| failures::encode("mp3 samples_per_frame overflow"))?;
    let frame_bytes = u64::try_from(header.frame_size())
        .map_err(|_| failures::encode("mp3 frame_size overflow"))?;
    let frames = expected_samples.div_ceil(spf);
    let bytes = frames
        .checked_mul(frame_bytes)
        .ok_or_else(|| failures::encode("mp3 total length overflow"))?;
    Ok((frames, bytes))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReservoirState {
    Disabled,
    FirstFlush,
    Steady,
}

/// Streaming CBR MP3 encoder with optional exact-length backstop.
pub(crate) struct StreamingMp3Encoder {
    encoder: Mp3Encode,
    header: FrameHeader,
    channels: usize,
    samples_per_frame: usize,
    reservoir: ReservoirState,
    banked_frames: usize,
    target_frames: Option<u64>,
    emitted_frames: u64,
    length_mismatch: bool,
    pending_pcm: Vec<f32>,
    planar_l: Vec<f32>,
    planar_r: Vec<f32>,
    finished: bool,
}

impl StreamingMp3Encoder {
    /// Create a streaming MP3 encoder for `sample_rate`, `channels` (`1..=2`), and `bitrate_kbps`.
    pub(crate) fn new(
        sample_rate: u32,
        channels: u8,
        bitrate_kbps: u32,
        target_frames: Option<u64>,
    ) -> Fallible<Self> {
        let header = build_mp3_header(sample_rate, channels, bitrate_kbps)?;
        let spf = header.version.samples_per_frame();
        let ch = header.channel_mode.channels();
        let reservoir = if use_chunked_reservoir(&header) {
            ReservoirState::FirstFlush
        } else {
            ReservoirState::Disabled
        };
        Ok(Self {
            encoder: Mp3Encode::new(),
            header,
            channels: ch,
            samples_per_frame: spf,
            reservoir,
            banked_frames: 0,
            target_frames,
            emitted_frames: 0,
            length_mismatch: false,
            pending_pcm: Vec::with_capacity(spf * ch * 2),
            planar_l: vec![0.0f32; spf],
            planar_r: vec![0.0f32; spf],
            finished: false,
        })
    }

    pub(crate) fn push_pcm(&mut self, interleaved: &[f32], out: &mut Vec<u8>) -> Fallible<()> {
        if self.finished || interleaved.is_empty() {
            return Ok(());
        }
        let frames = interleaved.len() / self.channels;
        if frames == 0 {
            return Ok(());
        }
        let sample_count = frames * self.channels;
        if let Some(slice) = interleaved.get(..sample_count) {
            self.pending_pcm.extend_from_slice(slice);
        }
        self.drain_full_frames(out)
    }

    pub(crate) fn finish(&mut self, out: &mut Vec<u8>) -> Fallible<()> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;

        if !self.pending_pcm.is_empty() {
            if self.at_exact_limit() {
                self.length_mismatch = true;
                self.pending_pcm.clear();
            } else {
                let block_samples = self.samples_per_frame * self.channels;
                self.pending_pcm.resize(block_samples, 0.0);
                self.drain_full_frames(out)?;
            }
        }

        if let Some(target_k) = self.target_frames
            && self.emitted_frames < target_k
        {
            let shortfall = target_k - self.emitted_frames;
            if shortfall > MAX_EXACT_PAD_FRAMES {
                return Err(failures::invalid(
                    "container duration mismatch exceeds MP3 padding cap",
                ));
            }
            self.length_mismatch = true;
            self.planar_l.fill(0.0);
            self.planar_r.fill(0.0);
            while self.emitted_frames < target_k {
                self.encode_planar_frame(out)?;
            }
        }

        if self.reservoir != ReservoirState::Disabled && self.banked_frames > 0 {
            out.extend_from_slice(&self.encoder.finish_reservoir());
            self.banked_frames = 0;
        }
        Ok(())
    }

    pub(crate) const fn length_mismatch(&self) -> bool {
        self.length_mismatch
    }

    pub(crate) fn at_exact_limit(&self) -> bool {
        self.target_frames
            .is_some_and(|target| self.emitted_frames >= target)
    }

    fn drain_full_frames(&mut self, out: &mut Vec<u8>) -> Fallible<()> {
        let block_samples = self.samples_per_frame * self.channels;
        let mut consumed = 0usize;
        while self.pending_pcm.len().saturating_sub(consumed) >= block_samples {
            if self.at_exact_limit() {
                self.length_mismatch = true;
                self.pending_pcm.clear();
                return Ok(());
            }
            if let Some(slice) = self.pending_pcm.get(consumed..consumed + block_samples) {
                deinterleave_block(slice, self.channels, &mut self.planar_l, &mut self.planar_r);
                self.encode_planar_frame(out)?;
            }
            consumed += block_samples;
        }
        if consumed > 0 {
            self.pending_pcm.drain(..consumed);
        }
        Ok(())
    }

    fn encode_planar_frame(&mut self, out: &mut Vec<u8>) -> Fallible<()> {
        let slices_mono = [self.planar_l.as_slice()];
        let slices_stereo = [self.planar_l.as_slice(), self.planar_r.as_slice()];
        let block: &[&[f32]] = if self.channels == 1 {
            &slices_mono
        } else {
            &slices_stereo
        };
        if self.reservoir == ReservoirState::Disabled {
            let frame = self
                .encoder
                .encode_frame(&self.header, block, None)
                .map_err(|e| failures::encode(format!("mp3 encode: {e}")))?;
            out.extend_from_slice(&frame);
        } else {
            self.encoder
                .encode_frame_reservoir(&self.header, block, RESERVOIR_GAIN);
            self.banked_frames += 1;
            let limit = if self.reservoir == ReservoirState::FirstFlush {
                FIRST_RESERVOIR_FLUSH_FRAMES
            } else {
                STEADY_RESERVOIR_FLUSH_FRAMES
            };
            if self.banked_frames >= limit {
                out.extend_from_slice(&self.encoder.finish_reservoir());
                self.banked_frames = 0;
                self.reservoir = ReservoirState::Steady;
            }
        }
        self.emitted_frames = self.emitted_frames.saturating_add(1);
        Ok(())
    }
}

fn deinterleave_block(
    interleaved: &[f32],
    channels: usize,
    planar_l: &mut [f32],
    planar_r: &mut [f32],
) {
    if channels == 1 {
        for (dst, &src) in planar_l.iter_mut().zip(interleaved.iter()) {
            *dst = sanitize(src).clamp(-4.0, 4.0);
        }
    } else {
        let (pairs, _) = interleaved.as_chunks::<2>();
        for ((dst_l, dst_r), &[l, r]) in planar_l
            .iter_mut()
            .zip(planar_r.iter_mut())
            .zip(pairs.iter())
        {
            *dst_l = sanitize(l).clamp(-4.0, 4.0);
            *dst_r = sanitize(r).clamp(-4.0, 4.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_length_padding_cap_rejects_excessive_shortfall() {
        let mut out = Vec::new();
        let mut enc =
            StreamingMp3Encoder::new(48_000, 1, 128, Some(MAX_EXACT_PAD_FRAMES + 10)).unwrap();
        let err = enc.finish(&mut out).unwrap_err();
        assert_eq!(err.code(), failures::INVALID);
    }
}
