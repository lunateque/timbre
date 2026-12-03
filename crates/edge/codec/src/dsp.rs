//! Channel downmixing, sample sanitization, and output parameter selection.

use std::f64::consts::{FRAC_1_SQRT_2, SQRT_2};
use timbre_kernel::Fallible;
use timbre_kernel::media::TargetCodec;

use crate::failures;

/// Minimum accepted input sample rate in Hz.
pub const MIN_SAMPLE_RATE: u32 = 8_000;
/// Maximum accepted input sample rate in Hz.
pub const MAX_SAMPLE_RATE: u32 = 384_000;
/// Maximum accepted input channel count.
pub const MAX_CHANNELS: u8 = 8;

const MP3_RATES: [u32; 9] = [
    8_000, 11_025, 12_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000,
];
const AAC_RATES: [u32; 12] = [
    8_000, 11_025, 12_000, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 64_000, 88_200, 96_000,
];
const MP3_V1_BITRATES: [u32; 14] = [
    32, 40, 48, 56, 64, 80, 96, 112, 128, 160, 192, 224, 256, 320,
];
const MP3_V2_BITRATES: [u32; 14] = [8, 16, 24, 32, 40, 48, 56, 64, 80, 96, 112, 128, 144, 160];

/// Validate decoded stream parameters before allocating PCM buffers.
///
/// # Errors
/// Returns `codec.invalid` when channels or sample rate fall outside bounds.
pub fn validate_audio_params(sample_rate: u32, channels: u8) -> Fallible<()> {
    if !(1..=MAX_CHANNELS).contains(&channels) {
        return Err(failures::invalid(format!(
            "unsupported channel count: {channels}"
        )));
    }
    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&sample_rate) {
        return Err(failures::invalid(format!(
            "unsupported sample rate: {sample_rate}"
        )));
    }
    Ok(())
}

/// Choose the output sample rate shared by both `Media::decide` and transcoding.
pub fn choose_output_rate(
    source_rate: u32,
    target: TargetCodec,
    max_sample_rate: Option<u32>,
) -> u32 {
    match target {
        TargetCodec::Opus => 48_000,
        TargetCodec::Mp3 => {
            let cap = max_sample_rate.unwrap_or(48_000).min(48_000);
            if source_rate <= cap && MP3_RATES.contains(&source_rate) {
                return source_rate;
            }
            let family_44 = source_rate.is_multiple_of(11_025);
            let preferred: &[u32] = if family_44 {
                &[44_100, 22_050, 11_025]
            } else {
                &[48_000, 32_000, 24_000, 16_000, 12_000, 8_000]
            };
            pick_le(preferred, cap)
                .or_else(|| pick_le_rev(&MP3_RATES, cap))
                .unwrap_or(8_000)
        }
        TargetCodec::Aac => {
            let cap = max_sample_rate.unwrap_or(96_000).min(96_000);
            if source_rate <= cap && AAC_RATES.contains(&source_rate) {
                return source_rate;
            }
            let family_44 = source_rate.is_multiple_of(11_025);
            if source_rate > 96_000 && max_sample_rate.is_none() {
                return if family_44 { 44_100 } else { 48_000 };
            }
            let preferred: &[u32] = if family_44 {
                &[88_200, 44_100, 22_050, 11_025]
            } else {
                &[
                    96_000, 64_000, 48_000, 32_000, 24_000, 16_000, 12_000, 8_000,
                ]
            };
            pick_le(preferred, cap)
                .or_else(|| pick_le_rev(&AAC_RATES, cap))
                .unwrap_or(8_000)
        }
    }
}

fn pick_le(desc: &[u32], cap: u32) -> Option<u32> {
    desc.iter().copied().find(|&rate| rate <= cap)
}

fn pick_le_rev(asc: &[u32], cap: u32) -> Option<u32> {
    asc.iter().rev().copied().find(|&rate| rate <= cap)
}

/// Choose the output channel count (1 or 2).
pub fn choose_output_channels(source_channels: u8, max_channels: Option<u8>) -> u8 {
    let cap = max_channels.unwrap_or(2).clamp(1, 2);
    source_channels.clamp(1, 2).min(cap)
}

/// Choose the legal output bitrate in kbps for `target` at `output_rate` and
/// `output_channels`.
///
/// For MP3, rounds down to the nearest legal Layer III bitrate for the MPEG
/// version determined by `output_rate`. For mono Opus, caps at 300 kbps so
/// CBR streams do not pad excess bytes.
pub fn choose_output_bitrate(
    target: TargetCodec,
    requested_kbps: Option<u32>,
    default_kbps: u32,
    output_rate: u32,
    output_channels: u8,
) -> u32 {
    let raw = requested_kbps.unwrap_or(default_kbps);
    match target {
        TargetCodec::Opus => {
            let max_kbps = if output_channels <= 1 { 300 } else { 510 };
            raw.clamp(6, max_kbps)
        }
        TargetCodec::Mp3 => {
            let table: &[u32] = match output_rate {
                32_000 | 44_100 | 48_000 => &MP3_V1_BITRATES,
                _ => &MP3_V2_BITRATES,
            };
            round_down_table(table, raw)
        }
        TargetCodec::Aac => raw.clamp(32, 320),
    }
}

fn round_down_table(asc: &[u32], target: u32) -> u32 {
    asc.iter()
        .rev()
        .copied()
        .find(|&br| br <= target)
        .or_else(|| asc.first().copied())
        .unwrap_or(32)
}

/// Replace non-finite samples with zero and clamp extreme finite values to
/// keep downstream resampling and encoding free of overflow/NaN.
#[inline]
pub fn sanitize(sample: f32) -> f32 {
    if sample.is_finite() {
        sample.clamp(-4.0, 4.0)
    } else {
        0.0
    }
}

/// Downmix (or sanitize-copy) interleaved PCM into `out` (`out_channels` in `1..=2`).
///
/// Surround layouts (>2 channels) follow SMPTE channel order (`L, R, C, LFE, Ls, Rs, ...`)
/// with normalized ITU-R BS.775 stereo folddown so full-scale inputs cannot clip.
pub fn downmix_interleaved(
    input: &[f32],
    in_channels: usize,
    out_channels: usize,
    out: &mut Vec<f32>,
) {
    out.clear();
    if in_channels == 0 || out_channels == 0 {
        return;
    }
    let frames = input.len() / in_channels;
    out.reserve(frames * out_channels);

    if in_channels == out_channels {
        for &s in input.iter().take(frames * in_channels) {
            out.push(sanitize(s));
        }
        return;
    }

    if out_channels == 1 {
        let inv = 1.0 / f64::from(u32::try_from(in_channels).unwrap_or(1));
        for frame in input.chunks_exact(in_channels) {
            let mut sum = 0.0f64;
            for &s in frame {
                sum += f64::from(sanitize(s));
            }
            out.push(to_f32(sum * inv));
        }
        return;
    }

    if in_channels == 1 && out_channels == 2 {
        for &s in input {
            let clean = sanitize(s);
            out.push(clean);
            out.push(clean);
        }
        return;
    }

    // Surround (>2ch) -> stereo using normalized ITU-R BS.775 weights.
    for frame in input.chunks_exact(in_channels) {
        let (l, r) = bs775_stereo(frame);
        out.push(l);
        out.push(r);
    }
}

fn bs775_stereo(frame: &[f32]) -> (f32, f32) {
    let ch = |idx: usize| -> f64 {
        frame
            .get(idx)
            .copied()
            .map_or(0.0, |s| f64::from(sanitize(s)))
    };
    let fl = ch(0);
    let fr = ch(1);
    let (raw_l, raw_r, norm) = match frame.len() {
        3 => {
            // L, R, C
            let c = ch(2) * FRAC_1_SQRT_2;
            (fl + c, fr + c, 1.0 / (1.0 + FRAC_1_SQRT_2))
        }
        4 => {
            // L, R, Ls, Rs
            let ls = ch(2) * FRAC_1_SQRT_2;
            let rs = ch(3) * FRAC_1_SQRT_2;
            (fl + ls, fr + rs, 1.0 / (1.0 + FRAC_1_SQRT_2))
        }
        5 => {
            // L, R, C, Ls, Rs
            let c = ch(2) * FRAC_1_SQRT_2;
            let ls = ch(3) * FRAC_1_SQRT_2;
            let rs = ch(4) * FRAC_1_SQRT_2;
            (fl + c + ls, fr + c + rs, 1.0 / (1.0 + SQRT_2))
        }
        6 => {
            // 5.1: L, R, C, LFE (omitted per BS.775), Ls, Rs
            let c = ch(2) * FRAC_1_SQRT_2;
            let ls = ch(4) * FRAC_1_SQRT_2;
            let rs = ch(5) * FRAC_1_SQRT_2;
            (fl + c + ls, fr + c + rs, 1.0 / (1.0 + SQRT_2))
        }
        7 => {
            // 6.1: L, R, C, LFE, Cs, Ls, Rs
            let c = ch(2) * FRAC_1_SQRT_2;
            let cs = ch(4) * 0.5;
            let ls = ch(5) * FRAC_1_SQRT_2;
            let rs = ch(6) * FRAC_1_SQRT_2;
            (fl + c + cs + ls, fr + c + cs + rs, 1.0 / (1.5 + SQRT_2))
        }
        _ => {
            // 7.1: L, R, C, LFE, Ls, Rs, Lrs, Rrs
            let c = ch(2) * FRAC_1_SQRT_2;
            let ls = ch(4) * FRAC_1_SQRT_2;
            let rs = ch(5) * FRAC_1_SQRT_2;
            let lrs = ch(6) * FRAC_1_SQRT_2;
            let rrs = ch(7) * FRAC_1_SQRT_2;
            (
                fl + c + ls + lrs,
                fr + c + rs + rrs,
                1.0 / (1.0 + 3.0 * FRAC_1_SQRT_2),
            )
        }
    };
    (to_f32(raw_l * norm), to_f32(raw_r * norm))
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "audio pipeline carries f32 samples after f64 accumulation"
)]
#[inline]
fn to_f32(v: f64) -> f32 {
    v as f32
}
