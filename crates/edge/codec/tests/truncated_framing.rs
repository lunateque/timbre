//! Regression tests for exact-length transcode framing on truncated and
//! lying-header files across WAV, FLAC, M4A, and Ogg Opus.
//!
//! When `estimate_content_length = true`, a file whose header declares far more
//! audio than physically exists must never commit a fixed `Content-Length` that
//! later aborts mid-stream; instead both `HEAD` and `GET` must omit
//! `Content-Length` (chunked transfer framing) and deliver every available
//! frame cleanly to EOF.

#[expect(
    dead_code,
    reason = "each test binary uses a subset of the shared codec fixture"
)]
mod support;

use std::io::Cursor;
use std::time::Duration;

use opus_pure::OggOpusReader;
use timbre_edge_codec::{ProbeInfo, TranscodeConfig, TranscodePipeline, probe_head_only};
use timbre_kernel::media::TargetCodec;

const STREAM_STEP: usize = 64 * 1024;

fn drain(file: std::fs::File, cfg: &TranscodeConfig) -> Result<(ProbeInfo, Vec<u8>, bool), String> {
    let (probe, mut pipe, first) = TranscodePipeline::open_and_prime(file, cfg, STREAM_STEP)
        .map_err(|e| format!("open_and_prime: {}", e.code().as_str()))?;
    let mut out = first.bytes;
    let mut mismatch = first.length_mismatch;
    let mut eof = first.eof;
    while !eof {
        let step = pipe
            .next_step(STREAM_STEP)
            .map_err(|e| format!("next_step: {}", e.code().as_str()))?;
        out.extend_from_slice(&step.bytes);
        mismatch |= step.length_mismatch;
        eof = step.eof;
    }
    Ok((probe, out, mismatch))
}

fn cfg(target: TargetCodec, container: &str, codec: &str) -> TranscodeConfig {
    TranscodeConfig {
        target,
        bitrate_kbps: 128,
        max_sample_rate: None,
        max_channels: None,
        time_offset: Duration::ZERO,
        estimate_content_length: true,
        container_hint: container.to_owned(),
        codec_hint: codec.to_owned(),
    }
}

#[test]
fn truncated_wav_and_flac_fall_back_to_chunked_instead_of_aborting_mid_stream() {
    // 6 s of real 48 kHz stereo PCM exceeds one 64 KiB encoded priming step at
    // 128 kbps (~4 s), so a header promising 60 s used to commit Content-Length
    // before failing mid-stream once EOF arrived at 6 s.
    let six_secs = support::sine_pcm(440.0, 48_000, 2, 48_000 * 6, 0.5);

    // 1. Truncated WAV claiming 60 s of 16-bit stereo PCM (11_520_000 bytes).
    let trunc_wav = support::make_wav(48_000, 2, &six_secs, Some(48_000 * 60 * 4));
    let tmp_wav = support::TempAudio::write("wav", &trunc_wav).unwrap();

    // 2. Truncated FLAC whose STREAMINFO claims 60 s (2_880_000 samples) while
    //    only 6 s of FLAC frames exist on disk.
    let mut trunc_flac = support::make_flac(48_000, 2, &six_secs);
    let mut packed = u64::from_be_bytes(trunc_flac[18..26].try_into().unwrap());
    packed = (packed & !0x000F_FFFF_FFFF) | (48_000u64 * 60);
    trunc_flac[18..26].copy_from_slice(&packed.to_be_bytes());
    let tmp_flac = support::TempAudio::write("flac", &trunc_flac).unwrap();

    for (label, tmp, container, codec) in [
        ("wav", &tmp_wav, "wav", "pcm"),
        ("flac", &tmp_flac, "flac", "flac"),
    ] {
        for target in [TargetCodec::Opus, TargetCodec::Mp3] {
            let c = cfg(target, container, codec);
            let head = probe_head_only(tmp.open().unwrap(), &c).unwrap();
            let (probe, bytes, _) = drain(tmp.open().unwrap(), &c)
                .unwrap_or_else(|e| panic!("{label}->{target:?} aborted mid-stream: {e}"));

            assert_eq!(
                head.content_length, None,
                "{label}->{target:?} HEAD must omit Content-Length on truncated source"
            );
            assert_eq!(
                probe.content_length, None,
                "{label}->{target:?} GET must omit Content-Length on truncated source"
            );
            // ~6 s at 128 kbps is ~96 KiB (definitely far below 60 s = ~960 KiB).
            assert!(
                bytes.len() > 64_000 && bytes.len() < 160_000,
                "{label}->{target:?} unexpected streamed length: {} bytes",
                bytes.len()
            );
            if matches!(target, TargetCodec::Opus) {
                let mut reader = OggOpusReader::new(Cursor::new(&bytes)).unwrap();
                let mut saw_eos = false;
                while let Some(pkt) = reader.read_packet().unwrap() {
                    saw_eos |= pkt.end_of_stream;
                }
                assert!(saw_eos, "{label}->Opus stream must end with clean EOS");
            }
        }
    }
}

#[test]
fn truncated_ogg_opus_falls_back_to_chunked_and_delivers_intact_pages_cleanly() {
    let six_secs = support::sine_pcm(440.0, 48_000, 2, 48_000 * 6, 0.5);
    let full_opus = support::make_ogg_opus(2, &six_secs, 128);
    // Cut mid-page so the file ends with an incomplete Ogg page and no EOS flag.
    let cut_len = full_opus.len() - 120;
    let tmp_opus = support::TempAudio::write("opus", &full_opus[..cut_len]).unwrap();

    for target in [TargetCodec::Opus, TargetCodec::Mp3] {
        let c = cfg(target, "ogg", "opus");
        let head = probe_head_only(tmp_opus.open().unwrap(), &c).unwrap();
        let (probe, bytes, _) = drain(tmp_opus.open().unwrap(), &c)
            .unwrap_or_else(|e| panic!("truncated ogg_opus->{target:?} failed: {e}"));
        assert_eq!(head.content_length, None);
        assert_eq!(probe.content_length, None);
        assert!(
            bytes.len() > 40_000,
            "truncated ogg_opus->{target:?} lost valid audio: {} bytes",
            bytes.len()
        );
    }

    // Also test a lying EOS granule claiming 60 s on 6 s of actual audio pages:
    // bisection against the tail detects the discrepancy and omits Content-Length.
    let mut lying_ogg = full_opus;
    // Patch the EOS page granule position to 60 s (2_880_312) and recompute CRC.
    let eos_pos = lying_ogg
        .windows(4)
        .rposition(|w| w == b"OggS")
        .expect("eos page");
    lying_ogg[eos_pos + 6..eos_pos + 14].copy_from_slice(&(48_000u64 * 60 + 312).to_le_bytes());
    lying_ogg[eos_pos + 22..eos_pos + 26].copy_from_slice(&[0u8; 4]);
    let crc = timbre_edge_codec::ogg::ogg_crc32(&lying_ogg[eos_pos..]);
    lying_ogg[eos_pos + 22..eos_pos + 26].copy_from_slice(&crc.to_le_bytes());
    let tmp_lying = support::TempAudio::write("opus", &lying_ogg).unwrap();

    let c = cfg(TargetCodec::Opus, "ogg", "opus");
    let head = probe_head_only(tmp_lying.open().unwrap(), &c).unwrap();
    let (probe, bytes, _) = drain(tmp_lying.open().unwrap(), &c).unwrap();
    assert_eq!(head.content_length, None);
    assert_eq!(probe.content_length, None);
    assert!(bytes.len() > 20_000 && bytes.len() < 160_000);
}

#[test]
fn intact_long_containers_retain_exact_content_length_after_tail_check() {
    // 7 s exceeds the 5 s tail-verification threshold so intact WAV, FLAC, M4A,
    // and Ogg Opus all exercise the tail verifier and keep exact Content-Length.
    let seven_secs = support::sine_pcm(440.0, 48_000, 2, 48_000 * 7, 0.5);
    let wav = support::make_wav(48_000, 2, &seven_secs, None);
    let flac = support::make_flac(48_000, 2, &seven_secs);
    let m4a = support::m4a::make_m4a_aac(48_000, 2, &seven_secs, 128);
    let opus = support::make_ogg_opus(2, &seven_secs, 128);

    let tmp_wav = support::TempAudio::write("wav", &wav).unwrap();
    let tmp_flac = support::TempAudio::write("flac", &flac).unwrap();
    let tmp_m4a = support::TempAudio::write("m4a", &m4a).unwrap();
    let tmp_opus = support::TempAudio::write("opus", &opus).unwrap();

    for (label, tmp, container, codec) in [
        ("wav", &tmp_wav, "wav", "pcm"),
        ("flac", &tmp_flac, "flac", "flac"),
        ("m4a", &tmp_m4a, "mp4", "aac"),
        ("opus", &tmp_opus, "ogg", "opus"),
    ] {
        for target in [TargetCodec::Opus, TargetCodec::Mp3] {
            let c = cfg(target, container, codec);
            let head = probe_head_only(tmp.open().unwrap(), &c).unwrap();
            let (probe, bytes, mismatch) = drain(tmp.open().unwrap(), &c).unwrap();
            assert!(!mismatch, "{label}->{target:?} unexpected length mismatch");
            assert_eq!(
                head.content_length, probe.content_length,
                "{label}->{target:?} HEAD vs GET mismatch"
            );
            assert_eq!(
                probe.content_length,
                Some(u64::try_from(bytes.len()).unwrap()),
                "{label}->{target:?} intact file must preserve exact Content-Length"
            );
        }
    }
}
