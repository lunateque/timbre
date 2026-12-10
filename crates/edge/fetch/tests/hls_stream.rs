//! Live loopback integration tests for `stream_hls_segments`: container
//! enforcement, `Fmp4` `#EXT-X-MAP` prepending, seeking, 403 manifest refresh,
//! `FormatChanged` detection, and SSRF segment guarding.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use timbre_edge_fetch::failures::{ADDRESS_FORBIDDEN, FORMAT_CHANGED, UNSUPPORTED_CONTAINER};
use timbre_edge_fetch::{
    Fetcher, HlsContainer, HlsPlaylist, HlsRefresher, HlsStreamRequest, collect_chunks,
    parse_media_playlist, stream_hls_segments, verify_playlist_compatible,
};
use timbre_kernel::Secret;

#[test]
fn mpegts_unknown_and_mapless_fmp4_require_transcode_and_refuse_raw_stream() {
    let (ctx, _logs) = common::test_ctx();
    let fetcher = Arc::new(Fetcher::new(common::loopback_policy(&[])).expect("fetcher"));

    let ts = parse_media_playlist(
        "https://cdn.example.com/p.m3u8",
        "#EXTM3U\n#EXTINF:4.0,\ns0.ts\n#EXT-X-ENDLIST\n",
    )
    .expect("ts parses");
    assert_eq!(ts.container, HlsContainer::MpegTs);
    assert!(ts.container.needs_transcode());
    assert!(ts.needs_transcode());

    let err = stream_hls_segments(
        ctx.clone(),
        Arc::clone(&fetcher),
        HlsStreamRequest {
            playlist: ts,
            declared_container: None,
            offset: Duration::ZERO,
            headers: Secret::new(Vec::new()),
            refresher: HlsRefresher::None,
        },
    )
    .err()
    .expect("MpegTs refused by raw-copy streamer");
    assert_eq!(err.code(), UNSUPPORTED_CONTAINER);

    let mapless_fmp4 = parse_media_playlist(
        "https://cdn.example.com/p.m3u8",
        "#EXTM3U\n#EXTINF:4.0,\ns0.m4s\n#EXT-X-ENDLIST\n",
    )
    .expect("mapless fmp4 parses");
    assert_eq!(mapless_fmp4.container, HlsContainer::Fmp4);
    assert!(mapless_fmp4.needs_transcode());
    let err_mapless = stream_hls_segments(
        ctx,
        fetcher,
        HlsStreamRequest {
            playlist: mapless_fmp4,
            declared_container: None,
            offset: Duration::ZERO,
            headers: Secret::new(Vec::new()),
            refresher: HlsRefresher::None,
        },
    )
    .err()
    .expect("fMP4 without EXT-X-MAP refused");
    assert_eq!(err_mapless.code(), UNSUPPORTED_CONTAINER);
}

#[expect(clippy::expect_used, reason = "test HLS server fixture")]
async fn spawn_fmp4_hls_server(
    mismatch_mode: Arc<AtomicBool>,
    init_fetches: Arc<AtomicUsize>,
) -> (SocketAddr, HlsPlaylist) {
    let addr = common::spawn_http_server(move |req| {
        let mismatch = Arc::clone(&mismatch_mode);
        let init_count = Arc::clone(&init_fetches);
        async move {
            let path = req.uri().path();
            let query = req.uri().query().unwrap_or("");
            match path {
                "/init.mp4" => {
                    init_count.fetch_add(1, Ordering::SeqCst);
                    common::bytes_response(200, "[INIT]")
                }
                "/seg0.m4s" => common::bytes_response(200, "[SEG0]"),
                "/seg1.m4s" if query == "tok=expired" => common::bytes_response(403, "expired"),
                "/seg1.m4s" => common::bytes_response(200, "[SEG1]"),
                "/seg2.m4s" => common::bytes_response(200, "[SEG2]"),
                "/refresh.m3u8" => {
                    let seg1_dur = if mismatch.load(Ordering::SeqCst) {
                        "7.0"
                    } else {
                        "5.0"
                    };
                    let body = format!(
                        "#EXTM3U\n#EXT-X-MAP:URI=\"/init.mp4?tok=fresh\"\n\
                         #EXTINF:5.0,\n/seg0.m4s?tok=fresh\n\
                         #EXTINF:{seg1_dur},\n/seg1.m4s?tok=fresh\n\
                         #EXTINF:5.0,\n/seg2.m4s?tok=fresh\n#EXT-X-ENDLIST\n"
                    );
                    common::bytes_response(200, body)
                }
                _ => common::bytes_response(404, "missing"),
            }
        }
    })
    .await;

    let manifest_url = format!("http://{addr}/index.m3u8");
    let initial_body = "\
#EXTM3U
#EXT-X-MAP:URI=\"/init.mp4?tok=old\"
#EXTINF:5.0,
/seg0.m4s?tok=old
#EXTINF:5.0,
/seg1.m4s?tok=expired
#EXTINF:5.0,
/seg2.m4s?tok=old
#EXT-X-ENDLIST
";
    let playlist = parse_media_playlist(&manifest_url, initial_body).expect("parse initial");
    (addr, playlist)
}

#[tokio::test]
async fn stream_hls_segments_prepends_fmp4_init_map_honors_seek_and_refreshes_on_403() {
    let mismatch = Arc::new(AtomicBool::new(false));
    let init_fetches = Arc::new(AtomicUsize::new(0));
    let (addr, playlist) =
        spawn_fmp4_hls_server(Arc::clone(&mismatch), Arc::clone(&init_fetches)).await;

    let (ctx, _logs) = common::test_ctx();
    let fetcher = Arc::new(Fetcher::new(common::loopback_policy(&[addr.port()])).expect("fetcher"));

    // Seek to 6s -> segment 1 (actual_start 5s), init map prepended once, seg1 refreshes on 403.
    let stream = stream_hls_segments(
        ctx,
        fetcher,
        HlsStreamRequest {
            playlist,
            declared_container: None,
            offset: Duration::from_secs(6),
            headers: Secret::new(Vec::new()),
            refresher: HlsRefresher::StaticUrl(Secret::new(format!("http://{addr}/refresh.m3u8"))),
        },
    )
    .expect("open stream");
    assert_eq!(stream.start_segment, 1);
    assert_eq!(stream.actual_start, Duration::from_secs(5));
    let bytes = collect_chunks(stream.body)
        .await
        .expect("stream with refresh succeeds");
    assert_eq!(bytes, b"[INIT][SEG1][SEG2]");
    assert_eq!(
        init_fetches.load(Ordering::SeqCst),
        1,
        "init map must not be duplicated after signed-URL refresh"
    );
}

#[tokio::test]
async fn stream_hls_segments_rejects_format_changed_and_ssrf_segment() {
    let mismatch = Arc::new(AtomicBool::new(true));
    let init_fetches = Arc::new(AtomicUsize::new(0));
    let (addr, playlist) = spawn_fmp4_hls_server(mismatch, init_fetches).await;

    let (ctx, _logs) = common::test_ctx();
    let fetcher = Arc::new(Fetcher::new(common::loopback_policy(&[addr.port()])).expect("fetcher"));

    // Refreshed manifest changes segment 1 duration from 5.0s to 7.0s -> FormatChanged.
    let stream_mismatch = stream_hls_segments(
        ctx.clone(),
        Arc::clone(&fetcher),
        HlsStreamRequest {
            playlist: playlist.clone(),
            declared_container: None,
            offset: Duration::from_secs(5),
            headers: Secret::new(Vec::new()),
            refresher: HlsRefresher::StaticUrl(Secret::new(format!("http://{addr}/refresh.m3u8"))),
        },
    )
    .expect("open mismatch stream");
    let err = collect_chunks(stream_mismatch.body)
        .await
        .expect_err("duration change must fail with FormatChanged");
    assert_eq!(err.code(), FORMAT_CHANGED);

    let manifest_url = format!("http://{addr}/index.m3u8");
    let shorter = parse_media_playlist(
        &manifest_url,
        "#EXTM3U\n#EXT-X-MAP:URI=\"/init.mp4\"\n#EXTINF:5.0,\n/seg0.m4s\n#EXT-X-ENDLIST\n",
    )
    .expect("shorter");
    let compat_err = verify_playlist_compatible(&playlist, &shorter)
        .expect_err("segment count change must fail");
    assert_eq!(compat_err.code(), FORMAT_CHANGED);

    // Segment pointing to private metadata IP is blocked by the same SSRF-guarded Fetcher.
    let evil = parse_media_playlist(
        &manifest_url,
        "#EXTM3U\n#EXTINF:5.0,\nhttp://169.254.169.254/seg0.mp3\n#EXT-X-ENDLIST\n",
    )
    .expect("parse evil playlist");
    let evil_stream = stream_hls_segments(
        ctx,
        fetcher,
        HlsStreamRequest {
            playlist: evil,
            declared_container: None,
            offset: Duration::ZERO,
            headers: Secret::new(Vec::new()),
            refresher: HlsRefresher::None,
        },
    )
    .expect("open evil stream");
    let ssrf_err = collect_chunks(evil_stream.body)
        .await
        .expect_err("SSRF segment URI must be blocked");
    assert_eq!(ssrf_err.code(), ADDRESS_FORBIDDEN);
}
