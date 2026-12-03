//! Resampler invariance, ripple, aliasing, and ITU-R BS.775 downmix tests.

#[expect(
    dead_code,
    reason = "each test binary uses a subset of the shared codec fixture"
)]
mod support;

use timbre_edge_codec::dsp::downmix_interleaved;
use timbre_edge_codec::resample::{Resampler, exact_output_frames};

#[test]
fn resampler_is_bit_invariant_across_chunk_splits_and_matches_exact_length() {
    let pairs = [
        (44_100u32, 48_000u32, 1u8),
        (44_100, 48_000, 2),
        (96_000, 48_000, 2),
        (88_200, 44_100, 2),
        (192_000, 48_000, 1),
        (48_000, 44_100, 2),
    ];
    let split_patterns: [&[usize]; 3] = [&[1, 3, 7, 13], &[17, 137, 512], &[2048, 5, 29]];

    for (in_rate, out_rate, ch) in pairs {
        let frames = 2_401usize;
        let input = support::sine_pcm(1_000.0, in_rate, ch, frames, 0.7);
        let expected = exact_output_frames(u64::try_from(frames).unwrap(), in_rate, out_rate);

        let mut whole = Resampler::new(in_rate, out_rate, ch).unwrap();
        let mut whole_out = Vec::new();
        whole.process(&input, &mut whole_out);
        whole.finish(&mut whole_out);
        assert_eq!(
            u64::try_from(whole_out.len() / usize::from(ch)).unwrap(),
            expected,
            "{in_rate} -> {out_rate} ch={ch} length mismatch"
        );

        for splits in split_patterns {
            let mut streamed = Resampler::new(in_rate, out_rate, ch).unwrap();
            let mut streamed_out = Vec::new();
            let mut pos = 0usize;
            let mut idx = 0usize;
            let ch_usize = usize::from(ch);
            while pos < input.len() {
                let step = splits[idx % splits.len()] * ch_usize;
                let end = (pos + step).min(input.len());
                streamed.process(&input[pos..end], &mut streamed_out);
                pos = end;
                idx += 1;
            }
            streamed.finish(&mut streamed_out);
            assert_eq!(
                whole_out.len(),
                streamed_out.len(),
                "{in_rate} -> {out_rate} split len mismatch"
            );
            for (i, (a, b)) in whole_out.iter().zip(streamed_out.iter()).enumerate() {
                assert_eq!(
                    a.to_bits(),
                    b.to_bits(),
                    "{in_rate} -> {out_rate} diverged at sample {i}"
                );
            }
        }
    }
}

#[test]
fn resampler_passband_flat_and_stopband_rejects_aliasing() {
    // Passband ripple check: 1 kHz and 15 kHz sines through 44.1 -> 48 kHz.
    for freq in [1_000.0, 10_000.0, 15_000.0] {
        let input = support::sine_pcm(freq, 44_100, 1, 22_050, 0.8);
        let mut r = Resampler::new(44_100, 48_000, 1).unwrap();
        let mut out = Vec::new();
        r.process(&input, &mut out);
        r.finish(&mut out);
        // Trim filter edges (200 samples each end) and measure passband gain.
        let mid = &out[200..out.len() - 200];
        let mag = support::goertzel_magnitude(mid, 1, 48_000, freq);
        let db = 20.0 * (mag / 0.8).log10();
        assert!(
            db.abs() < 0.2,
            "passband ripple at {freq} Hz too high: {db:.3} dB (mag {mag:.4})"
        );
    }

    // Alias rejection check: 30 kHz tone at 96 kHz downsampled to 48 kHz (folds to 18 kHz if unattenuated).
    let hi_96 = support::sine_pcm(30_000.0, 96_000, 1, 48_000, 1.0);
    let mut r96 = Resampler::new(96_000, 48_000, 1).unwrap();
    let mut out_48 = Vec::new();
    r96.process(&hi_96, &mut out_48);
    r96.finish(&mut out_48);
    let mid = &out_48[256..out_48.len() - 256];
    let alias_mag = support::goertzel_magnitude(mid, 1, 48_000, 18_000.0);
    let alias_db = 20.0 * alias_mag.max(1e-12).log10();
    assert!(
        alias_db < -70.0,
        "96->48 alias rejection insufficient: {alias_db:.1} dB"
    );

    // 60 kHz tone at 192 kHz downsampled to 48 kHz (folds to 12 kHz if unattenuated).
    let hi_192 = support::sine_pcm(60_000.0, 192_000, 1, 48_000, 1.0);
    let mut r192 = Resampler::new(192_000, 48_000, 1).unwrap();
    let mut out_192 = Vec::new();
    r192.process(&hi_192, &mut out_192);
    r192.finish(&mut out_192);
    let mid192 = &out_192[256..out_192.len() - 256];
    let alias_192_db = 20.0
        * support::goertzel_magnitude(mid192, 1, 48_000, 12_000.0)
            .max(1e-12)
            .log10();
    assert!(
        alias_192_db < -70.0,
        "192->48 alias rejection insufficient: {alias_192_db:.1} dB"
    );
}

#[test]
fn bs775_downmix_prevents_clipping_and_sanitizes_non_finite() {
    // 5.1 SMPTE order: L, R, C, LFE, Ls, Rs all at +1.0 -> must stay <= 1.0.
    let full_scale_51 = [1.0f32, 1.0, 1.0, 1.0, 1.0, 1.0];
    let mut out = Vec::new();
    downmix_interleaved(&full_scale_51, 6, 2, &mut out);
    assert_eq!(out.len(), 2);
    assert!(out[0] <= 1.0001 && out[0] >= 0.999);
    assert!(out[1] <= 1.0001 && out[1] >= 0.999);

    // LFE-only signal must contribute zero to BS.775 stereo folddown.
    let lfe_only = [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0];
    downmix_interleaved(&lfe_only, 6, 2, &mut out);
    assert_eq!(out, vec![0.0, 0.0]);

    // NaN / Inf inputs are sanitized to 0.0 without polluting valid channels.
    let dirty = [f32::NAN, 0.5, f32::INFINITY, f32::NEG_INFINITY, 0.0, 0.0];
    downmix_interleaved(&dirty, 6, 2, &mut out);
    assert!(out[0].is_finite() && out[1].is_finite());
    assert_eq!(out[0], 0.0);
    assert!(out[1] > 0.1);
}
