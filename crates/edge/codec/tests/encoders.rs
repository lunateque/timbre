//! Streaming Opus, MP3, and AAC-LC encoder round-trip and exact-length tests.

#[expect(
    dead_code,
    reason = "each test binary uses a subset of the shared codec fixture"
)]
mod support;

use std::io::Cursor;
use std::time::Duration;

use opus_pure::{MAX_PACKET_SAMPLES, OggOpusReader, Trim};
use symphonia::core::codecs::audio::AudioDecoderOptions;
use symphonia::core::formats::probe::{Hint, Probe};
use symphonia::core::formats::{FormatOptions, TrackType};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use timbre_edge_codec::{ProbeInfo, TranscodeConfig, TranscodePipeline, probe_head_only};
use timbre_kernel::media::TargetCodec;

fn drain_pipeline(
    file: std::fs::File,
    cfg: &TranscodeConfig,
    step_bytes: usize,
) -> Result<(ProbeInfo, Vec<u8>, usize, bool), String> {
    let (probe, mut pipe, first) = TranscodePipeline::open_and_prime(file, cfg, step_bytes)
        .map_err(|e| e.code().as_str().to_owned())?;
    let mut all = first.bytes;
    let mut chunks = usize::from(!all.is_empty());
    let mut mismatch = first.length_mismatch;
    let mut eof = first.eof;
    while !eof {
        let step = pipe
            .next_step(step_bytes)
            .map_err(|e| e.code().as_str().to_owned())?;
        if !step.bytes.is_empty() {
            chunks += 1;
            all.extend_from_slice(&step.bytes);
        }
        mismatch |= step.length_mismatch;
        eof = step.eof;
    }
    Ok((probe, all, chunks, mismatch))
}

fn decode_with_symphonia(bytes: Vec<u8>, ext: &str) -> Result<(u32, usize, Vec<f32>), String> {
    let mss = MediaSourceStream::new(
        Box::new(Cursor::new(bytes)),
        MediaSourceStreamOptions::default(),
    );
    let mut hint = Hint::new();
    hint.with_extension(ext);
    let mut probe = Probe::new();
    symphonia::default::register_enabled_formats(&mut probe);
    let mut fmt = probe
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| e.to_string())?;
    let track = fmt
        .default_track(TrackType::Audio)
        .ok_or("no track")?
        .clone();
    let params = track
        .codec_params
        .as_ref()
        .and_then(|cp| cp.audio())
        .ok_or("no audio params")?
        .clone();
    let rate = params.sample_rate.ok_or("no sample rate")?;
    let ch = params.channels.as_ref().ok_or("no channels")?.count();
    let mut dec = symphonia::default::get_codecs()
        .make_audio_decoder(&params, &AudioDecoderOptions::default())
        .map_err(|e| e.to_string())?;
    let mut pcm = Vec::new();
    let mut tmp = Vec::new();
    while let Ok(Some(pkt)) = fmt.next_packet() {
        if pkt.track_id != track.id {
            continue;
        }
        if let Ok(buf) = dec.decode(&pkt) {
            tmp.clear();
            buf.copy_to_vec_interleaved(&mut tmp);
            pcm.extend_from_slice(&tmp);
        }
    }
    Ok((rate, ch, pcm))
}

#[test]
fn opus_roundtrip_and_cbr_exact_length_across_rates_channels_and_page_boundaries() {
    // Test 44.1 kHz & 48 kHz, mono & stereo, plus exact 25-packet Ogg page boundary (24000 - pre_skip).
    let cases = [
        (48_000u32, 2u8, 48_000usize, 128u32),
        (44_100, 2, 44_100, 96),
        (48_000, 1, 23_688, 64), // 23688 + 312 = 24000 == 25 * 960 (exact page multiple!)
        (44_100, 1, 22_050, 192),
    ];

    for (rate, ch, frames, kbps) in cases {
        let pcm = support::sine_pcm(440.0, rate, ch, frames, 0.6);
        let wav = support::make_wav(rate, u16::from(ch), &pcm, None);
        let tmp = support::TempAudio::write("wav", &wav).unwrap();

        let cfg = TranscodeConfig {
            target: TargetCodec::Opus,
            bitrate_kbps: kbps,
            max_sample_rate: None,
            max_channels: None,
            time_offset: Duration::ZERO,
            estimate_content_length: true,
            container_hint: "wav".to_owned(),
            codec_hint: "pcm".to_owned(),
        };
        let head_probe = probe_head_only(tmp.open().unwrap(), &cfg).unwrap();
        let (probe, encoded, _, mismatch) =
            drain_pipeline(tmp.open().unwrap(), &cfg, 4096).unwrap();

        assert!(!mismatch, "unexpected length mismatch for {rate}Hz ch={ch}");
        assert_eq!(probe.mime, "audio/ogg");
        assert_eq!(probe.output_sample_rate, 48_000);
        assert_eq!(probe.output_channels, ch);
        assert_eq!(probe.content_length, head_probe.content_length);
        assert_eq!(
            probe.content_length,
            Some(u64::try_from(encoded.len()).unwrap()),
            "Opus CBR predicted Content-Length must equal actual bytes for {rate}Hz frames={frames}"
        );

        // Decode back through OggOpusReader + Trim and verify exact trimmed duration + 440 Hz tone.
        let mut reader = OggOpusReader::new(Cursor::new(&encoded)).unwrap();
        let head = reader.head().clone();
        assert_eq!(head.channel_count, ch);
        let mut dec = head.decoder(48_000).unwrap();
        let mut trim = Trim::new(&head, 48_000, usize::from(ch)).unwrap();
        let mut block = vec![0.0f32; MAX_PACKET_SAMPLES * usize::from(ch)];
        let mut decoded = Vec::new();
        while let Some(pkt) = reader.read_packet().unwrap() {
            let n = dec
                .decode(&pkt.data, MAX_PACKET_SAMPLES, &mut block)
                .unwrap();
            decoded.extend_from_slice(trim.keep(&pkt, &block[..n * usize::from(ch)]));
        }
        let expected_48k = timbre_edge_codec::resample::exact_output_frames(
            u64::try_from(frames).unwrap(),
            rate,
            48_000,
        );
        assert_eq!(trim.samples_emitted(), expected_48k);
        let mag_440 = support::goertzel_magnitude(&decoded, usize::from(ch), 48_000, 440.0);
        assert!(
            mag_440 > 0.4,
            "Opus roundtrip lost 440 Hz tone: mag={mag_440}"
        );
    }
}

#[test]
fn mp3_reservoir_seams_320k_mpeg2_and_exact_cbr_length() {
    // 1. 2.5 s stereo 44.1 kHz at 128 kbps crosses BOTH the 4-frame first flush AND 38-frame steady flushes.
    let pcm_long = support::sine_pcm(440.0, 44_100, 2, 110_250, 0.6);
    let wav_long = support::make_wav(44_100, 2, &pcm_long, None);
    let tmp_long = support::TempAudio::write("wav", &wav_long).unwrap();

    let cfg_128 = TranscodeConfig {
        target: TargetCodec::Mp3,
        bitrate_kbps: 135, // non-standard: must round DOWN to 128 kbps
        max_sample_rate: None,
        max_channels: None,
        time_offset: Duration::ZERO,
        estimate_content_length: true,
        container_hint: "wav".to_owned(),
        codec_hint: "pcm".to_owned(),
    };
    let head = probe_head_only(tmp_long.open().unwrap(), &cfg_128).unwrap();
    let (probe, mp3_128, chunks, mismatch) =
        drain_pipeline(tmp_long.open().unwrap(), &cfg_128, 8192).unwrap();
    assert!(!mismatch);
    assert_eq!(probe.output_bitrate_kbps, 128);
    assert_eq!(probe.content_length, head.content_length);
    assert_eq!(
        probe.content_length,
        Some(u64::try_from(mp3_128.len()).unwrap())
    );
    assert!(
        chunks >= 2,
        "MP3 stream must arrive incrementally across reservoir flushes"
    );
    // No 0-frame Xing/Info header in the first frame.
    assert!(
        !mp3_128[..417.min(mp3_128.len())]
            .windows(4)
            .any(|w| w == b"Xing" || w == b"Info")
    );

    let (dec_rate, dec_ch, dec_pcm) = decode_with_symphonia(mp3_128, "mp3").unwrap();
    assert_eq!((dec_rate, dec_ch), (44_100, 2));
    let mag_440 = support::goertzel_magnitude(&dec_pcm, 2, 44_100, 440.0);
    let mag_1000 = support::goertzel_magnitude(&dec_pcm, 2, 44_100, 1_000.0);
    assert!(
        mag_440 > 0.45 && mag_1000 < 0.02,
        "MP3 128k reservoir seam degraded: 440={mag_440}, 1000={mag_1000}"
    );

    // 2. Reservoir-free guard cases: 320 kbps MPEG-1 AND MPEG-2 (22.05 kHz) + exact length matrix.
    let matrix = [
        (44_100u32, 2u8, 12_345usize, 320u32),
        (48_000, 1, 20_000, 192),
        (22_050, 2, 11_025, 96), // MPEG-2 reservoir-free path
        (44_100, 1, 4_608, 64),  // exact 4-frame multiple
    ];
    for (rate, ch, frames, kbps) in matrix {
        let pcm = support::sine_pcm(440.0, rate, ch, frames, 0.5);
        let wav = support::make_wav(rate, u16::from(ch), &pcm, None);
        let tmp = support::TempAudio::write("wav", &wav).unwrap();
        let cfg = TranscodeConfig {
            target: TargetCodec::Mp3,
            bitrate_kbps: kbps,
            max_sample_rate: None,
            max_channels: None,
            time_offset: Duration::ZERO,
            estimate_content_length: true,
            container_hint: "wav".to_owned(),
            codec_hint: "pcm".to_owned(),
        };
        let (p, encoded, _, mm) = drain_pipeline(tmp.open().unwrap(), &cfg, 4096).unwrap();
        assert!(!mm);
        assert_eq!(
            p.content_length,
            Some(u64::try_from(encoded.len()).unwrap()),
            "MP3 CBR length mismatch for rate={rate} ch={ch} frames={frames} kbps={kbps}"
        );
        let (dr, dc, dpcm) = decode_with_symphonia(encoded, "mp3").unwrap();
        assert_eq!((dr, dc), (rate, usize::from(ch)));
        assert!(
            support::goertzel_magnitude(&dpcm, dc, dr, 440.0) > 0.35,
            "MP3 decode failed tone check for rate={rate} kbps={kbps}"
        );
    }
}

#[test]
fn aac_streaming_delivers_incrementally_and_decodes_via_symphonia() {
    let cases = [(44_100u32, 2u8), (48_000, 2), (44_100, 1), (48_000, 1)];
    for (rate, ch) in cases {
        let pcm = support::sine_pcm(440.0, rate, ch, usize::try_from(rate).unwrap() * 2, 0.6);
        let wav = support::make_wav(rate, u16::from(ch), &pcm, None);
        let tmp = support::TempAudio::write("wav", &wav).unwrap();
        let cfg = TranscodeConfig {
            target: TargetCodec::Aac,
            bitrate_kbps: 128,
            max_sample_rate: None,
            max_channels: None,
            time_offset: Duration::ZERO,
            estimate_content_length: true, // AAC must still report None
            container_hint: "wav".to_owned(),
            codec_hint: "pcm".to_owned(),
        };

        let (probe, mut pipe, first) =
            TranscodePipeline::open_and_prime(tmp.open().unwrap(), &cfg, 4096).unwrap();
        assert_eq!(probe.mime, "audio/aac");
        assert_eq!(
            probe.content_length, None,
            "AAC must never emit Content-Length"
        );
        assert!(
            !first.bytes.is_empty(),
            "AAC streaming must produce bytes before EOF"
        );
        assert!(
            !first.eof,
            "2 s clip with 4 KiB step must stream incrementally before finish()"
        );

        let mut all = first.bytes;
        loop {
            let step = pipe.next_step(4096).unwrap();
            all.extend_from_slice(&step.bytes);
            if step.eof {
                break;
            }
        }
        let (dr, dc, dpcm) = decode_with_symphonia(all, "aac").unwrap();
        assert_eq!((dr, dc), (rate, usize::from(ch)));
        let mag = support::goertzel_magnitude(&dpcm, dc, dr, 440.0);
        assert!(
            mag > 0.4,
            "AAC streaming decode lost 440 Hz tone ({rate}Hz ch={ch}): {mag}"
        );
    }
}
