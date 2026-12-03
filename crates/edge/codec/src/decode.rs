//! Unified audio decoder dispatching Ogg Opus to `opus-pure` and everything
//! else to `symphonia`.

use std::fs::File;
use std::time::Duration;

use timbre_kernel::Fallible;

use crate::decode_opus::{OpusFileDecoder, is_ogg_opus, probe_opus};
use crate::decode_symphonia::{SymphoniaFileDecoder, probe_symphonia};

/// Probed input audio properties (without decoding PCM).
pub(crate) struct DecodedProbe {
    pub(crate) sample_rate: u32,
    pub(crate) channels: u8,
    pub(crate) total_samples: Option<u64>,
}

/// Probe container headers to learn sample rate, channels, and optional exact
/// total sample frames.
pub(crate) fn probe_file(
    mut file: File,
    container_hint: &str,
    need_exact_samples: bool,
) -> Fallible<DecodedProbe> {
    if is_ogg_opus(&mut file)? {
        let probe = probe_opus(&mut file)?;
        return Ok(DecodedProbe {
            sample_rate: 48_000,
            channels: probe.head.channels,
            total_samples: probe.total_samples_48k,
        });
    }
    let probe = probe_symphonia(file, container_hint, need_exact_samples)?;
    Ok(DecodedProbe {
        sample_rate: probe.sample_rate,
        channels: probe.channels,
        total_samples: probe.total_samples,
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
