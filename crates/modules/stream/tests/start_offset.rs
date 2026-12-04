//! Verify exact transcode start offset propagation from codec -> stream -> byteserve
//! on both GET and HEAD responses.

#[expect(
    dead_code,
    reason = "each test binary uses a subset of the shared harness"
)]
mod support;

use std::time::Duration;

use timbre_edge_byteserve::serve_transcoded;
use timbre_kernel::block_on;
use timbre_kernel::http::Body;
use timbre_kernel::media::{TargetCodec, TranscodeRequest};

#[test]
fn transcoded_get_and_head_emit_exact_x_timbre_start_ms() {
    let h = support::Harness::new("start_offset", "", true);
    // 2 seconds of 48 kHz stereo PCM.
    h.add_wav("track1", 48_000, 2, 96_000);
    let ctx = h.ctx_as("alice");
    let media = h.media();

    let offset = Duration::from_millis(750);
    let head_req = TranscodeRequest {
        track_id: "track1".to_owned(),
        codec: TargetCodec::Opus,
        bitrate_kbps: Some(128),
        max_sample_rate: None,
        max_channels: None,
        time_offset: offset,
        estimate_content_length: true,
        head_only: true,
        client: Some("offset-test".to_owned()),
    };
    let head = block_on(media.transcode(&ctx, head_req.clone())).unwrap();
    assert_eq!(head.actual_start, offset);
    let head_len = head.content_length;
    let head_resp = serve_transcoded(head, true);
    assert_eq!(head_resp.status, 200);
    assert_eq!(
        head_resp.header("x-timbre-start-ms"),
        Some(b"750".as_slice())
    );
    assert!(matches!(head_resp.body, Body::Empty));

    let mut get_req = head_req;
    get_req.head_only = false;
    let transcoded = block_on(media.transcode(&ctx, get_req)).unwrap();
    assert_eq!(transcoded.actual_start, offset);
    assert_eq!(transcoded.content_length, head_len);
    let get_resp = serve_transcoded(transcoded, false);
    assert_eq!(get_resp.status, 200);
    assert_eq!(
        get_resp.header("x-timbre-start-ms"),
        Some(b"750".as_slice())
    );
    let Body::Stream(mut stream) = get_resp.body else {
        panic!("expected streaming body on GET");
    };
    let bytes = support::drain_all(&mut stream).unwrap();
    assert_eq!(Some(u64::try_from(bytes.len()).unwrap()), head_len);

    // Zero offset emits x-timbre-start-ms: 0.
    let zero_req = TranscodeRequest {
        track_id: "track1".to_owned(),
        codec: TargetCodec::Opus,
        bitrate_kbps: Some(128),
        max_sample_rate: None,
        max_channels: None,
        time_offset: Duration::ZERO,
        estimate_content_length: false,
        head_only: true,
        client: None,
    };
    let zero_head = block_on(media.transcode(&ctx, zero_req)).unwrap();
    assert_eq!(zero_head.actual_start, Duration::ZERO);
    let zero_resp = serve_transcoded(zero_head, true);
    assert_eq!(zero_resp.header("x-timbre-start-ms"), Some(b"0".as_slice()));
}

#[test]
fn seeking_head_respects_transcode_pool_while_zero_offset_head_uses_direct_pool() {
    let cfg = "\
[stream]
max_concurrent_transcodes = 1
max_transcodes_per_user = 1
max_concurrent_direct = 4
max_direct_per_user = 4
";
    let h = support::Harness::new("head_pool", cfg, true);
    h.add_wav("track1", 48_000, 2, 96_000);
    let ctx = h.ctx_as("alice");
    let media = h.media();

    // Hold the single transcode permit with an active streaming GET.
    let active = block_on(media.transcode(
        &ctx,
        TranscodeRequest {
            track_id: "track1".to_owned(),
            codec: TargetCodec::Opus,
            bitrate_kbps: Some(128),
            max_sample_rate: None,
            max_channels: None,
            time_offset: Duration::ZERO,
            estimate_content_length: false,
            head_only: false,
            client: None,
        },
    ))
    .unwrap();

    // Seeking HEAD must acquire transcode_pool and fail with 503 stream.overloaded.
    let seek_head_req = TranscodeRequest {
        track_id: "track1".to_owned(),
        codec: TargetCodec::Opus,
        bitrate_kbps: Some(128),
        max_sample_rate: None,
        max_channels: None,
        time_offset: Duration::from_millis(500),
        estimate_content_length: true,
        head_only: true,
        client: None,
    };
    let err = block_on(media.transcode(&ctx, seek_head_req.clone()))
        .err()
        .unwrap();
    assert_eq!(err.code(), timbre_stream::failures::OVERLOADED);
    assert_eq!(err.status(), 503);

    // Zero-offset exact-length HEAD probes for Opus and MP3 scan source frames,
    // so they must also acquire transcode_pool and fail with 503 while full.
    for codec in [TargetCodec::Opus, TargetCodec::Mp3] {
        let exact_head_req = TranscodeRequest {
            track_id: "track1".to_owned(),
            codec,
            bitrate_kbps: Some(128),
            max_sample_rate: None,
            max_channels: None,
            time_offset: Duration::ZERO,
            estimate_content_length: true,
            head_only: true,
            client: None,
        };
        let err = block_on(media.transcode(&ctx, exact_head_req))
            .err()
            .unwrap();
        assert_eq!(err.code(), timbre_stream::failures::OVERLOADED);
        assert_eq!(err.status(), 503);
    }

    // Zero-offset HEAD without exact-length scanning (and AAC, which never scans
    // for exact length) still uses direct_pool and succeeds while transcode_pool is full.
    for (codec, estimate) in [(TargetCodec::Opus, false), (TargetCodec::Aac, true)] {
        let zero_head = block_on(media.transcode(
            &ctx,
            TranscodeRequest {
                track_id: "track1".to_owned(),
                codec,
                bitrate_kbps: Some(128),
                max_sample_rate: None,
                max_channels: None,
                time_offset: Duration::ZERO,
                estimate_content_length: estimate,
                head_only: true,
                client: None,
            },
        ))
        .unwrap();
        assert_eq!(zero_head.actual_start, Duration::ZERO);
    }

    // Releasing the active transcode frees transcode_pool for seeking and exact-length HEADs.
    drop(active);
    let sought = block_on(media.transcode(&ctx, seek_head_req)).unwrap();
    assert_eq!(sought.actual_start, Duration::from_millis(500));
    let exact_opus = block_on(media.transcode(
        &ctx,
        TranscodeRequest {
            track_id: "track1".to_owned(),
            codec: TargetCodec::Opus,
            bitrate_kbps: Some(128),
            max_sample_rate: None,
            max_channels: None,
            time_offset: Duration::ZERO,
            estimate_content_length: true,
            head_only: true,
            client: None,
        },
    ))
    .unwrap();
    assert_eq!(exact_opus.actual_start, Duration::ZERO);
    assert!(exact_opus.content_length.is_some());
}
