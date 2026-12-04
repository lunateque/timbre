//! Unified audio decoder dispatching Ogg Opus to `opus-pure` and everything
//! else to `symphonia`.

use std::fs::File;
use std::time::Duration;

use timbre_kernel::Fallible;

use crate::decode_opus::{OpusFileDecoder, is_ogg_opus};
use crate::decode_symphonia::{SymphoniaFileDecoder, probe_symphonia_at_offset};
use crate::opus_probe::{OPUS_RATE_U32, plan_opus_seek};

/// Probed input audio properties (without decoding PCM).
pub(crate) struct DecodedProbe {
    pub(crate) sample_rate: u32,
    pub(crate) channels: u8,
    pub(crate) total_samples: Option<u64>,
    pub(crate) actual_start_sample: u64,
}

/// Convert an exact sample-frame position at `sample_rate` into a [`Duration`]
/// using checked `u128` arithmetic.
pub(crate) fn samples_to_duration(samples: u64, sample_rate: u32) -> Duration {
    if sample_rate == 0 || samples == 0 {
        return Duration::ZERO;
    }
    let sr = u128::from(sample_rate);
    let total = u128::from(samples);
    let secs = total / sr;
    let rem = total % sr;
    let nanos = u32::try_from(rem.saturating_mul(1_000_000_000) / sr).unwrap_or(0);
    match u64::try_from(secs) {
        Ok(s) => Duration::new(s, nanos),
        Err(_) => Duration::MAX,
    }
}

/// Probe container headers to learn sample rate, channels, optional exact
/// total sample frames, and actual start sample at `time_offset`.
///
/// When `time_offset` is non-zero this performs the same container seek as
/// [`AudioFileDecoder::open`] without allocating any PCM decoder, so `HEAD`
/// matches `GET` on both `actual_start` and `content_length`.
pub(crate) fn probe_for_offset(
    mut file: File,
    container_hint: &str,
    time_offset: Duration,
    need_exact_samples: bool,
) -> Fallible<DecodedProbe> {
    if is_ogg_opus(&mut file)? {
        let plan = plan_opus_seek(&mut file, time_offset)?;
        return Ok(DecodedProbe {
            sample_rate: OPUS_RATE_U32,
            channels: plan.probe.head.channels,
            total_samples: plan.probe.total_samples_48k,
            actual_start_sample: plan.actual_start_sample,
        });
    }
    let probe = probe_symphonia_at_offset(file, container_hint, time_offset, need_exact_samples)?;
    Ok(DecodedProbe {
        sample_rate: probe.sample_rate,
        channels: probe.channels,
        total_samples: probe.total_samples,
        actual_start_sample: probe.actual_start_sample,
    })
}

/// Active streaming audio file decoder.
pub(crate) enum AudioFileDecoder {
    Opus(Box<OpusFileDecoder>),
    Symphonia(Box<SymphoniaFileDecoder>),
}

impl AudioFileDecoder {
    /// Open and seek `file` to `time_offset`.
    pub(crate) fn open(
        mut file: File,
        container_hint: &str,
        time_offset: Duration,
        need_exact_samples: bool,
    ) -> Fallible<Self> {
        if is_ogg_opus(&mut file)? {
            let dec = OpusFileDecoder::open(file, time_offset)?;
            return Ok(Self::Opus(Box::new(dec)));
        }
        let dec =
            SymphoniaFileDecoder::open(file, container_hint, time_offset, need_exact_samples)?;
        Ok(Self::Symphonia(Box::new(dec)))
    }

    pub(crate) fn sample_rate(&self) -> u32 {
        match self {
            Self::Opus(_) => OpusFileDecoder::sample_rate(),
            Self::Symphonia(d) => d.sample_rate(),
        }
    }

    pub(crate) fn channels(&self) -> u8 {
        match self {
            Self::Opus(d) => d.channels(),
            Self::Symphonia(d) => d.channels(),
        }
    }

    pub(crate) fn total_samples(&self) -> Option<u64> {
        match self {
            Self::Opus(d) => d.total_samples(),
            Self::Symphonia(d) => d.total_samples(),
        }
    }

    pub(crate) fn actual_start_sample(&self) -> u64 {
        match self {
            Self::Opus(d) => d.actual_start_sample(),
            Self::Symphonia(d) => d.actual_start_sample(),
        }
    }

    /// Read the next chunk of interleaved `f32` PCM into `out`.
    pub(crate) fn read_next_pcm(&mut self, out: &mut Vec<f32>) -> Fallible<bool> {
        match self {
            Self::Opus(d) => d.read_next_pcm(out),
            Self::Symphonia(d) => d.read_next_pcm(out),
        }
    }
}
