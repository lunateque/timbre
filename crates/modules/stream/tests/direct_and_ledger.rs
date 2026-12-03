//! Direct delivery (200/206/304/416/HEAD), mid-stream truncation, and
//! `stream.audio_served` RAII ledger tests.

#[expect(
    dead_code,
    reason = "each test binary uses a subset of the shared harness"
)]
mod support;

use timbre_edge_byteserve::{ServeOptions, serve_asset};
use timbre_kernel::block_on;
use timbre_kernel::http::{Body, Method};
use timbre_kernel::media::{Outcome, RangeAsk};
use timbre_kernel::testing::{json_field, json_string_field};
use timbre_stream::failures;

#[test]
fn direct_serving_200_206_and_client_clipping() {
    let h = support::Harness::new("direct_get", "", true);
    let payload: Vec<u8> = (0u8..=255).cycle().take(150_000).collect();
    h.add_raw_file(
        "t1",
        &payload,
        "flac",
        "flac",
        (Some(900), Some(44_100), Some(2)),
    );
    let ctx = h.ctx_as("alice");
    let media = h.media();

    // 1. Full 200 GET through byteserve, with overlong client label (>120 bytes) clipped.
    let asset = block_on(media.open(&ctx, "t1")).unwrap();
    let long_client = "a".repeat(200);
    let resp = serve_asset(
        &support::dummy_request(Method::Get, &[]),
        asset,
        &ServeOptions {
            client: Some(long_client),
            download_filename: None,
        },
    );
    assert_eq!(resp.status, 200);
    assert_eq!(resp.header("content-length"), Some(b"150000".as_slice()));
    let Body::Stream(mut stream) = resp.body else {
        panic!("expected streaming body");
    };
    let got = support::drain_all(&mut stream).unwrap();
    assert_eq!(got, payload);
    drop(stream);

    // 2. Partial 206 Range request.
    let asset = block_on(media.open(&ctx, "t1")).unwrap();
    let resp = serve_asset(
        &support::dummy_request(Method::Get, &[("range", "bytes=100-199")]),
        asset,
        &ServeOptions::default(),
    );
    assert_eq!(resp.status, 206);
    assert_eq!(
        resp.header("content-range"),
        Some(b"bytes 100-199/150000".as_slice())
    );
    let Body::Stream(mut stream) = resp.body else {
        panic!("expected partial stream");
    };
    let slice = support::drain_all(&mut stream).unwrap();
    assert_eq!(slice, &payload[100..=199]);
    drop(stream);

    h.flush_logs();
    let lines = h.logs.lines_for("stream.audio_served");
    assert_eq!(lines.len(), 2);
    assert_eq!(
        json_string_field(&lines[0], "outcome").as_deref(),
        Some("full")
    );
    assert_eq!(
        json_field(&lines[0], "bytes_handed").as_deref(),
        Some("150000")
    );
    assert_eq!(json_string_field(&lines[0], "end").as_deref(), Some("done"));
    assert_eq!(
        json_string_field(&lines[0], "user").as_deref(),
        Some("alice")
    );
    assert_eq!(json_string_field(&lines[0], "client").unwrap().len(), 120);

    assert_eq!(
        json_string_field(&lines[1], "outcome").as_deref(),
        Some("partial")
    );
    assert_eq!(
        json_string_field(&lines[1], "range").as_deref(),
        Some("100-199")
    );
    assert_eq!(
        json_field(&lines[1], "bytes_handed").as_deref(),
        Some("100")
    );
    assert_eq!(json_string_field(&lines[1], "end").as_deref(), Some("done"));
}

#[test]
fn direct_serving_304_416_and_head() {
    let h = support::Harness::new("direct_meta", "", true);
    let payload: Vec<u8> = (0u8..=255).cycle().take(150_000).collect();
    h.add_raw_file(
        "t1",
        &payload,
        "flac",
        "flac",
        (Some(900), Some(44_100), Some(2)),
    );
    let ctx = h.ctx_as("alice");
    let media = h.media();

    // Conditional 304 Not Modified.
    let asset = block_on(media.open(&ctx, "t1")).unwrap();
    let etag = format!("\"{}\"", asset.meta().validator.as_str());
    let resp = serve_asset(
        &support::dummy_request(Method::Get, &[("if-none-match", &etag)]),
        asset,
        &ServeOptions::default(),
    );
    assert_eq!(resp.status, 304);
    assert!(matches!(resp.body, Body::Empty));

    // Unsatisfiable 416.
    let asset = block_on(media.open(&ctx, "t1")).unwrap();
    let resp = serve_asset(
        &support::dummy_request(Method::Get, &[("range", "bytes=999999-1000000")]),
        asset,
        &ServeOptions::default(),
    );
    assert_eq!(resp.status, 416);

    // HEAD 200.
    let asset = block_on(media.open(&ctx, "t1")).unwrap();
    let resp = serve_asset(
        &support::dummy_request(Method::Head, &[]),
        asset,
        &ServeOptions::default(),
    );
    assert_eq!(resp.status, 200);
    assert!(matches!(resp.body, Body::Empty));

    h.flush_logs();
    let lines = h.logs.lines_for("stream.audio_served");
    assert_eq!(lines.len(), 3);
    assert_eq!(
        json_string_field(&lines[0], "outcome").as_deref(),
        Some("not_modified")
    );
    assert_eq!(json_string_field(&lines[0], "end").as_deref(), Some("done"));
    assert_eq!(
        json_string_field(&lines[1], "outcome").as_deref(),
        Some("unsatisfiable")
    );
    assert_eq!(json_string_field(&lines[1], "end").as_deref(), Some("done"));
    assert_eq!(
        json_string_field(&lines[2], "outcome").as_deref(),
        Some("head_only")
    );
    assert_eq!(json_string_field(&lines[2], "end").as_deref(), Some("done"));
}

#[test]
fn ledger_distinguishes_exact_length_drop_aborted_drop_before_deliver_and_truncation() {
    let h = support::Harness::new("ledger", "", true);
    let payload = vec![0x42u8; 150_000];
    let path = h.add_raw_file(
        "t1",
        &payload,
        "flac",
        "flac",
        (Some(800), Some(44_100), Some(2)),
    );
    let ctx = h.ctx_as("bob");
    let media = h.media();

    // 1. Exact-Content-Length drop WITHOUT polling trailing None -> MUST count as `done`.
    let asset = block_on(media.open(&ctx, "t1")).unwrap();
    let mut stream = asset
        .deliver(Outcome::Full, RangeAsk::None, Some("gpui"))
        .unwrap();
    let mut received = 0usize;
    while received < payload.len() {
        let chunk = support::next_chunk(&mut stream).unwrap().unwrap();
        received += chunk.len();
    }
    assert_eq!(received, payload.len());
    // Drop immediately without polling for None (as hyper does on exact Content-Length).
    drop(stream);

    // 2. Early drop after 1 chunk -> MUST count as `aborted`.
    let asset = block_on(media.open(&ctx, "t1")).unwrap();
    let mut stream = asset
        .deliver(Outcome::Full, RangeAsk::None, Some("gpui"))
        .unwrap();
    let first = support::next_chunk(&mut stream).unwrap().unwrap();
    assert!(first.len() < payload.len());
    drop(stream);

    // 3. Asset dropped BEFORE calling deliver -> MUST count as `error`.
    let asset = block_on(media.open(&ctx, "t1")).unwrap();
    drop(asset);

    // 4. Mid-stream truncation -> MUST return stream.truncated error and log `error`.
    let asset = block_on(media.open(&ctx, "t1")).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .open(&path)
        .unwrap()
        .set_len(1000)
        .unwrap();
    let mut stream = asset
        .deliver(Outcome::Full, RangeAsk::None, Some("gpui"))
        .unwrap();
    let err = support::drain_all(&mut stream).unwrap_err();
    assert_eq!(err.code(), failures::TRUNCATED);
    drop(stream);

    h.flush_logs();
    let lines = h.logs.lines_for("stream.audio_served");
    assert_eq!(lines.len(), 4);
    assert_eq!(json_string_field(&lines[0], "end").as_deref(), Some("done"));
    assert_eq!(
        json_string_field(&lines[1], "end").as_deref(),
        Some("aborted")
    );
    assert_eq!(
        json_string_field(&lines[2], "end").as_deref(),
        Some("error")
    );
    assert_eq!(
        json_string_field(&lines[2], "outcome").as_deref(),
        Some("error")
    );
    assert_eq!(
        json_string_field(&lines[3], "end").as_deref(),
        Some("error")
    );
}
