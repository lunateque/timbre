//! Seek-past-EOF clamping for Ogg Opus and raw ADTS streams on both `HEAD`
//! (`probe_head_only`) and `GET` (`TranscodePipeline::open_and_prime`).

#[expect(
    dead_code,
    reason = "each test binary uses a subset of the shared audio fixture helpers"
)]
mod support;

use std::io::Cursor;
use std::time::Duration;

use opus_pure::OggOpusReader;
use rusty_aac::{adts_raw_blocks, parse_adts};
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

fn adts_exact_duration(bytes: &[u8], sample_rate: u32) -> Result<Duration, String> {
    let mut pos = 0usize;
    let mut samples = 0u64;
    while pos + 7 <= bytes.len() {
        let slice = bytes
            .get(pos..pos + 7)
            .ok_or_else(|| "truncated ADTS frame".to_owned())?;
        let hdr = parse_adts(slice).map_err(|e| format!("bad ADTS header: {e:?}"))?;
        let blocks = 1u64 + u64::from(adts_raw_blocks(slice));
        samples += blocks * 1024;
        pos += hdr.frame_length;
    }
    if pos != bytes.len() {
        return Err(format!("trailing ADTS bytes: {pos} != {}", bytes.len()));
    }
    let sr = u128::from(sample_rate);
    let total = u128::from(samples);
    let secs = u64::try_from(total / sr).map_err(|e| e.to_string())?;
    let nanos = u32::try_from((total % sr) * 1_000_000_000 / sr).map_err(|e| e.to_string())?;
    Ok(Duration::new(secs, nanos))
}

#[test]
fn ogg_opus_seek_past_eof_clamps_actual_start_to_total_duration() {
    // 1 second of 48 kHz stereo PCM encoded as Ogg Opus.
    let pcm = support::sine_pcm(440.0, 48_000, 2, 48_000, 0.5);
    let opus_bytes = support::make_ogg_opus(2, &pcm, 128);
    let tmp = support::TempAudio::write("opus", &opus_bytes).unwrap();
    let expected_total = Duration::from_secs(1);

    for target in [TargetCodec::Opus, TargetCodec::Mp3] {
        let cfg = TranscodeConfig {
            target,
            bitrate_kbps: 128,
            max_sample_rate: None,
            max_channels: None,
            time_offset: Duration::from_secs(10),
            estimate_content_length: true,
            container_hint: "ogg".to_owned(),
            codec_hint: "opus".to_owned(),
        };
        let head = probe_head_only(tmp.open().unwrap(), &cfg).unwrap();
        let (len, actual_start, bytes, mismatch) = run_all(tmp.open().unwrap(), &cfg).unwrap();
        assert!(!mismatch, "{target:?} unexpected length mismatch");
        assert_eq!(head.actual_start, expected_total);
        assert_eq!(actual_start, expected_total);
        assert_eq!(len, head.content_length);
        assert_eq!(len, Some(u64::try_from(bytes.len()).unwrap()));
        match target {
            TargetCodec::Opus => {
                let mut reader = OggOpusReader::new(Cursor::new(&bytes)).unwrap();
                assert!(reader.read_packet().unwrap().is_none());
            }
            TargetCodec::Mp3 => assert_eq!(bytes, [] as [u8; 0]),
            TargetCodec::Aac => {}
        }
    }
}

#[test]
fn raw_adts_seek_past_eof_clamps_under_30s_and_rejects_over_30s() {
    let pcm = support::sine_pcm(440.0, 44_100, 2, 44_100, 0.5);
    let adts = support::make_adts_aac(44_100, 2, &pcm, 128);
    let expected_total = adts_exact_duration(&adts, 44_100).unwrap();
    let tmp = support::TempAudio::write("aac", &adts).unwrap();

    // Seek past EOF within 30 s with estimate_content_length=true clamps cleanly
    // to exact total duration on both HEAD and GET.
    for target in [TargetCodec::Opus, TargetCodec::Mp3] {
        let cfg = TranscodeConfig {
            target,
            bitrate_kbps: 128,
            max_sample_rate: None,
            max_channels: None,
            time_offset: Duration::from_secs(5),
            estimate_content_length: true,
            container_hint: "aac".to_owned(),
            codec_hint: "aac".to_owned(),
        };
        let head = probe_head_only(tmp.open().unwrap(), &cfg).unwrap();
        let (len, actual_start, bytes, mismatch) = run_all(tmp.open().unwrap(), &cfg).unwrap();
        assert!(!mismatch, "{target:?} unexpected length mismatch");
        assert_eq!(head.actual_start, expected_total);
        assert_eq!(actual_start, expected_total);
        assert_eq!(len, head.content_length);
        assert_eq!(len, Some(u64::try_from(bytes.len()).unwrap()));
        match target {
            TargetCodec::Opus => {
                let mut reader = OggOpusReader::new(Cursor::new(&bytes)).unwrap();
                assert!(reader.read_packet().unwrap().is_none());
            }
            TargetCodec::Mp3 => assert_eq!(bytes, [] as [u8; 0]),
            TargetCodec::Aac => {}
        }
    }

    // Offsets over 30 s remain rejected with 422 codec.unseekable on both HEAD and GET.
    let too_far = TranscodeConfig {
        target: TargetCodec::Mp3,
        bitrate_kbps: 128,
        max_sample_rate: None,
        max_channels: None,
        time_offset: Duration::from_secs(35),
        estimate_content_length: true,
        container_hint: "aac".to_owned(),
        codec_hint: "aac".to_owned(),
    };
    let head_err = probe_head_only(tmp.open().unwrap(), &too_far).unwrap_err();
    assert_eq!(head_err.code(), failures::UNSEEKABLE);
    assert_eq!(head_err.status(), 422);
    let get_err = TranscodePipeline::open_and_prime(tmp.open().unwrap(), &too_far, 4096)
        .err()
        .unwrap();
    assert_eq!(get_err.code(), failures::UNSEEKABLE);
    assert_eq!(get_err.status(), 422);
}
