//! Transcode/decide consistency, Opus->Opus direct play, permit caps, config
//! validation, and absent-catalog tolerance tests.

#[expect(
    dead_code,
    reason = "each test binary uses a subset of the shared harness"
)]
mod support;

use std::time::Duration;

use timbre_edge_byteserve::serve_transcoded;
use timbre_kernel::block_on;
use timbre_kernel::media::{
    ClientCapabilities, CodecProfile, PlaybackDecision, TargetCodec, TranscodeReason,
    TranscodeRequest,
};
use timbre_kernel::testing::{json_field, json_string_field};
use timbre_stream::failures;

#[test]
fn opus_direct_plays_within_bitrate_and_transcodes_above() {
    let h = support::Harness::new("decide_opus", "", true);
    h.add_raw_file(
        "opus_track",
        b"dummy",
        "ogg",
        "opus",
        (Some(128), Some(48_000), Some(2)),
    );
    let ctx = h.ctx_as("alice");
    let media = h.media();

    let opus_caps = ClientCapabilities {
        direct_play: vec![CodecProfile {
            container: "ogg".to_owned(),
            codecs: vec!["opus".to_owned()],
            max_bitrate_kbps: Some(160),
            max_channels: Some(2),
            max_sample_rate: Some(48_000),
        }],
        transcode_targets: vec![TargetCodec::Opus],
        max_bitrate_kbps: Some(160),
        max_channels: Some(2),
        max_sample_rate: Some(48_000),
        ..ClientCapabilities::default()
    };
    let decision = block_on(media.decide(&ctx, "opus_track", opus_caps)).unwrap();
    assert!(matches!(
        decision,
        PlaybackDecision::DirectPlay { ref container, ref codec, .. }
            if container == "ogg" && codec == "opus"
    ));

    let low_br_caps = ClientCapabilities {
        direct_play: vec![CodecProfile {
            container: "ogg".to_owned(),
            codecs: vec!["opus".to_owned()],
            max_bitrate_kbps: Some(96),
            max_channels: Some(2),
            max_sample_rate: Some(48_000),
        }],
        transcode_targets: vec![TargetCodec::Opus],
        max_bitrate_kbps: Some(96),
        max_channels: Some(2),
        max_sample_rate: Some(48_000),
        ..ClientCapabilities::default()
    };
    let low_decision = block_on(media.decide(&ctx, "opus_track", low_br_caps)).unwrap();
    assert_eq!(
        low_decision,
        PlaybackDecision::Transcode {
            codec: TargetCodec::Opus,
            container: "ogg",
            bitrate_kbps: 96,
            sample_rate: 48_000,
            channels: 2,
            reason: TranscodeReason::BitrateExceeded,
        }
    );
}

#[test]
fn decide_output_matches_transcode_and_head_probe() {
    let h = support::Harness::new("decide_match", "", true);
    h.add_wav("hires", 96_000, 2, 48_000);
    let ctx = h.ctx_as("alice");
    let media = h.media();

    let caps = ClientCapabilities {
        direct_play: vec![CodecProfile {
            container: "mp3".to_owned(),
            codecs: vec!["mp3".to_owned()],
            max_bitrate_kbps: Some(320),
            max_channels: Some(2),
            max_sample_rate: Some(48_000),
        }],
        transcode_targets: vec![TargetCodec::Mp3],
        max_bitrate_kbps: Some(128),
        max_channels: Some(1),
        max_sample_rate: Some(48_000),
        ..ClientCapabilities::default()
    };
    let decision = block_on(media.decide(&ctx, "hires", caps)).unwrap();
    let PlaybackDecision::Transcode {
        codec,
        bitrate_kbps,
        sample_rate,
        channels,
        reason,
        ..
    } = decision
    else {
        panic!("expected transcode decision");
    };
    assert_eq!(codec, TargetCodec::Mp3);
    assert_eq!(bitrate_kbps, 128);
    assert_eq!(sample_rate, 48_000);
    assert_eq!(channels, 1);
    assert_eq!(reason, TranscodeReason::UnsupportedContainer);

    let req = TranscodeRequest {
        track_id: "hires".to_owned(),
        codec,
        bitrate_kbps: Some(bitrate_kbps),
        max_sample_rate: Some(sample_rate),
        max_channels: Some(channels),
        time_offset: Duration::ZERO,
        estimate_content_length: true,
        head_only: true,
        client: Some("test".to_owned()),
    };
    let head = block_on(media.transcode(&ctx, req.clone())).unwrap();
    let head_resp = serve_transcoded(head, true);
    assert_eq!(head_resp.status, 200);
    let head_len = head_resp.header("content-length").unwrap().to_vec();

    let mut full_req = req;
    full_req.head_only = false;
    let transcoded = block_on(media.transcode(&ctx, full_req)).unwrap();
    let declared = transcoded.content_length.unwrap();
    assert_eq!(declared.to_string().as_bytes(), head_len.as_slice());
    let mut body = transcoded.body.unwrap();
    let bytes = support::drain_all(&mut body).unwrap();
    assert_eq!(u64::try_from(bytes.len()).unwrap(), declared);
    // Verify the emitted MP3 header matches decide's 48 kHz mono 128 kbps contract:
    // sync=0xFFE, MPEG-1 (bits 4..3=11), Layer III (2..1=01), bitrate idx 9 (128k),
    // rate idx 1 (48 kHz), channel mode 3 (mono = bits 7..6 = 11).
    assert!(bytes.len() >= 4);
    assert_eq!(bytes[0], 0xFF);
    assert_eq!(bytes[1] & 0xFE, 0xFA);
    assert_eq!((bytes[2] >> 4) & 0x0F, 9);
    assert_eq!((bytes[2] >> 2) & 0x03, 1);
    assert_eq!((bytes[3] >> 6) & 0x03, 3);
}

#[test]
fn decide_fails_closed_on_unknown_metadata_and_picks_rate_compatible_target() {
    let h = support::Harness::new("decide_fail_closed", "", true);
    let ctx = h.ctx_as("alice");
    let media = h.media();
    // Unknown source metadata fails closed against client ceilings instead of
    // passing DirectPlay; target selection skips Opus when max_sample_rate < 48k.
    h.add_raw_file("unknown_meta", b"dummy", "flac", "flac", (None, None, None));
    let limited_caps = ClientCapabilities {
        direct_play: vec![CodecProfile {
            container: "flac".to_owned(),
            codecs: vec!["flac".to_owned()],
            max_bitrate_kbps: Some(320),
            max_channels: Some(2),
            max_sample_rate: Some(44_100),
        }],
        transcode_targets: vec![TargetCodec::Opus, TargetCodec::Mp3],
        max_bitrate_kbps: Some(128),
        max_channels: Some(2),
        max_sample_rate: Some(44_100),
        ..ClientCapabilities::default()
    };
    let picked = block_on(media.decide(&ctx, "unknown_meta", limited_caps.clone())).unwrap();
    assert_eq!(
        picked,
        PlaybackDecision::Transcode {
            codec: TargetCodec::Mp3,
            container: "mp3",
            bitrate_kbps: 128,
            sample_rate: 32_000,
            channels: 2,
            reason: TranscodeReason::ChannelsExceeded,
        }
    );
    h.add_raw_file(
        "hires_44_family",
        b"dummy",
        "flac",
        "flac",
        (Some(128), Some(88_200), Some(2)),
    );
    let picked_44 = block_on(media.decide(&ctx, "hires_44_family", limited_caps)).unwrap();
    assert_eq!(
        picked_44,
        PlaybackDecision::Transcode {
            codec: TargetCodec::Mp3,
            container: "mp3",
            bitrate_kbps: 128,
            sample_rate: 44_100,
            channels: 2,
            reason: TranscodeReason::SampleRateExceeded,
        }
    );
}

#[test]
fn permits_enforce_global_and_per_user_caps_and_release_on_drop_and_eof() {
    let cfg = r"
[stream]
max_concurrent_direct = 3
max_direct_per_user = 2
max_concurrent_transcodes = 2
max_transcodes_per_user = 1
";
    let h = support::Harness::new("permits", cfg, true);
    h.add_wav("t1", 48_000, 2, 48_000);
    let alice = h.ctx_as("alice");
    let bob = h.ctx_as("bob");
    let media = h.media();

    // Direct per-user cap = 2, global cap = 3.
    let a1 = block_on(media.open(&alice, "t1")).unwrap();
    let a2 = block_on(media.open(&alice, "t1")).unwrap();
    let err = block_on(media.open(&alice, "t1")).err().unwrap();
    assert_eq!(err.code(), failures::OVERLOADED);
    assert_eq!(err.status(), 503);

    // Bob can still take slot 3, then global cap blocks bob's second slot.
    let b1 = block_on(media.open(&bob, "t1")).unwrap();
    let err = block_on(media.open(&bob, "t1")).err().unwrap();
    assert_eq!(err.code(), failures::OVERLOADED);

    // Dropping a1 releases alice's slot immediately.
    drop(a1);
    let a3 = block_on(media.open(&alice, "t1")).unwrap();
    drop((a2, a3, b1));

    // Transcode per-user cap = 1, global cap = 2.
    let make_req = |head_only: bool| TranscodeRequest {
        track_id: "t1".to_owned(),
        codec: TargetCodec::Opus,
        bitrate_kbps: None,
        max_sample_rate: None,
        max_channels: None,
        time_offset: Duration::ZERO,
        estimate_content_length: true,
        head_only,
        client: Some("permits".to_owned()),
    };
    let ta = block_on(media.transcode(&alice, make_req(false))).unwrap();
    let err = block_on(media.transcode(&alice, make_req(false)))
        .err()
        .unwrap();
    assert_eq!(err.code(), failures::OVERLOADED);
    assert_eq!(err.status(), 503);

    // Bob gets global slot 2; now global transcode pool is full.
    let tb = block_on(media.transcode(&bob, make_req(false))).unwrap();

    // Exact-length Opus head_only probe uses transcode_pool and fails when full.
    let heavy_head_err = block_on(media.transcode(&alice, make_req(true)))
        .err()
        .unwrap();
    assert_eq!(heavy_head_err.code(), failures::OVERLOADED);
    assert_eq!(heavy_head_err.status(), 503);

    // Lightweight head_only probe (no exact-length scan) succeeds while
    // transcode_pool is full (uses direct_pool), and fails with 503
    // stream.overloaded when direct_pool is saturated.
    let mut light_head_req = make_req(true);
    light_head_req.estimate_content_length = false;
    let head = block_on(media.transcode(&alice, light_head_req.clone())).unwrap();
    assert!(head.body.is_none());
    assert!(head.content_length.is_none());
    let d1 = block_on(media.open(&alice, "t1")).unwrap();
    let d2 = block_on(media.open(&alice, "t1")).unwrap();
    let head_err = block_on(media.transcode(&alice, light_head_req))
        .err()
        .unwrap();
    assert_eq!(head_err.code(), failures::OVERLOADED);
    assert_eq!(head_err.status(), 503);
    drop((d1, d2));

    // Draining ta to EOF and dropping releases alice's slot.
    let mut ta_body = ta.body.unwrap();
    let _ = support::drain_all(&mut ta_body).unwrap();
    drop(ta_body);
    let ta2 = block_on(media.transcode(&alice, make_req(false))).unwrap();
    drop((ta2, tb));

    // User named "anonymous" must not share a permit bucket with unauthenticated calls.
    let anon_user = h.ctx_as("anonymous");
    let unauth = h.ctx_anonymous();
    let u1 = block_on(media.open(&anon_user, "t1")).unwrap();
    let u2 = block_on(media.open(&anon_user, "t1")).unwrap();
    let g1 = block_on(media.open(&unauth, "t1")).unwrap();
    drop((u1, u2, g1));

    h.flush_logs();
    let overloaded_lines = h.logs.lines_for("stream.overloaded");
    assert_eq!(overloaded_lines.len(), 5);
    let head_lines: Vec<_> = h
        .logs
        .lines_for("stream.audio_served")
        .into_iter()
        .filter(|l| json_string_field(l, "outcome").as_deref() == Some("head_only"))
        .collect();
    assert_eq!(head_lines.len(), 1);
    assert_eq!(
        json_field(&head_lines[0], "bytes_handed").as_deref(),
        Some("0")
    );
    assert_eq!(
        json_string_field(&head_lines[0], "end").as_deref(),
        Some("done")
    );
}

#[test]
fn config_validation_rejects_bad_bounds_and_unknown_fields_and_tolerates_missing_catalog() {
    // Unknown field denied.
    let err = support::Harness::try_new("bad_field", "[stream]\nunknown_key = 1\n", true)
        .err()
        .unwrap();
    assert_eq!(err.status(), 500);

    // Out-of-range caps and bitrates rejected with stream.invalid_config.
    for bad in [
        "[stream]\nmax_concurrent_transcodes = 0\n",
        "[stream]\nmax_transcodes_per_user = 99\n",
        "[stream]\nmax_concurrent_direct = 0\n",
        "[stream]\nmax_direct_per_user = 500\n",
        "[stream]\ndefault_opus_kbps = 2\n",
        "[stream]\ndefault_mp3_kbps = 16\n",
        "[stream]\ndefault_aac_kbps = 500\n",
    ] {
        let err = support::Harness::try_new("bad_bound", bad, true)
            .err()
            .unwrap();
        assert_eq!(
            err.code(),
            failures::INVALID_CONFIG,
            "expected invalid_config for {bad}"
        );
    }

    // Absent Catalog returns 503 stream.catalog_unavailable on open, transcode, and decide.
    let h = support::Harness::new("no_cat", "", false);
    let ctx = h.ctx_as("alice");
    let media = h.media();
    assert_eq!(
        block_on(media.open(&ctx, "x")).err().unwrap().code(),
        failures::CATALOG_UNAVAILABLE
    );
    assert_eq!(
        block_on(media.decide(&ctx, "x", ClientCapabilities::default()))
            .err()
            .unwrap()
            .code(),
        failures::CATALOG_UNAVAILABLE
    );
    let req = TranscodeRequest {
        track_id: "x".to_owned(),
        codec: TargetCodec::Opus,
        bitrate_kbps: None,
        max_sample_rate: None,
        max_channels: None,
        time_offset: Duration::ZERO,
        estimate_content_length: false,
        head_only: false,
        client: None,
    };
    assert_eq!(
        block_on(media.transcode(&ctx, req)).err().unwrap().code(),
        failures::CATALOG_UNAVAILABLE
    );
}
