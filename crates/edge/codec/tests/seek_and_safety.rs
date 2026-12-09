//! Seeking across containers, seek-past-EOF, lying-header length backstop, and
//! hostile/corrupt input safety tests.

mod support;

use std::io::Cursor;
use std::time::Duration;

use opus_pure::{MAX_PACKET_SAMPLES, OggOpusReader, Trim};
use timbre_edge_codec::{TranscodeConfig, TranscodePipeline, failures, probe_head_only};
use timbre_kernel::media::TargetCodec;

fn run_all(
    file: std::fs::File,
    cfg: &TranscodeConfig,
) -> Result<(Option<u64>, Duration, Vec<u8>, bool), String> {
    let (probe, mut pipe, first) = TranscodePipeline::open_and_prime(file, cfg, 8192)
        .map_err(|e| e.code().as_str().to_owned())?;
    let mut out = first.bytes;
    let mut mismatch = first.length_mismatch;
    let mut eof = first.eof;
    while !eof {
        let step = pipe
            .next_step(8192)
            .map_err(|e| e.code().as_str().to_owned())?;
        out.extend_from_slice(&step.bytes);
        mismatch |= step.length_mismatch;
        eof = step.eof;
    }
    Ok((probe.content_length, probe.actual_start, out, mismatch))
}

fn decode_ogg_opus_pcm(bytes: &[u8]) -> Result<(usize, Vec<f32>), String> {
    let mut reader = OggOpusReader::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let head = reader.head().clone();
    let ch = usize::from(head.channel_count);
    let mut dec = head.decoder(48_000).map_err(|e| e.to_string())?;
    let mut trim = Trim::new(&head, 48_000, ch).map_err(|e| e.to_string())?;
    let mut block = vec![0.0f32; MAX_PACKET_SAMPLES * ch];
    let mut pcm = Vec::new();
    while let Some(pkt) = reader.read_packet().map_err(|e| e.to_string())? {
        let n = dec
            .decode(&pkt.data, MAX_PACKET_SAMPLES, &mut block)
            .map_err(|e| e.to_string())?;
        if let Some(slice) = block.get(..n * ch) {
            pcm.extend_from_slice(trim.keep(&pkt, slice));
        }
    }
    Ok((ch, pcm))
}

#[test]
fn seek_lands_on_second_half_across_wav_flac_mp3_m4a_and_ogg_opus() {
    // 3 s clip at 48 kHz stereo: 440 Hz for [0..1.5 s), 1100 Hz for [1.5..3.0 s).
    let pcm_48 = support::two_tone_pcm(440.0, 1_100.0, 48_000, 2, 144_000, 72_000);
    let wav_bytes = support::make_wav(48_000, 2, &pcm_48, None);
    let flac_bytes = support::make_flac(48_000, 2, &pcm_48);
    let opus_bytes = support::make_ogg_opus(2, &pcm_48, 128);
    let m4a_bytes = support::m4a::make_m4a_aac(48_000, 2, &pcm_48, 128);

    // Build a 3 s CBR MP3 using our own streaming encoder from the WAV.
    let wav_tmp = support::TempAudio::write("wav", &wav_bytes).unwrap();
    let (_, zero_start, mp3_bytes, _) = run_all(
        wav_tmp.open().unwrap(),
        &TranscodeConfig {
            target: TargetCodec::Mp3,
            bitrate_kbps: 128,
            max_sample_rate: None,
            max_channels: None,
            time_offset: Duration::ZERO,
            estimate_content_length: false,
            container_hint: "wav".to_owned(),
            codec_hint: "pcm".to_owned(),
        },
    )
    .unwrap();
    assert_eq!(zero_start, Duration::ZERO);

    let fixtures: [(&str, &str, &str, &[u8]); 5] = [
        ("wav", "wav", "pcm", &wav_bytes),
        ("flac", "flac", "flac", &flac_bytes),
        ("mp3", "mp3", "mp3", &mp3_bytes),
        ("m4a", "mp4", "aac", &m4a_bytes),
        ("opus", "ogg", "opus", &opus_bytes),
    ];

    for (ext, container, codec, data) in fixtures {
        let tmp = support::TempAudio::write(ext, data).unwrap();
        let cfg = TranscodeConfig {
            target: TargetCodec::Opus,
            bitrate_kbps: 128,
            max_sample_rate: None,
            max_channels: None,
            time_offset: Duration::from_millis(1_800),
            estimate_content_length: false,
            container_hint: container.to_owned(),
            codec_hint: codec.to_owned(),
        };
        let head = probe_head_only(tmp.open().unwrap(), &cfg).unwrap();
        let (_, actual_start, encoded, _) = run_all(tmp.open().unwrap(), &cfg).unwrap();
        assert_eq!(head.actual_start, actual_start, "{ext} HEAD vs GET start");
        assert!(
            actual_start >= Duration::from_millis(1_700)
                && actual_start <= Duration::from_millis(1_900),
            "{ext} unexpected actual_start: {actual_start:?}"
        );
        let (ch, pcm) = decode_ogg_opus_pcm(&encoded).unwrap();
        let frames = pcm.len() / ch;
        assert!(
            frames > 35_000 && frames < 75_000,
            "{ext} seek produced unexpected duration: {frames} frames"
        );
        let mag_440 = support::goertzel_magnitude(&pcm, ch, 48_000, 440.0);
        let mag_1100 = support::goertzel_magnitude(&pcm, ch, 48_000, 1_100.0);
        assert!(
            mag_1100 > 0.3 && mag_440 < 0.08,
            "{ext} seek did not land in 1100 Hz half: mag_440={mag_440:.3}, mag_1100={mag_1100:.3}"
        );
    }
}

#[test]
fn seek_past_eof_emits_valid_empty_stream_matching_head_probe() {
    let pcm = support::sine_pcm(440.0, 48_000, 2, 48_000, 0.5);
    let wav = support::make_wav(48_000, 2, &pcm, None);
    let tmp = support::TempAudio::write("wav", &wav).unwrap();

    // Opus: valid empty Ogg stream (OpusHead + OpusTags + empty EOS page, 0 packets).
    let opus_cfg = TranscodeConfig {
        target: TargetCodec::Opus,
        bitrate_kbps: 128,
        max_sample_rate: None,
        max_channels: None,
        time_offset: Duration::from_secs(10),
        estimate_content_length: true,
        container_hint: "wav".to_owned(),
        codec_hint: "pcm".to_owned(),
    };
    let head = probe_head_only(tmp.open().unwrap(), &opus_cfg).unwrap();
    let (len, actual_start, bytes, mm) = run_all(tmp.open().unwrap(), &opus_cfg).unwrap();
    assert!(!mm);
    assert_eq!(actual_start, Duration::from_secs(1));
    assert_eq!(head.actual_start, actual_start);
    assert_eq!(len, head.content_length);
    assert_eq!(len, Some(u64::try_from(bytes.len()).unwrap()));
    let mut reader = OggOpusReader::new(Cursor::new(&bytes)).unwrap();
    assert!(reader.read_packet().unwrap().is_none());

    // MP3 and AAC: 0 bytes.
    for target in [TargetCodec::Mp3, TargetCodec::Aac] {
        let cfg = TranscodeConfig {
            target,
            bitrate_kbps: 128,
            max_sample_rate: None,
            max_channels: None,
            time_offset: Duration::from_secs(10),
            estimate_content_length: true,
            container_hint: "wav".to_owned(),
            codec_hint: "pcm".to_owned(),
        };
        let (len, _, bytes, mm) = run_all(tmp.open().unwrap(), &cfg).unwrap();
        assert!(!mm);
        assert_eq!(bytes, [] as [u8; 0]);
        if matches!(target, TargetCodec::Mp3) {
            assert_eq!(len, Some(0));
        } else {
            assert_eq!(len, None);
        }
    }
}

#[test]
fn lying_container_headers_trigger_exact_length_backstop_without_corruption() {
    // 1. Short file: WAV header promises 2 s (384_000 bytes), file actually holds 0.5 s (96_000 bytes).
    let half_sec = support::sine_pcm(440.0, 48_000, 2, 24_000, 0.5);
    let short_wav = support::make_wav(48_000, 2, &half_sec, Some(384_000));
    let tmp_short = support::TempAudio::write("wav", &short_wav).unwrap();

    for target in [TargetCodec::Opus, TargetCodec::Mp3] {
        let cfg = TranscodeConfig {
            target,
            bitrate_kbps: 128,
            max_sample_rate: None,
            max_channels: None,
            time_offset: Duration::ZERO,
            estimate_content_length: true,
            container_hint: "wav".to_owned(),
            codec_hint: "pcm".to_owned(),
        };
        let (declared, _, bytes, mismatch) = run_all(tmp_short.open().unwrap(), &cfg).unwrap();
        assert!(
            mismatch,
            "{target:?} short lying header must flag length_mismatch"
        );
        assert_eq!(declared, Some(u64::try_from(bytes.len()).unwrap()));
        if matches!(target, TargetCodec::Opus) {
            let mut reader = OggOpusReader::new(Cursor::new(&bytes)).unwrap();
            let mut count = 0usize;
            while reader.read_packet().unwrap().is_some() {
                count += 1;
            }
            assert!(count >= 100, "padded Opus stream must still decode cleanly");
        }
    }

    // 2. Long file: Ogg Opus stream whose EOS page lies with a smaller final granule
    //    than its actual packets? Better: FLAC whose STREAMINFO claims 24_000 samples while
    //    actual frames carry 72_000 samples -> backstop must cleanly close at predicted budget!
    let long_pcm = support::sine_pcm(440.0, 48_000, 2, 72_000, 0.5);
    let mut long_flac = support::make_flac(48_000, 2, &long_pcm);
    // Patch STREAMINFO total_samples (lower 36 bits of bytes 18..26) to claim 24_000 samples.
    let mut packed = u64::from_be_bytes(long_flac[18..26].try_into().unwrap());
    packed = (packed & !0x000F_FFFF_FFFF) | 0x5DC0u64;
    long_flac[18..26].copy_from_slice(&packed.to_be_bytes());
    let tmp_long = support::TempAudio::write("flac", &long_flac).unwrap();

    for target in [TargetCodec::Opus, TargetCodec::Mp3] {
        let cfg = TranscodeConfig {
            target,
            bitrate_kbps: 128,
            max_sample_rate: None,
            max_channels: None,
            time_offset: Duration::ZERO,
            estimate_content_length: true,
            container_hint: "flac".to_owned(),
            codec_hint: "flac".to_owned(),
        };
        let (declared, _, bytes, mismatch) = run_all(tmp_long.open().unwrap(), &cfg).unwrap();
        assert!(
            mismatch,
            "{target:?} over-long lying header must flag length_mismatch"
        );
        assert_eq!(declared, Some(u64::try_from(bytes.len()).unwrap()));
        if matches!(target, TargetCodec::Opus) {
            let mut reader = OggOpusReader::new(Cursor::new(&bytes)).unwrap();
            let mut saw_eos = false;
            while let Some(pkt) = reader.read_packet().unwrap() {
                saw_eos |= pkt.end_of_stream;
            }
            assert!(
                saw_eos,
                "truncated Opus stream must still terminate with valid EOS page"
            );
        }
    }
}

#[test]
fn hostile_headers_corrupt_streams_and_unseekable_offsets_fail_with_typed_codes() {
    // 1. >8 channels rejected before PCM allocation.
    let wav_10ch = support::make_wav(48_000, 10, &[0.0f32; 20], None);
    let tmp_10ch = support::TempAudio::write("wav", &wav_10ch).unwrap();
    let cfg = TranscodeConfig {
        target: TargetCodec::Opus,
        bitrate_kbps: 128,
        max_sample_rate: None,
        max_channels: None,
        time_offset: Duration::ZERO,
        estimate_content_length: false,
        container_hint: "wav".to_owned(),
        codec_hint: "pcm".to_owned(),
    };
    let err = TranscodePipeline::open_and_prime(tmp_10ch.open().unwrap(), &cfg, 4096)
        .err()
        .unwrap();
    assert_eq!(err.code(), failures::INVALID);
    assert_eq!(err.status(), 422);

    // 2. >384 kHz sample rate rejected before PCM allocation.
    let wav_768k = support::make_wav(768_000, 2, &[0.0f32; 16], None);
    let tmp_768k = support::TempAudio::write("wav", &wav_768k).unwrap();
    let err = TranscodePipeline::open_and_prime(tmp_768k.open().unwrap(), &cfg, 4096)
        .err()
        .unwrap();
    assert_eq!(err.code(), failures::INVALID);
    assert_eq!(err.status(), 422);

    // 3. Valid Ogg Opus header followed by 100 invalid Opus packets (TOC with illegal code-3
    //    frame count 0) fails fast at the 64-error cap instead of burning CPU.
    let mut bad_ogg = Vec::new();
    let mut mux =
        timbre_edge_codec::ogg::OggOpusMuxer::new(2, 312, 48_000, 0xCAFE_BABE, &mut bad_ogg);
    let corrupt_pkt = [0xFFu8, 0x00, 0x00, 0x00]; // code-3 M=0 -> invalid Opus packet
    for _ in 0..100 {
        mux.push_packet(&corrupt_pkt, 960, &mut bad_ogg).unwrap();
    }
    mux.finish(100 * 960, &mut bad_ogg);
    let tmp_bad = support::TempAudio::write("opus", &bad_ogg).unwrap();
    let opus_in_cfg = TranscodeConfig {
        target: TargetCodec::Mp3,
        bitrate_kbps: 128,
        max_sample_rate: None,
        max_channels: None,
        time_offset: Duration::ZERO,
        estimate_content_length: false,
        container_hint: "ogg".to_owned(),
        codec_hint: "opus".to_owned(),
    };
    let err = TranscodePipeline::open_and_prime(tmp_bad.open().unwrap(), &opus_in_cfg, 4096)
        .err()
        .unwrap();
    assert_eq!(err.code(), failures::INVALID);

    // 4. Unseekable raw ADTS past 30 s returns 422 codec.unseekable.
    let pcm_short = support::sine_pcm(440.0, 44_100, 2, 44_100, 0.5);
    let adts = support::make_adts_aac(44_100, 2, &pcm_short, 128);
    let tmp_adts = support::TempAudio::write("aac", &adts).unwrap();
    let adts_cfg = TranscodeConfig {
        target: TargetCodec::Opus,
        bitrate_kbps: 128,
        max_sample_rate: None,
        max_channels: None,
        time_offset: Duration::from_secs(35),
        estimate_content_length: false,
        container_hint: "aac".to_owned(),
        codec_hint: "aac".to_owned(),
    };
    let err = TranscodePipeline::open_and_prime(tmp_adts.open().unwrap(), &adts_cfg, 4096)
        .err()
        .unwrap();
    assert_eq!(err.code(), failures::UNSEEKABLE);
    assert_eq!(err.status(), 422);
}

#[test]
fn padding_bomb_ogg_flood_and_extreme_samples_are_bounded() {
    // Lying tiny WAV claiming 1 hour of audio (estimate_content_length=true)
    // fails tail verification upfront and falls back cleanly to chunked framing
    // without padding 1 hour of silence or OOMing.
    let bomb_wav = support::make_wav(48_000, 1, &vec![0.1f32; 4_800], Some(48_000 * 3600));
    let tmp_bomb = support::TempAudio::write("wav", &bomb_wav).unwrap();
    let bomb_cfg = TranscodeConfig {
        target: TargetCodec::Opus,
        bitrate_kbps: 128,
        max_sample_rate: None,
        max_channels: None,
        time_offset: Duration::ZERO,
        estimate_content_length: true,
        container_hint: "wav".to_owned(),
        codec_hint: "pcm".to_owned(),
    };
    let head = probe_head_only(tmp_bomb.open().unwrap(), &bomb_cfg).unwrap();
    assert_eq!(head.content_length, None);
    let (declared, _, bytes, mismatch) = run_all(tmp_bomb.open().unwrap(), &bomb_cfg).unwrap();
    assert_eq!(declared, None);
    assert!(!mismatch);
    assert!(
        bytes.len() < 8_192,
        "lying 1-hour WAV must not pad silence, got {} bytes",
        bytes.len()
    );
    let (_, pcm) = decode_ogg_opus_pcm(&bytes).unwrap();
    assert_ne!(pcm.len(), 0);

    // Foreign-serial Ogg page flood after valid Opus headers hits MAX_SKIPPED_PAGES.
    let mut flood_ogg = Vec::new();
    let _mux =
        timbre_edge_codec::ogg::OggOpusMuxer::new(2, 312, 48_000, 0x1111_2222, &mut flood_ogg);
    let mut foreign = Vec::new();
    let _foreign_mux =
        timbre_edge_codec::ogg::OggOpusMuxer::new(2, 312, 48_000, 0x9999_8888, &mut foreign);
    let foreign_page = &foreign[..47];
    for _ in 0..1_050 {
        flood_ogg.extend_from_slice(foreign_page);
    }
    let tmp_flood = support::TempAudio::write("opus", &flood_ogg).unwrap();
    let opus_in_cfg = TranscodeConfig {
        target: TargetCodec::Mp3,
        bitrate_kbps: 128,
        max_sample_rate: None,
        max_channels: None,
        time_offset: Duration::ZERO,
        estimate_content_length: false,
        container_hint: "ogg".to_owned(),
        codec_hint: "opus".to_owned(),
    };
    let err = TranscodePipeline::open_and_prime(tmp_flood.open().unwrap(), &opus_in_cfg, 4096)
        .err()
        .unwrap();
    assert_eq!(err.code(), failures::INVALID);

    // Sanitizer clamps extreme finite values and exact_output_frames guards zero rate.
    assert!((timbre_edge_codec::dsp::sanitize(f32::MAX) - 4.0).abs() < f32::EPSILON);
    assert!((timbre_edge_codec::dsp::sanitize(-f32::MAX) + 4.0).abs() < f32::EPSILON);
    assert_eq!(timbre_edge_codec::dsp::sanitize(f32::NAN), 0.0);
    assert_eq!(
        timbre_edge_codec::resample::exact_output_frames(100, 0, 48_000),
        0
    );
}
