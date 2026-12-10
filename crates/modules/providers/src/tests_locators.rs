//! Integration tests for direct `Locator::Http` and `Locator::Hls` streaming,
//! `Range: bytes=0-0` probing, `If-Range` format-change detection, mid-stream
//! re-locate, closed `TrackUnavailable` mapping, and `allowed_hosts`/`proxy_url`
//! security boundaries.

use crate::StreamFetchPolicyOverride;
use crate::failures::{FORMAT_CHANGED, INVALID_CONFIG, TRACK_UNAVAILABLE};
use crate::tests::{TempDir, build_fixture};
use std::io::{BufRead, BufReader, Write};
use std::net::{SocketAddr, TcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use timbre_edge_config::Config;
use timbre_edge_fetch::FetchPolicy;
use timbre_edge_runtime::TokioRuntime;
use timbre_edge_sqlite::SharedDatabase;
use timbre_kernel::entity::{EntityKind, EntityRef, ProviderId};
use timbre_kernel::http::Chunks;
use timbre_kernel::identity::UserName;
use timbre_kernel::media::ByteSpan;
use timbre_kernel::providers::{LinkCompletion, Opened, Providers, StreamHead};
use timbre_kernel::testing::Shared;
use timbre_kernel::{
    Ctx, Format, LogFilter, Logger, Registry, Resources, Runtime, Secret, ThreadRuntime,
};

/// Minimal valid MPEG-1 Layer III frame header (44.1 kHz, 128 kbps stereo).
const MP3_FRAME: &[u8] = &[0xFF, 0xFB, 0x90, 0x64, 0x11, 0x22, 0x33, 0x44];

#[derive(Default)]
struct ServerFlags {
    expire_first_read: AtomicBool,
    flip_etag: AtomicBool,
    head_hits: AtomicUsize,
    pin_seen: AtomicBool,
}

fn spawn_media_server(http_payload: Vec<u8>, flags: Arc<ServerFlags>) -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind media server");
    let addr = listener.local_addr().expect("local addr");
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            handle_media_conn(stream, &http_payload, &flags);
        }
    });
    addr
}

fn handle_media_conn(mut stream: std::net::TcpStream, http_payload: &[u8], flags: &ServerFlags) {
    let Ok(cloned) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(cloned);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = req_line.split_ascii_whitespace();
    let method = parts.next().unwrap_or("GET").to_owned();
    let target = parts.next().unwrap_or("/").to_owned();
    let mut range_hdr = String::new();
    let mut if_range_hdr = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("range") {
                range_hdr = v.trim().to_owned();
            } else if k.eq_ignore_ascii_case("if-range") {
                if_range_hdr = v.trim().to_owned();
            }
        }
    }
    if method == "HEAD" {
        flags.head_hits.fetch_add(1, Ordering::SeqCst);
        let _ = stream.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
        return;
    }
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    if query.contains("pin=v_http_1") || query.contains("pin=v_hls_1") {
        flags.pin_seen.store(true, Ordering::SeqCst);
    }
    write_media_response(
        &mut stream,
        path,
        query,
        &range_hdr,
        &if_range_hdr,
        http_payload,
        flags,
    );
}

fn write_media_response(
    out: &mut std::net::TcpStream,
    path: &str,
    query: &str,
    range_hdr: &str,
    if_range_hdr: &str,
    http_payload: &[u8],
    flags: &ServerFlags,
) {
    match path {
        "/http1.mp3" => {
            if query.contains("pin=none") && flags.expire_first_read.swap(false, Ordering::SeqCst) {
                let _ = out.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
                return;
            }
            let etag = if flags.flip_etag.load(Ordering::SeqCst) {
                "\"v2\""
            } else {
                "\"v1\""
            };
            if !if_range_hdr.is_empty() && if_range_hdr != etag {
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nETag: {etag}\r\nContent-Length: {}\r\n\r\n",
                    http_payload.len()
                );
                let _ = out.write_all(resp.as_bytes());
                let _ = out.write_all(http_payload);
                return;
            }
            let (start, end) = parse_req_range(range_hdr, http_payload.len());
            let slice = http_payload.get(start..=end).unwrap_or(&[]);
            let hdr = format!(
                "HTTP/1.1 206 Partial Content\r\nETag: {etag}\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\n\r\n",
                http_payload.len(),
                slice.len()
            );
            let _ = out.write_all(hdr.as_bytes());
            let _ = out.write_all(slice);
        }
        "/hls1.m3u8" => {
            let tok = if query.contains("pin=v_hls_1") {
                "fresh"
            } else {
                "stale"
            };
            let body = format!(
                "#EXTM3U\n#EXTINF:5.0,\n/hls_seg0?tok={tok}\n#EXTINF:5.0,\n/hls_seg1?tok={tok}\n#EXT-X-ENDLIST\n"
            );
            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            let _ = out.write_all(hdr.as_bytes());
            let _ = out.write_all(body.as_bytes());
        }
        "/hls_drm1.m3u8" => {
            let body = "#EXTM3U\n#EXT-X-KEY:METHOD=AES-128,URI=\"https://cdn.fixture.invalid/k\"\n#EXTINF:5.0,\n/hls_seg0\n#EXT-X-ENDLIST\n";
            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", body.len());
            let _ = out.write_all(hdr.as_bytes());
            let _ = out.write_all(body.as_bytes());
        }
        "/hls_seg0" | "/hls_seg1" => {
            if path == "/hls_seg1" && query == "tok=stale" {
                let _ = out.write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n");
                return;
            }
            let mut seg = b"ID3\x04\x00\x00\x00\x00\x00\x04PRIV".to_vec();
            seg.extend_from_slice(MP3_FRAME);
            let hdr = format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", seg.len());
            let _ = out.write_all(hdr.as_bytes());
            let _ = out.write_all(&seg);
        }
        _ => {
            let _ = out.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
        }
    }
}

fn parse_req_range(hdr: &str, total: usize) -> (usize, usize) {
    let Some(rest) = hdr.strip_prefix("bytes=") else {
        return (0, total.saturating_sub(1));
    };
    let Some((s, e)) = rest.split_once('-') else {
        return (0, total.saturating_sub(1));
    };
    let start = s.parse::<usize>().unwrap_or(0);
    let end = e
        .parse::<usize>()
        .unwrap_or_else(|_| total.saturating_sub(1))
        .min(total.saturating_sub(1));
    (start, end)
}

async fn drain_chunks(mut body: std::pin::Pin<Box<dyn Chunks + Send + Sync>>) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(chunk) = std::future::poll_fn(|cx| body.as_mut().poll_chunk(cx)).await {
        out.extend_from_slice(&chunk.expect("stream chunk"));
    }
    out
}

#[test]
fn proxy_config_requires_explicit_allowed_hosts() {
    let (bin, sha) = build_fixture();
    let dir = TempDir::new("proxy-cfg");
    let toml = format!(
        "[server]\ndata_dir = {:?}\n\n[providers.plugins.fixture]\nbinary = {:?}\nsha256 = {:?}\nproxy_url = \"socks5h://127.0.0.1:1080\"\n",
        dir.path().display().to_string(),
        bin.display().to_string(),
        sha,
    );
    let cfg = Config::parse_str_without_env("test.toml", &toml).expect("parse toml");
    let reg = Registry::new()
        .module("providers", crate::register)
        .expect("reg");
    let res = Resources::new().with(Arc::new(cfg)).expect("cfg");
    let logger = Logger::new(
        LogFilter::parse("warn").unwrap_or_default(),
        Format::Json,
        Box::new(Shared::default()),
        timbre_kernel::testing::fixed,
    );
    let kernel = reg.finish_with_resources(logger, Arc::new(ThreadRuntime::new()), res);
    let err = kernel
        .check_config()
        .expect_err("proxy without allowed_hosts must fail");
    assert_eq!(err.code(), INVALID_CONFIG);
}

async fn exercise_http_and_hls(
    ctx: &Ctx,
    providers: &dyn Providers,
    alice: &UserName,
    http_payload: &[u8],
    flags: &ServerFlags,
) {
    let http_ref = EntityRef::parse_wire(EntityKind::Track, "fixture~http1").expect("http1");
    let head = providers
        .probe_head(ctx, alice, http_ref.clone(), Vec::new())
        .await
        .expect("http probe");
    assert!(matches!(head, StreamHead::Bytes(m) if m.size == 2048));
    assert_eq!(flags.head_hits.load(Ordering::SeqCst), 0);

    flags.expire_first_read.store(true, Ordering::SeqCst);
    let Opened::Bytes(src) = providers
        .open(ctx, alice, http_ref, Vec::new(), Duration::ZERO)
        .await
        .expect("open http1")
    else {
        panic!("expected Opened::Bytes");
    };
    let chunk = drain_chunks(
        src.read(ctx, ByteSpan::new(100, 199).expect("span"))
            .await
            .expect("read range"),
    )
    .await;
    assert_eq!(chunk, &http_payload[100..=199]);
    assert!(flags.pin_seen.load(Ordering::SeqCst));

    flags.flip_etag.store(true, Ordering::SeqCst);
    let flip_err = src
        .read(ctx, ByteSpan::new(0, 15).expect("span"))
        .await
        .err()
        .expect("ETag change must fail");
    assert_eq!(flip_err.code(), FORMAT_CHANGED);
    assert_eq!(flip_err.status(), 409);

    flags.pin_seen.store(false, Ordering::SeqCst);
    let hls_ref = EntityRef::parse_wire(EntityKind::Track, "fixture~hls1").expect("hls1");
    let Opened::Timed(timed) = providers
        .open(ctx, alice, hls_ref, Vec::new(), Duration::ZERO)
        .await
        .expect("open hls1")
    else {
        panic!("expected Opened::Timed");
    };
    assert_eq!(timed.container, "mp3");
    assert_eq!(timed.actual_start, Duration::ZERO);
    assert_eq!(
        drain_chunks(timed.body).await,
        [MP3_FRAME, MP3_FRAME].concat()
    );
    assert!(flags.pin_seen.load(Ordering::SeqCst));
}

async fn exercise_unavailable_mapping(ctx: &Ctx, providers: &dyn Providers, alice: &UserName) {
    let drm_hls = EntityRef::parse_wire(EntityKind::Track, "fixture~hls_drm1").expect("drm");
    let drm_err = providers
        .open(ctx, alice, drm_hls, Vec::new(), Duration::ZERO)
        .await
        .err()
        .expect("encrypted HLS must fail");
    assert_eq!(drm_err.code(), TRACK_UNAVAILABLE);
    assert_eq!(drm_err.status(), 409);

    let prev_ref = EntityRef::parse_wire(EntityKind::Track, "fixture~preview1").expect("prev");
    let prev_err = providers
        .probe_head(ctx, alice, prev_ref, Vec::new())
        .await
        .expect_err("preview unavailable");
    assert_eq!(prev_err.code(), TRACK_UNAVAILABLE);
    assert_eq!(prev_err.status(), 409);

    let geo_ref = EntityRef::parse_wire(EntityKind::Track, "fixture~geo1").expect("geo");
    let geo_err = providers
        .probe_head(ctx, alice, geo_ref, Vec::new())
        .await
        .expect_err("geo unavailable");
    assert_eq!(geo_err.code(), TRACK_UNAVAILABLE);
    assert_eq!(geo_err.status(), 451);

    let spoof_ref = EntityRef::parse_wire(EntityKind::Track, "fixture~bogus_err").expect("err");
    let spoof_err = providers
        .probe_head(ctx, alice, spoof_ref, Vec::new())
        .await
        .expect_err("spoof clamped");
    assert_eq!(spoof_err.status(), 502);
}

#[test]
fn direct_http_and_hls_locators_relocate_and_unavailable_mapping() {
    let (bin, sha) = build_fixture();
    let dir = TempDir::new("locators");
    let db_path = dir.path().join("timbre.db");
    let http_payload: Vec<u8> = (0_u8..=255).cycle().take(2048).collect();
    let flags = Arc::new(ServerFlags::default());
    let media_addr = spawn_media_server(http_payload.clone(), Arc::clone(&flags));

    let toml = format!(
        "[server]\ndata_dir = {:?}\n\n[providers.plugins.fixture]\nbinary = {:?}\nsha256 = {:?}\nallowed_hosts = [\"admin-only.example\"]\n[providers.plugins.fixture.env]\nTIMBRE_FIXTURE_MEDIA_BASE = \"http://{media_addr}\"\n",
        dir.path().display().to_string(),
        bin.display().to_string(),
        sha,
    );
    let cfg = Config::parse_str_without_env("test.toml", &toml).expect("parse toml");
    let fetch_override = StreamFetchPolicyOverride(FetchPolicy {
        allow_http: true,
        fetch_hosts: vec!["127.0.0.1".to_owned()],
        allowed_ports: vec![media_addr.port()],
        allow_loopback_for_tests: true,
        ..FetchPolicy::default()
    });

    TokioRuntime::block_on(async move {
        let runtime = TokioRuntime::current();
        let reg = Registry::new()
            .module("providers", crate::register)
            .expect("register");
        let res = Resources::new()
            .with(Arc::new(cfg))
            .expect("cfg")
            .with(Arc::new(SharedDatabase::new(db_path, |_, _| Ok(()))))
            .expect("db")
            .with(Arc::new(fetch_override))
            .expect("override");
        let logger = Logger::new(
            LogFilter::parse("info").unwrap_or_default(),
            Format::Json,
            Box::new(Shared::default()),
            timbre_kernel::testing::fixed,
        );
        let kernel = reg.finish_with_resources(logger, runtime.clone() as Arc<dyn Runtime>, res);
        kernel.check_config().expect("check config");
        let ctx = Ctx::root(&kernel);

        let core = crate::state(&ctx).expect("state").core();
        core.supervisor.start_all(&core, &ctx).await;

        let providers = ctx.ports().get::<dyn Providers>().expect("providers port");
        let alice = UserName::parse_canonical("alice").expect("alice");
        let fixture_id = ProviderId::parse("fixture").expect("fixture");

        assert_eq!(
            core.supervisor.allowed_hosts(&fixture_id),
            vec!["admin-only.example".to_owned()]
        );

        providers
            .complete_link(
                &ctx,
                &alice,
                &fixture_id,
                LinkCompletion {
                    method: "token".to_owned(),
                    state: None,
                    secret: Secret::new("tok".to_owned()),
                },
            )
            .await
            .expect("link");

        exercise_http_and_hls(&ctx, providers.as_ref(), &alice, &http_payload, &flags).await;
        exercise_unavailable_mapping(&ctx, providers.as_ref(), &alice).await;
        core.supervisor.shutdown_all().await;
    })
    .expect("tokio runtime");
}
