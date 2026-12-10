//! Integration tests for HLS `ID3v2` stripping, signed `#EXT-X-MAP`
//! deduplication, extensionless container sniffing, HE-AAC rejection, and
//! `HlsRefresher::Resolve`.

mod common;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use timbre_edge_fetch::failures::{
    FORMAT_CHANGED, PLAYLIST_INVALID, UNSUPPORTED_CODEC, UNSUPPORTED_CONTAINER,
};
use timbre_edge_fetch::{
    Fetcher, HlsContainer, HlsRefreshTarget, HlsRefresher, HlsStreamRequest, collect_chunks,
    host_allowed, is_valid_host_pattern, parse_media_playlist, stream_hls_segments,
};
use timbre_kernel::Secret;

fn make_id3v2_tag(payload: &[u8]) -> Vec<u8> {
    let len = payload.len();
    let mut tag = Vec::with_capacity(10 + len);
    tag.extend_from_slice(b"ID3");
    tag.extend_from_slice(&[4, 0, 0]);
    tag.push(u8::try_from((len >> 21) & 0x7F).unwrap_or(0));
    tag.push(u8::try_from((len >> 14) & 0x7F).unwrap_or(0));
    tag.push(u8::try_from((len >> 7) & 0x7F).unwrap_or(0));
    tag.push(u8::try_from(len & 0x7F).unwrap_or(0));
    tag.extend_from_slice(payload);
    tag
}

/// Minimal valid MPEG-1 Layer III frame header (44.1 kHz, 128 kbps stereo).
const MP3_SYNC: &[u8] = &[0xFF, 0xFB, 0x90, 0x64, 0x00, 0x00, 0xAA, 0xBB];
/// Minimal valid ADTS AAC-LC sync header (44.1 kHz stereo).
const ADTS_SYNC: &[u8] = &[0xFF, 0xF1, 0x50, 0x80, 0x01, 0x1F, 0xFC, 0x21];

fn build_mp4_box(kind: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let total = u32::try_from(8 + payload.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(8 + payload.len());
    out.extend_from_slice(&total.to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(payload);
    out
}

fn build_fmp4_init_with_asc(asc: &[u8]) -> Vec<u8> {
    let mut dsi = vec![0x05, u8::try_from(asc.len()).unwrap_or(0)];
    dsi.extend_from_slice(asc);
    let mut dec_cfg = vec![0x04, u8::try_from(13 + dsi.len()).unwrap_or(0)];
    dec_cfg.extend_from_slice(&[0x40, 0x15, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    dec_cfg.extend_from_slice(&dsi);
    let mut es_descr = vec![0x03, u8::try_from(3 + dec_cfg.len()).unwrap_or(0)];
    es_descr.extend_from_slice(&[0, 1, 0]);
    es_descr.extend_from_slice(&dec_cfg);
    let mut esds_body = vec![0, 0, 0, 0];
    esds_body.extend_from_slice(&es_descr);
    let esds = build_mp4_box(*b"esds", &esds_body);

    let mut mp4a_body = vec![0_u8; 28];
    mp4a_body.extend_from_slice(&esds);
    let mp4a = build_mp4_box(*b"mp4a", &mp4a_body);

    let mut stsd_body = vec![0, 0, 0, 0, 0, 0, 0, 1];
    stsd_body.extend_from_slice(&mp4a);
    let stsd = build_mp4_box(*b"stsd", &stsd_body);
    let stbl = build_mp4_box(*b"stbl", &stsd);
    let minf = build_mp4_box(*b"minf", &stbl);
    let mdia = build_mp4_box(*b"mdia", &minf);
    let trak = build_mp4_box(*b"trak", &mdia);
    let moov = build_mp4_box(*b"moov", &trak);
    let ftyp = build_mp4_box(*b"ftyp", b"isom\0\0\x02\0isomiso5");

    let mut init = ftyp;
    init.extend_from_slice(&moov);
    init
}

#[test]
fn host_pattern_and_playlist_discontinuity_guards() {
    assert!(is_valid_host_pattern("cdn.example.com"));
    assert!(is_valid_host_pattern("*.cdn.example.com"));
    assert!(!is_valid_host_pattern("*"));
    assert!(!is_valid_host_pattern("*.com"));
    assert!(!host_allowed("evil.com", &["*.com".to_owned()]));

    let disc =
        "#EXTM3U\n#EXTINF:4.0,\na.mp3\n#EXT-X-DISCONTINUITY\n#EXTINF:4.0,\nb.mp3\n#EXT-X-ENDLIST\n";
    let err = parse_media_playlist("https://cdn.example.com/i.m3u8", disc)
        .expect_err("discontinuity must fail");
    assert_eq!(err.code(), PLAYLIST_INVALID);

    let two_maps = "#EXTM3U\n#EXT-X-MAP:URI=\"/init_a.mp4\"\n#EXTINF:4.0,\na.m4s\n#EXT-X-MAP:URI=\"/init_b.mp4\"\n#EXTINF:4.0,\nb.m4s\n#EXT-X-ENDLIST\n";
    let err2 = parse_media_playlist("https://cdn.example.com/i.m3u8", two_maps)
        .expect_err("second distinct init map must fail");
    assert_eq!(err2.code(), PLAYLIST_INVALID);

    let rotating_map = "#EXTM3U\n#EXT-X-MAP:URI=\"/init.mp4?sig=1\"\n#EXTINF:4.0,\na.m4s\n#EXT-X-MAP:URI=\"/init.mp4?sig=2\"\n#EXTINF:4.0,\nb.m4s\n#EXT-X-ENDLIST\n";
    let parsed = parse_media_playlist("https://cdn.example.com/i.m3u8", rotating_map)
        .expect("query-only map signature change is allowed");
    assert_eq!(parsed.segments.len(), 2);
}

#[tokio::test]
async fn hls_strips_id3_handles_extensionless_mp3_and_blocks_mismatches() {
    let seg0_bytes = [make_id3v2_tag(b"PRIV\0ts0"), MP3_SYNC.to_vec()].concat();
    let seg1_bytes = [make_id3v2_tag(b"PRIV\0ts1"), MP3_SYNC.to_vec()].concat();
    let mut ts_bytes = vec![0_u8; 376];
    ts_bytes[0] = 0x47;
    ts_bytes[188] = 0x47;

    let addr = common::spawn_http_server(move |req| {
        let s0 = seg0_bytes.clone();
        let s1 = seg1_bytes.clone();
        let ts = ts_bytes.clone();
        async move {
            match req.uri().path() {
                "/media/0" => common::bytes_response(200, s0),
                "/media/1" => common::bytes_response(200, s1),
                "/media/ts" => common::bytes_response(200, ts),
                "/media/adts" => common::bytes_response(200, ADTS_SYNC.to_vec()),
                _ => common::bytes_response(404, "missing"),
            }
        }
    })
    .await;

    let (ctx, _logs) = common::test_ctx();
    let fetcher = Arc::new(Fetcher::new(common::loopback_policy(&[addr.port()])).expect("fetcher"));

    let pl_mp3 = parse_media_playlist(
        &format!("http://{addr}/index.m3u8"),
        "#EXTM3U\n#EXTINF:5.0,\n/media/0?sig=a\n#EXTINF:5.0,\n/media/1?sig=b\n#EXT-X-ENDLIST\n",
    )
    .expect("parse extensionless");
    assert_eq!(pl_mp3.container, HlsContainer::Unknown);
    let stream = stream_hls_segments(
        ctx.clone(),
        Arc::clone(&fetcher),
        HlsStreamRequest {
            playlist: pl_mp3,
            declared_container: Some(HlsContainer::Mp3),
            offset: Duration::ZERO,
            headers: Secret::new(Vec::new()),
            refresher: HlsRefresher::None,
        },
    )
    .expect("open declared mp3");
    assert_eq!(
        collect_chunks(stream.body).await.expect("collect mp3"),
        [MP3_SYNC, MP3_SYNC].concat()
    );

    let pl_ts = parse_media_playlist(
        &format!("http://{addr}/ts.m3u8"),
        "#EXTM3U\n#EXTINF:5.0,\n/media/ts\n#EXT-X-ENDLIST\n",
    )
    .expect("parse");
    let ts_stream = stream_hls_segments(
        ctx.clone(),
        Arc::clone(&fetcher),
        HlsStreamRequest {
            playlist: pl_ts,
            declared_container: Some(HlsContainer::Mp3),
            offset: Duration::ZERO,
            headers: Secret::new(Vec::new()),
            refresher: HlsRefresher::None,
        },
    )
    .expect("open");
    assert_eq!(
        collect_chunks(ts_stream.body)
            .await
            .expect_err("mpegts rejected")
            .code(),
        UNSUPPORTED_CONTAINER
    );

    let pl_wrong = parse_media_playlist(
        &format!("http://{addr}/wrong.m3u8"),
        "#EXTM3U\n#EXTINF:5.0,\n/media/adts\n#EXT-X-ENDLIST\n",
    )
    .expect("parse");
    let wrong_stream = stream_hls_segments(
        ctx,
        fetcher,
        HlsStreamRequest {
            playlist: pl_wrong,
            declared_container: Some(HlsContainer::Mp3),
            offset: Duration::ZERO,
            headers: Secret::new(Vec::new()),
            refresher: HlsRefresher::None,
        },
    )
    .expect("open");
    assert_eq!(
        collect_chunks(wrong_stream.body)
            .await
            .expect_err("adts mismatch rejected")
            .code(),
        FORMAT_CHANGED
    );
}

#[tokio::test]
async fn hls_fmp4_blocks_he_aac_and_deduplicates_signed_init_map() {
    let he_aac_init = build_fmp4_init_with_asc(&[0x29, 0x08]);
    let init_fetches = Arc::new(AtomicUsize::new(0));
    let init_counter = Arc::clone(&init_fetches);
    let addr = common::spawn_http_server(move |req| {
        let he = he_aac_init.clone();
        let init_counter = Arc::clone(&init_counter);
        async move {
            match req.uri().path() {
                "/init_he.mp4" => common::bytes_response(200, he),
                "/init_lc.mp4" => {
                    init_counter.fetch_add(1, Ordering::SeqCst);
                    common::bytes_response(200, build_fmp4_init_with_asc(&[0x12, 0x10]))
                }
                "/frag0.m4s" => common::bytes_response(200, build_mp4_box(*b"moof", b"frag0")),
                "/frag1.m4s" => common::bytes_response(200, build_mp4_box(*b"moof", b"frag1")),
                _ => common::bytes_response(404, "missing"),
            }
        }
    })
    .await;

    let (ctx, _logs) = common::test_ctx();
    let fetcher = Arc::new(Fetcher::new(common::loopback_policy(&[addr.port()])).expect("fetcher"));

    let pl_he = parse_media_playlist(
        &format!("http://{addr}/he.m3u8"),
        "#EXTM3U\n#EXT-X-MAP:URI=\"/init_he.mp4\"\n#EXTINF:4.0,\n/frag0.m4s\n#EXT-X-ENDLIST\n",
    )
    .expect("parse he");
    let he_stream = stream_hls_segments(
        ctx.clone(),
        Arc::clone(&fetcher),
        HlsStreamRequest {
            playlist: pl_he,
            declared_container: None,
            offset: Duration::ZERO,
            headers: Secret::new(Vec::new()),
            refresher: HlsRefresher::None,
        },
    )
    .expect("open he");
    assert_eq!(
        collect_chunks(he_stream.body)
            .await
            .expect_err("HE-AAC rejected")
            .code(),
        UNSUPPORTED_CODEC
    );

    let pl_rot = parse_media_playlist(
        &format!("http://{addr}/rot.m3u8"),
        "#EXTM3U\n#EXT-X-MAP:URI=\"/init_lc.mp4?sig=1\"\n#EXTINF:4.0,\n/frag0.m4s\n#EXT-X-MAP:URI=\"/init_lc.mp4?sig=2\"\n#EXTINF:4.0,\n/frag1.m4s\n#EXT-X-ENDLIST\n",
    )
    .expect("parse rotating");
    let rot_stream = stream_hls_segments(
        ctx,
        fetcher,
        HlsStreamRequest {
            playlist: pl_rot,
            declared_container: None,
            offset: Duration::ZERO,
            headers: Secret::new(Vec::new()),
            refresher: HlsRefresher::None,
        },
    )
    .expect("open rot");
    let _ = collect_chunks(rot_stream.body).await.expect("collect lc");
    assert_eq!(init_fetches.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn hls_resolver_callback_refreshes_expired_signed_manifest() {
    let addr = common::spawn_http_server(move |req| async move {
        let q = req.uri().query().unwrap_or("");
        match req.uri().path() {
            "/seg0.mp3" if q == "exp=1" => common::bytes_response(410, "gone"),
            "/seg0.mp3" | "/seg1.mp3" => common::bytes_response(200, MP3_SYNC.to_vec()),
            "/fresh.m3u8" => common::bytes_response(
                200,
                "#EXTM3U\n#EXTINF:5.001,\n/seg0.mp3?exp=2\n#EXTINF:4.999,\n/seg1.mp3?exp=2\n#EXT-X-ENDLIST\n",
            ),
            _ => common::bytes_response(404, "missing"),
        }
    })
    .await;

    let (ctx, _logs) = common::test_ctx();
    let fetcher = Arc::new(Fetcher::new(common::loopback_policy(&[addr.port()])).expect("fetcher"));
    let pl = parse_media_playlist(
        &format!("http://{addr}/old.m3u8"),
        "#EXTM3U\n#EXTINF:5.000,\n/seg0.mp3?exp=1\n#EXTINF:5.000,\n/seg1.mp3?exp=1\n#EXT-X-ENDLIST\n",
    )
    .expect("parse");

    let refresh_calls = Arc::new(AtomicUsize::new(0));
    let calls_ref = Arc::clone(&refresh_calls);
    let fresh_url = format!("http://{addr}/fresh.m3u8");
    let refresher = HlsRefresher::Resolve(Arc::new(move || {
        calls_ref.fetch_add(1, Ordering::SeqCst);
        let url = fresh_url.clone();
        Box::pin(async move {
            Ok(HlsRefreshTarget {
                manifest_url: Secret::new(url),
                headers: Secret::new(Vec::new()),
            })
        })
    }));

    let stream = stream_hls_segments(
        ctx,
        fetcher,
        HlsStreamRequest {
            playlist: pl,
            declared_container: None,
            offset: Duration::ZERO,
            headers: Secret::new(Vec::new()),
            refresher,
        },
    )
    .expect("open");
    let bytes = collect_chunks(stream.body)
        .await
        .expect("resolved refresh succeeds");
    assert_eq!(bytes, [MP3_SYNC, MP3_SYNC].concat());
    assert_eq!(refresh_calls.load(Ordering::SeqCst), 1);
}
