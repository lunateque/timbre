//! Live HTTP/1.1 wire regression tests combining `timbre-edge-http` with
//! `timbre-api` routes.

#![expect(
    clippy::expect_used,
    reason = "wire test helper failures must abort loudly"
)]

mod support;

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;
use support::{Features, Harness};
use timbre_edge_http::{HttpConfig, serve};
use timbre_edge_runtime::TokioRuntime;
use timbre_kernel::Ctx;

#[expect(
    clippy::panic,
    reason = "wire test helper: a server that never binds must abort loudly"
)]
fn wait_for_addr(h: &Harness) -> SocketAddr {
    for _ in 0..2000 {
        h.kernel.flush_log();
        let text = h.logs.text();
        let found = text
            .lines()
            .filter(|line| line.contains(r#""event":"http.listening""#))
            .find_map(|line| {
                line.split(r#""addr":""#)
                    .nth(1)?
                    .split('"')
                    .next()?
                    .parse::<SocketAddr>()
                    .ok()
            });
        if let Some(addr) = found {
            return addr;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!(
        "HTTP test server never logged http.listening: {}",
        h.logs.text()
    )
}

fn roundtrip(addr: SocketAddr, raw: &str) -> String {
    let mut stream = TcpStream::connect(addr).expect("connect to test server");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    stream.write_all(raw.as_bytes()).expect("write request");
    let mut buf = Vec::new();
    let _ = stream.read_to_end(&mut buf);
    String::from_utf8_lossy(&buf).into_owned()
}

#[test]
fn encoded_slash_traversal_and_unauthenticated_form_post_are_blocked_on_the_wire() {
    let h = Harness::new(Features::default(), "");
    let ctx = Ctx::root(&h.kernel);
    let config = HttpConfig {
        listen: vec!["127.0.0.1:0".to_owned()],
        max_body_bytes: 64,
        ..HttpConfig::default()
    };
    let thread = std::thread::spawn(move || {
        let _ = TokioRuntime::block_on(serve(ctx, config));
    });
    let addr = wait_for_addr(&h);

    // Encoded slash traversal must answer 400 and never delete playlist `pl1`.
    let traverse = roundtrip(
        addr,
        "DELETE /api/v1/bookmarks/x%2F..%2F..%2Fplaylists%2Fpl1 HTTP/1.1\r\n\
         host: timbre.test\r\n\
         x-timbre-key: alice_key\r\n\
         connection: close\r\n\r\n",
    );
    assert!(
        traverse.starts_with("HTTP/1.1 400"),
        "expected 400 on encoded slash traversal: {traverse}"
    );
    assert!(
        h.playlists.items.lock().unwrap().contains_key("pl1"),
        "playlist pl1 must remain untouched"
    );

    // Encoded slash in route name must answer 400 and never start a scan.
    let scan_bypass = roundtrip(
        addr,
        "POST /api/v1/library%2Fscan HTTP/1.1\r\n\
         host: timbre.test\r\n\
         x-timbre-key: alice_key\r\n\
         content-length: 0\r\n\
         connection: close\r\n\r\n",
    );
    assert!(
        scan_bypass.starts_with("HTTP/1.1 400"),
        "expected 400 on encoded slash path: {scan_bypass}"
    );
    assert_eq!(*h.catalog.last_scan_full.lock().unwrap(), None);

    // Unauthenticated form POST with oversized body (> 64 B) must fail with
    // 401 api.unauthorized before body buffering (not 413).
    let big_form = format!("name=evil&pad={}", "a".repeat(200));
    let form_post = roundtrip(
        addr,
        &format!(
            "POST /api/v1/playlists HTTP/1.1\r\n\
             host: timbre.test\r\n\
             content-type: application/x-www-form-urlencoded\r\n\
             content-length: {}\r\n\
             connection: close\r\n\r\n\
             {big_form}",
            big_form.len()
        ),
    );
    assert!(
        form_post.starts_with("HTTP/1.1 401"),
        "guard must preempt form body buffering on /api/v1: {form_post}"
    );
    assert!(
        form_post.contains(r#""code":"api.unauthorized""#),
        "expected api.unauthorized JSON envelope: {form_post}"
    );
    assert_eq!(h.playlists.items.lock().unwrap().len(), 1);

    h.runtime.trigger_shutdown();
    thread.join().expect("server thread exited cleanly");
}
