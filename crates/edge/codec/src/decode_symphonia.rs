//! Symphonia 0.6 streaming decoder with pre-allocation bounds, bounded seek
//! discard, unseekable 30 s cap, and 64-error cutoff.

use std::fs::File;
use std::io::{ErrorKind, Seek, SeekFrom};
use std::time::Duration;

use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::{Error as SymError, SeekErrorKind};
use symphonia::core::formats::well_known::{FORMAT_ID_ADTS, FORMAT_ID_MP3};
use symphonia::core::formats::{FormatId, FormatReader, SeekMode, SeekTo};
use symphonia::core::units::{Time, TimeBase, Timestamp};
use timbre_kernel::Fallible;

use crate::failures;
use crate::scan::duration_to_samples;
use crate::symphonia_probe::{open_format, resolve_raw_exact, scan_confirmed_raw, ts_to_samples};

const MAX_CONSECUTIVE_DECODE_ERRORS: u32 = 64;
const MAX_CONSECUTIVE_EMPTY_PACKETS: u32 = 64;
const MAX_SKIPPED_OTHER_TRACK_PACKETS: u32 = 1024;
const MAX_PACKETS_PER_READ: u32 = 16_384;
const MAX_PACKET_DATA_BYTES: usize = 4 * 1024 * 1024;
const MAX_DECODED_FRAMES: usize = 262_144;
const MAX_COARSE_DISCARD_SECS: u64 = 10;
const MAX_UNSEEKABLE_SKIP_SECS: u64 = 30;

/// Metadata probed from a Symphonia container without decoding audio.
pub(crate) struct SymphoniaProbe {
    pub(crate) sample_rate: u32,
    pub(crate) channels: u8,
    pub(crate) total_samples: Option<u64>,
}

pub(crate) fn probe_symphonia(
    file: File,
    container_hint: &str,
    need_exact_samples: bool,
) -> Fallible<SymphoniaProbe> {
    let scan_handle = if need_exact_samples {
        Some(file.try_clone().map_err(failures::io)?)
    } else {
        None
    };
    let (format, info) = open_format(file, container_hint)?;
    let format_id = format.format_info().format;
    drop(format);
    let total_samples =
        resolve_raw_exact(format_id, info.num_frames, scan_handle, need_exact_samples)?;
    Ok(SymphoniaProbe {
        sample_rate: info.sample_rate,
        channels: info.channels,
        total_samples,
    })
}

/// Streaming Symphonia file decoder.
pub(crate) struct SymphoniaFileDecoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    sample_rate: u32,
    channels: u8,
    total_samples: Option<u64>,
    actual_start_sample: u64,
    discard_remaining: u64,
    consecutive_errors: u32,
    eof: bool,
    scratch: Vec<f32>,
}

impl SymphoniaFileDecoder {
    /// Open and seek a Symphonia-supported file to `time_offset`.
    pub(crate) fn open(
        file: File,
        container_hint: &str,
        time_offset: Duration,
        need_exact_samples: bool,
    ) -> Fallible<Self> {
        let scan_handle = if need_exact_samples {
            Some(file.try_clone().map_err(failures::io)?)
        } else {
            None
        };
        let (mut format, mut info) = open_format(file, container_hint)?;
        let format_id = format.format_info().format;
        let total_samples = if need_exact_samples
            && matches!(format_id, FORMAT_ID_MP3 | FORMAT_ID_ADTS)
            && let Some(mut handle) = scan_handle
        {
            drop(format);
            let scanned = scan_confirmed_raw(format_id, info.num_frames, &mut handle)?;
            handle.seek(SeekFrom::Start(0)).map_err(failures::io)?;
            let reopened = open_format(handle, container_hint)?;
            format = reopened.0;
            info = reopened.1;
            scanned
        } else {
            info.num_frames
        };
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(&info.params, &AudioDecoderOptions::default())
            .map_err(|e| failures::unsupported(format!("unsupported audio codec: {e}")))?;

        let mut dec = Self {
            format,
            decoder,
            track_id: info.track_id,
            sample_rate: info.sample_rate,
            channels: info.channels,
            total_samples,
            actual_start_sample: 0,
            discard_remaining: 0,
            consecutive_errors: 0,
            eof: false,
            scratch: Vec::new(),
        };

        if !time_offset.is_zero() {
            dec.seek_to(format_id, time_offset, info.time_base, info.start_ts)?;
        }
        Ok(dec)
    }

    pub(crate) const fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub(crate) const fn channels(&self) -> u8 {
        self.channels
    }

    pub(crate) const fn total_samples(&self) -> Option<u64> {
        self.total_samples
    }

    pub(crate) const fn actual_start_sample(&self) -> u64 {
        self.actual_start_sample
    }

    pub(crate) fn read_next_pcm(&mut self, out: &mut Vec<f32>) -> Fallible<bool> {
        out.clear();
        if self.eof {
            return Ok(false);
        }
        let expected_ch = usize::from(self.channels);
        let mut skipped_other = 0u32;
        let mut consecutive_empty = 0u32;
        let mut step_packets = 0u32;

        while out.is_empty() {
            step_packets += 1;
            if step_packets > MAX_PACKETS_PER_READ {
                return Err(failures::invalid("exceeded packet budget while reading"));
            }
            let packet = match self.format.next_packet() {
                Ok(Some(pkt)) => pkt,
                Ok(None) => {
                    self.eof = true;
                    return Ok(false);
                }
                Err(SymError::IoError(err)) if err.kind() == ErrorKind::UnexpectedEof => {
                    self.eof = true;
                    return Ok(false);
                }
                Err(SymError::ResetRequired) => {
                    self.decoder.reset();
                    self.bump_error_budget("repeated decoder resets")?;
                    continue;
                }
                Err(SymError::DecodeError(_)) => {
                    self.bump_error_budget("exceeded consecutive demux error cap")?;
                    continue;
                }
                Err(err) => return Err(failures::invalid(format!("demux error: {err}"))),
            };

            if packet.track_id != self.track_id {
                skipped_other += 1;
                if skipped_other >= MAX_SKIPPED_OTHER_TRACK_PACKETS {
                    return Err(failures::invalid("too many consecutive non-audio packets"));
                }
                continue;
            }
            if packet.data.len() > MAX_PACKET_DATA_BYTES {
                return Err(failures::invalid("audio packet exceeds 4 MiB cap"));
            }

            match self.decoder.decode(&packet) {
                Ok(buf) => {
                    if buf.spec().channels().count() != expected_ch {
                        return Err(failures::invalid("mid-stream channel layout change"));
                    }
                    if buf.spec().rate() != self.sample_rate {
                        return Err(failures::invalid("mid-stream sample rate change"));
                    }
                    if buf.frames() > MAX_DECODED_FRAMES {
                        return Err(failures::invalid("decoded audio frame exceeds cap"));
                    }
                    let frames_u64 = u64::try_from(buf.frames()).unwrap_or(0);
                    if frames_u64 == 0 {
                        consecutive_empty += 1;
                        if consecutive_empty >= MAX_CONSECUTIVE_EMPTY_PACKETS {
                            return Err(failures::invalid(
                                "too many consecutive empty audio packets",
                            ));
                        }
                        continue;
                    }
                    self.consecutive_errors = 0;
                    skipped_other = 0;
                    consecutive_empty = 0;
                    if self.discard_remaining >= frames_u64 {
                        self.discard_remaining -= frames_u64;
                        continue;
                    }
                    self.scratch.clear();
                    buf.copy_to_vec_interleaved(&mut self.scratch);
                    let skip_frames = usize::try_from(self.discard_remaining).unwrap_or(0);
                    self.discard_remaining = 0;
                    if let Some(kept) = self.scratch.get(skip_frames * expected_ch..)
                        && !kept.is_empty()
                    {
                        out.extend_from_slice(kept);
                    }
                }
                Err(SymError::DecodeError(_)) => {
                    self.bump_error_budget("exceeded consecutive decode error cap")?;
                }
                Err(SymError::ResetRequired) => {
                    self.decoder.reset();
                    self.bump_error_budget("repeated decoder resets")?;
                }
                Err(SymError::IoError(err)) if err.kind() == ErrorKind::UnexpectedEof => {
                    self.eof = true;
                    return Ok(false);
                }
                Err(err) => return Err(failures::invalid(format!("decode error: {err}"))),
            }
        }
        Ok(true)
    }

    fn bump_error_budget(&mut self, msg: &'static str) -> Fallible<()> {
        self.consecutive_errors += 1;
        if self.consecutive_errors >= MAX_CONSECUTIVE_DECODE_ERRORS {
            return Err(failures::invalid(msg));
        }
        Ok(())
    }

    fn seek_to(
        &mut self,
        format_id: FormatId,
        offset: Duration,
        time_base: Option<TimeBase>,
        start_ts: Timestamp,
    ) -> Fallible<()> {
        let target_sample = duration_to_samples(offset, self.sample_rate)?;
        // Raw ADTS has no random-access index and only an approximate frame-count guess.
        if format_id == FORMAT_ID_ADTS {
            return self.unseekable_skip(offset, target_sample);
        }
        if let Some(total) = self.total_samples
            && target_sample >= total
        {
            self.eof = true;
            self.actual_start_sample = total;
            return Ok(());
        }

        let secs_i64 = i64::try_from(offset.as_secs())
            .map_err(|_| failures::invalid("seek offset exceeds Time seconds range"))?;
        let seek_time = Time::try_new(secs_i64, offset.subsec_nanos())
            .ok_or_else(|| failures::invalid("invalid seek time"))?;
        let seek_req = SeekTo::Time {
            time: seek_time,
            track_id: Some(self.track_id),
        };

        match self.format.seek(SeekMode::Coarse, seek_req) {
            Ok(sought) => {
                self.decoder.reset();
                let landed = ts_to_samples(sought.actual_ts, start_ts, time_base, self.sample_rate);
                if landed < target_sample {
                    let max_discard =
                        MAX_COARSE_DISCARD_SECS.saturating_mul(u64::from(self.sample_rate));
                    let discard = (target_sample - landed).min(max_discard);
                    self.discard_remaining = discard;
                    self.actual_start_sample = landed.saturating_add(discard);
                } else {
                    self.discard_remaining = 0;
                    self.actual_start_sample = landed;
                }
                Ok(())
            }
            Err(SymError::SeekError(SeekErrorKind::OutOfRange)) => {
                self.eof = true;
                self.actual_start_sample = self.total_samples.unwrap_or(target_sample);
                Ok(())
            }
            Err(SymError::SeekError(_) | SymError::Unsupported(_)) => {
                self.unseekable_skip(offset, target_sample)
            }
            Err(err) => Err(failures::invalid(format!("seek failed: {err}"))),
        }
    }

    fn unseekable_skip(&mut self, offset: Duration, target_sample: u64) -> Fallible<()> {
        if offset > Duration::from_secs(MAX_UNSEEKABLE_SKIP_SECS) {
            return Err(failures::unseekable(
                "unseekable stream offset exceeds 30 second cap",
            ));
        }
        self.discard_remaining = target_sample;
        self.actual_start_sample = target_sample;
        Ok(())
    }
}
