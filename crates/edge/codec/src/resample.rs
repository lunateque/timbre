//! Streaming rational polyphase Kaiser-windowed sinc resampler.
//!
//! For input length `N` frames and reduced rational ratio `up / down`, the
//! resampler produces exactly `(N * up).div_ceil(down)` output frames (0 when
//! `N == 0`), bit-for-bit identical regardless of how the input is chunked.

use std::f64::consts::PI;
use std::sync::{Arc, OnceLock};

use timbre_kernel::Fallible;

use crate::failures;

/// Upper bound on polyphase bank phases to keep filter memory bounded.
pub const MAX_PHASES: u32 = 1024;
const BASE_HALF_TAPS: usize = 16;
const MAX_HALF_TAPS: usize = 128;
const KAISER_BETA: f64 = 9.0;
const PASSBAND_CUTOFF_SCALE: f64 = 0.94;
const COMPACT_THRESHOLD_FRAMES: usize = 1024;

#[derive(Debug)]
struct FilterBank {
    up: u32,
    down: u32,
    half_taps: usize,
    taps_per_phase: usize,
    /// Flattened `[phase * taps_per_phase + tap]` coefficients.
    coeffs: Vec<f32>,
}

impl FilterBank {
    fn build(up: u32, down: u32) -> Self {
        let ratio = f64::from(up) / f64::from(down);
        let scale_down = if up < down {
            usize::try_from(down.div_ceil(up)).unwrap_or(MAX_HALF_TAPS)
        } else {
            1
        };
        let half_taps = BASE_HALF_TAPS.saturating_mul(scale_down).min(MAX_HALF_TAPS);
        let taps_per_phase = half_taps * 2;
        let cutoff = ratio.min(1.0) * PASSBAND_CUTOFF_SCALE;
        let inv_i0_beta = 1.0 / bessel_i0(KAISER_BETA);
        let half_f = f64::from(u32::try_from(half_taps).unwrap_or(1));
        let up_usize = usize::try_from(up).unwrap_or(1);
        let mut coeffs = Vec::with_capacity(up_usize * taps_per_phase);

        for phase in 0..up {
            let frac = f64::from(phase) / f64::from(up);
            let mut phase_f64 = Vec::with_capacity(taps_per_phase);
            let mut sum = 0.0f64;
            for j in 0..taps_per_phase {
                let j_f = f64::from(u32::try_from(j).unwrap_or(0));
                let center = half_f - 1.0;
                // Distance from fractional sample position (k + frac) to tap (k - (half - 1) + j).
                let x = frac + center - j_f;
                let norm_x = x / half_f;
                let weight = if norm_x.abs() >= 1.0 {
                    0.0
                } else {
                    let arg = KAISER_BETA * (1.0 - norm_x * norm_x).sqrt();
                    let win = bessel_i0(arg) * inv_i0_beta;
                    cutoff * sinc(cutoff * x) * win
                };
                phase_f64.push(weight);
                sum += weight;
            }
            let inv_sum = if sum.abs() > 1e-12 { 1.0 / sum } else { 1.0 };
            for w in phase_f64 {
                coeffs.push(to_f32(w * inv_sum));
            }
        }

        Self {
            up,
            down,
            half_taps,
            taps_per_phase,
            coeffs,
        }
    }

    fn phase_coeffs(&self, phase: u32) -> &[f32] {
        let p = usize::try_from(phase).unwrap_or(0);
        let start = p * self.taps_per_phase;
        self.coeffs
            .get(start..start + self.taps_per_phase)
            .unwrap_or(&[])
    }
}

fn cached_bank(up: u32, down: u32) -> Arc<FilterBank> {
    static BANK_160_147: OnceLock<Arc<FilterBank>> = OnceLock::new();
    static BANK_147_160: OnceLock<Arc<FilterBank>> = OnceLock::new();
    static BANK_1_2: OnceLock<Arc<FilterBank>> = OnceLock::new();
    static BANK_1_4: OnceLock<Arc<FilterBank>> = OnceLock::new();

    match (up, down) {
        (160, 147) => {
            Arc::clone(BANK_160_147.get_or_init(|| Arc::new(FilterBank::build(160, 147))))
        }
        (147, 160) => {
            Arc::clone(BANK_147_160.get_or_init(|| Arc::new(FilterBank::build(147, 160))))
        }
        (1, 2) => Arc::clone(BANK_1_2.get_or_init(|| Arc::new(FilterBank::build(1, 2)))),
        (1, 4) => Arc::clone(BANK_1_4.get_or_init(|| Arc::new(FilterBank::build(1, 4)))),
        _ => Arc::new(FilterBank::build(up, down)),
    }
}

/// Reduced rational resampling ratio `(up, down)` with `up <= MAX_PHASES`.
pub fn effective_ratio(in_rate: u32, out_rate: u32) -> (u32, u32) {
    if in_rate == 0 || out_rate == 0 {
        return (1, 1);
    }
    let g = gcd(out_rate, in_rate).max(1);
    let up = out_rate / g;
    let down = in_rate / g;
    if up <= MAX_PHASES {
        return (up, down);
    }
    approximate_ratio(in_rate, out_rate, MAX_PHASES)
}

/// Exact output frame count produced by [`Resampler`] for `in_frames` input frames.
pub fn exact_output_frames(in_frames: u64, in_rate: u32, out_rate: u32) -> u64 {
    if in_frames == 0 || in_rate == 0 || out_rate == 0 {
        return 0;
    }
    if in_rate == out_rate {
        return in_frames;
    }
    let (up, down) = effective_ratio(in_rate, out_rate);
    let num = u128::from(in_frames).saturating_mul(u128::from(up));
    let out = num.div_ceil(u128::from(down));
    u64::try_from(out).unwrap_or(u64::MAX)
}

/// Streaming rational polyphase resampler for interleaved `f32` audio.
#[derive(Debug)]
pub struct Resampler {
    channels: usize,
    bank: Arc<FilterBank>,
    /// Interleaved history buffer starting at virtual frame index `buf_base`.
    buf: Vec<f32>,
    buf_base: u64,
    total_in_frames: u64,
    cur_k: u64,
    cur_phase: u32,
    finished: bool,
}

impl Resampler {
    /// Construct a streaming resampler for `channels` (`1..=2`) from `in_rate` to `out_rate`.
    ///
    /// # Errors
    /// Returns `codec.invalid` if rates or channels are zero.
    pub fn new(in_rate: u32, out_rate: u32, channels: u8) -> Fallible<Self> {
        if in_rate == 0 || out_rate == 0 || channels == 0 || channels > 2 {
            return Err(failures::invalid("invalid resampler configuration"));
        }
        let (up, down) = effective_ratio(in_rate, out_rate);
        let bank = cached_bank(up, down);
        let ch = usize::from(channels);
        let lead_zeros = bank.half_taps.saturating_sub(1);
        let buf = vec![0.0f32; lead_zeros * ch];
        Ok(Self {
            channels: ch,
            bank,
            buf,
            buf_base: 0,
            total_in_frames: 0,
            cur_k: 0,
            cur_phase: 0,
            finished: false,
        })
    }

    /// Push interleaved input samples (`channels`-aligned) and append resampled output to `out`.
    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.finished || input.is_empty() {
            return;
        }
        let in_frames = input.len() / self.channels;
        if in_frames == 0 {
            return;
        }
        let sample_count = in_frames * self.channels;
        if let Some(slice) = input.get(..sample_count) {
            self.buf.extend_from_slice(slice);
        }
        self.total_in_frames = self
            .total_in_frames
            .saturating_add(u64::try_from(in_frames).unwrap_or(0));
        self.drain_ready(out);
    }

    /// Flush the tail filter state and append the remaining output frames to `out`.
    pub fn finish(&mut self, out: &mut Vec<f32>) {
        if self.finished {
            return;
        }
        self.finished = true;
        if self.total_in_frames == 0 {
            return;
        }
        let tail_zeros = self.bank.half_taps * self.channels;
        self.buf.resize(self.buf.len() + tail_zeros, 0.0);
        self.drain_ready(out);
    }

    fn drain_ready(&mut self, out: &mut Vec<f32>) {
        let ch = self.channels;
        let taps = self.bank.taps_per_phase;
        let buf_frames = self.buf.len() / ch;
        let up = u64::from(self.bank.up);
        let down = u64::from(self.bank.down);

        while self.cur_k < self.total_in_frames {
            let rel_u64 = self.cur_k.saturating_sub(self.buf_base);
            let Ok(rel) = usize::try_from(rel_u64) else {
                break;
            };
            if rel + taps > buf_frames {
                break;
            }
            let coeffs = self.bank.phase_coeffs(self.cur_phase);
            let window_start = rel * ch;
            let window_end = (rel + taps) * ch;
            let Some(window) = self.buf.get(window_start..window_end) else {
                break;
            };
            if ch == 1 {
                let mut acc = 0.0f64;
                for (&s, &c) in window.iter().zip(coeffs.iter()) {
                    acc += f64::from(s) * f64::from(c);
                }
                out.push(to_f32(acc));
            } else {
                let mut acc_l = 0.0f64;
                let mut acc_r = 0.0f64;
                let (pairs, _) = window.as_chunks::<2>();
                for (&[l, r], &c) in pairs.iter().zip(coeffs.iter()) {
                    let cf = f64::from(c);
                    acc_l += f64::from(l) * cf;
                    acc_r += f64::from(r) * cf;
                }
                out.push(to_f32(acc_l));
                out.push(to_f32(acc_r));
            }

            let next_phase = u64::from(self.cur_phase) + down;
            self.cur_k = self.cur_k.saturating_add(next_phase / up);
            self.cur_phase = u32::try_from(next_phase % up).unwrap_or(0);
        }

        let consumed_u64 = self.cur_k.saturating_sub(self.buf_base);
        if let Ok(consumed) = usize::try_from(consumed_u64)
            && consumed >= COMPACT_THRESHOLD_FRAMES
        {
            let drop_frames = consumed.min(buf_frames);
            let drop_samples = drop_frames * ch;
            self.buf.drain(..drop_samples);
            self.buf_base = self
                .buf_base
                .saturating_add(u64::try_from(drop_frames).unwrap_or(0));
        }
    }
}

fn gcd(mut a: u32, mut b: u32) -> u32 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a
}

fn approximate_ratio(in_rate: u32, out_rate: u32, max_up: u32) -> (u32, u32) {
    let target = f64::from(out_rate) / f64::from(in_rate);
    let mut best_up = 1u32;
    let mut best_down = 1u32;
    let mut best_err = f64::INFINITY;
    for up in 1..=max_up {
        let down_f = (f64::from(up) / target).round().max(1.0);
        let down = u32_from_pos_f64(down_f).max(1);
        let err = (f64::from(up) / f64::from(down) - target).abs();
        if err < best_err {
            best_err = err;
            best_up = up;
            best_down = down;
        }
    }
    let g = gcd(best_up, best_down).max(1);
    (best_up / g, best_down / g)
}

fn sinc(x: f64) -> f64 {
    if x.abs() < 1e-12 {
        1.0
    } else {
        let px = PI * x;
        px.sin() / px
    }
}

/// Zero-order modified Bessel function of the first kind (`I_0(x)`).
fn bessel_i0(x: f64) -> f64 {
    let half_x = x * 0.5;
    let sq = half_x * half_x;
    let mut sum = 1.0f64;
    let mut term = 1.0f64;
    for k in 1u32..40 {
        let kf = f64::from(k);
        term *= sq / (kf * kf);
        sum += term;
        if term < sum * 1e-15 {
            break;
        }
    }
    sum
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "filter coefficients and resampled PCM are stored as f32"
)]
#[inline]
fn to_f32(v: f64) -> f32 {
    v as f32
}

#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "down_f is clamped to >= 1.0 and bounded by MAX_PHASES * (MAX_SAMPLE_RATE / MIN_SAMPLE_RATE)"
)]
#[inline]
fn u32_from_pos_f64(v: f64) -> u32 {
    v.clamp(1.0, f64::from(u32::MAX)) as u32
}
