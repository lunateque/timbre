use timbre_edge_codec::fuzzing::read_ogg_opus;
use timbre_edge_codec::ogg::{OggOpusMuxer, PACKET_SAMPLES_48K};
use timbre_edge_codec::resample::{Resampler, exact_output_frames};

/// Mux arbitrary packet sequences into Ogg Opus and assert full round-trip
/// through `opus_pure::OggOpusReader`.
///
/// # Panics
/// Panics if Ogg framing, CRC, EOS, or final granule round-trip fails.
pub fn ogg_mux_roundtrip(data: &[u8]) {
    if data.len() < 5 {
        return;
    }
    let channels = (data[0] % 2) + 1;
    let pre_skip = u16::from_le_bytes([data[1], data[2]]);
    let trim_tail = u16::from_le_bytes([data[3], data[4]]);
    let mut pos = 5usize;
    let mut packets: Vec<&[u8]> = Vec::new();
    while pos + 2 <= data.len() && packets.len() < 64 {
        let len = usize::from(u16::from_le_bytes([data[pos], data[pos + 1]])) % 600;
        pos += 2;
        if pos + len > data.len() {
            break;
        }
        packets.push(&data[pos..pos + len]);
        pos += len;
    }

    let mut bytes = Vec::new();
    let mut muxer = OggOpusMuxer::new(channels, pre_skip, 48_000, 0x5449_4D42, &mut bytes);
    let mut non_empty: Vec<&[u8]> = Vec::new();
    for &pkt in &packets {
        if pkt.is_empty() || pkt.len() > 4000 {
            continue;
        }
        if muxer
            .push_packet(pkt, PACKET_SAMPLES_48K, &mut bytes)
            .is_ok()
        {
            non_empty.push(pkt);
        }
    }

    let full_granule = u64::try_from(non_empty.len())
        .unwrap_or(0)
        .saturating_mul(PACKET_SAMPLES_48K);
    let trim = u64::from(trim_tail).min(PACKET_SAMPLES_48K.saturating_sub(1));
    let final_granule = full_granule.saturating_sub(trim);
    muxer.finish(final_granule, &mut bytes);

    let readback = read_ogg_opus(&bytes).expect("OggOpusReader rejected muxed stream");
    assert_eq!(readback.channels, channels, "OpusHead channel mismatch");
    assert_eq!(readback.pre_skip, pre_skip, "OpusHead pre_skip mismatch");
    assert_eq!(
        readback.packets.len(),
        non_empty.len(),
        "packet count mismatch"
    );
    for (expected, actual) in non_empty.iter().zip(readback.packets.iter()) {
        assert_eq!(*expected, actual.as_slice(), "packet payload mismatch");
    }
    if !non_empty.is_empty() {
        assert!(readback.saw_eos, "last packet missing end_of_stream flag");
        assert_eq!(
            u64::try_from(readback.last_granule).ok(),
            Some(final_granule),
            "final granule mismatch"
        );
    }
}

const RATES: [u32; 8] = [
    8_000, 16_000, 22_050, 32_000, 44_100, 48_000, 88_200, 96_000,
];

/// Resample arbitrary PCM across arbitrary chunk splits and assert exact
/// predicted output length and bit-for-bit split invariance.
///
/// # Panics
/// Panics if split output diverges from one-shot output or length formula fails.
pub fn resampler_invariance(data: &[u8]) {
    if data.len() < 8 {
        return;
    }
    let in_rate = RATES[usize::from(data[0]) % RATES.len()];
    let out_rate = RATES[usize::from(data[1]) % RATES.len()];
    let channels = (data[2] % 2) + 1;
    let ch = usize::from(channels);
    let split_count = (usize::from(data[3]) % 4) + 1;
    if data.len() < 4 + split_count {
        return;
    }
    let splits: Vec<usize> = data[4..4 + split_count]
        .iter()
        .map(|&b| usize::from(b).max(1))
        .collect();
    let sample_bytes = &data[4 + split_count..];
    // Cap at 512 frames per fuzz run so libFuzzer maintains high exec/s.
    let max_samples = 512 * ch;
    let samples: Vec<f32> = sample_bytes
        .as_chunks::<2>()
        .0
        .iter()
        .take(max_samples)
        .map(|&pair| f32::from(i16::from_le_bytes(pair)) / 32768.0)
        .collect();
    let total_frames = samples.len() / ch;
    let aligned = &samples[..total_frames * ch];

    let mut whole = Resampler::new(in_rate, out_rate, channels).expect("valid resampler");
    let mut whole_out = Vec::new();
    whole.process(aligned, &mut whole_out);
    whole.finish(&mut whole_out);

    let expected_frames =
        exact_output_frames(u64::try_from(total_frames).unwrap_or(0), in_rate, out_rate);
    assert_eq!(
        u64::try_from(whole_out.len() / ch).ok(),
        Some(expected_frames),
        "resampler length mismatch"
    );

    let mut chunked = Resampler::new(in_rate, out_rate, channels).expect("valid resampler");
    let mut chunked_out = Vec::new();
    let mut pos = 0usize;
    let mut split_idx = 0usize;
    while pos < aligned.len() {
        let frames_step = splits[split_idx % splits.len()].clamp(1, 512);
        split_idx += 1;
        let end = pos.saturating_add(frames_step * ch).min(aligned.len());
        chunked.process(&aligned[pos..end], &mut chunked_out);
        pos = end;
    }
    chunked.finish(&mut chunked_out);

    assert_eq!(
        whole_out.len(),
        chunked_out.len(),
        "chunked resampler length diverged from whole"
    );
    for (a, b) in whole_out.iter().zip(chunked_out.iter()) {
        assert_eq!(
            a.to_bits(),
            b.to_bits(),
            "chunked resampler output diverged from whole"
        );
    }
}
