//! Connection reuse: requests to one host share a warm connection, and a
//! connection the server dropped while idle is replaced without the caller
//! seeing it.

mod common;

use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use timbre_edge_fetch::failures::ADDRESS_FORBIDDEN;
use timbre_edge_fetch::{FetchRequest, Fetcher};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

async fn keep_alive_server() -> (SocketAddr, Arc<AtomicUsize>) {
    common::spawn_counted_http_server(|_req| async { common::bytes_response(200, "ok") }).await
}

/// Read one request head from `stream`; `false` at end of stream.
async fn read_head(stream: &mut TcpStream) -> bool {
    let mut seen = Vec::new();
    let mut byte = [0_u8; 1];
    while !seen.ends_with(b"\r\n\r\n") {
        match stream.read(&mut byte).await {
            Ok(1) => seen.extend_from_slice(&byte),
            _ => return false,
        }
    }
    true
}

/// A server that answers the first request of every connection with a
/// keep-alive response and drops the connection on the second request
/// without answering it.
#[expect(clippy::expect_used, reason = "test server setup")]
async fn dropping_server() -> (SocketAddr, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&accepted);
    tokio::spawn(async move {
        while let Ok((mut stream, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                if !read_head(&mut stream).await {
                    return;
                }
                let _ = stream
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok")
                    .await;
                let _ = read_head(&mut stream).await;
            });
        }
    });
    (addr, accepted)
}

#[tokio::test]
async fn sequential_requests_to_one_host_reuse_one_connection() {
    let (addr, accepted) = keep_alive_server().await;
    let (ctx, _logs) = common::test_ctx();
    let fetcher = Fetcher::new(common::loopback_policy(&[addr.port()])).expect("fetcher");
    for n in 0..5 {
        let got = fetcher
            .fetch_bytes(&ctx, FetchRequest::get(format!("http://{addr}/cover/{n}")))
            .await
            .expect("GET succeeds");
        assert_eq!(got.status, 200);
        assert_eq!(got.bytes, b"ok");
    }
    let other = Fetcher::new(common::loopback_policy(&[addr.port()])).expect("fetcher");
    let got = other
        .fetch_bytes(
            &ctx,
            FetchRequest::get(format!("http://{addr}/cover/again")),
        )
        .await
        .expect("GET from a second fetcher succeeds");
    assert_eq!(got.bytes, b"ok");

    let elsewhere =
        common::spawn_http_server(|_req| async { common::bytes_response(200, "far") }).await;
    let far = Fetcher::new(common::loopback_policy(&[elsewhere.port()])).expect("fetcher");
    let got = far
        .fetch_bytes(&ctx, FetchRequest::get(format!("http://{elsewhere}/cover")))
        .await
        .expect("GET to another host succeeds");
    assert_eq!(got.bytes, b"far");
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_connection_dropped_before_the_answer_is_replaced_transparently() {
    let (addr, accepted) = dropping_server().await;
    let (ctx, _logs) = common::test_ctx();
    let fetcher = Fetcher::new(common::loopback_policy(&[addr.port()])).expect("fetcher");
    let url = format!("http://{addr}/cover");

    let first = fetcher
        .fetch_bytes(&ctx, FetchRequest::get(url.clone()))
        .await
        .expect("first GET");
    assert_eq!(first.bytes, b"ok");

    let second = fetcher
        .fetch_bytes(&ctx, FetchRequest::get(url.clone()))
        .await
        .expect("GET on a dropped connection is retried");
    assert_eq!(second.bytes, b"ok");

    let probed = fetcher
        .fetch(&ctx, FetchRequest::head(url))
        .await
        .expect("HEAD on a dropped connection is retried");
    assert_eq!(probed.status, 200);

    assert_eq!(accepted.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn a_warm_connection_does_not_bypass_the_destination_guard() {
    let (addr, accepted) = keep_alive_server().await;
    let (ctx, _logs) = common::test_ctx();
    let url = format!("http://{addr}/cover");
    let open = Fetcher::new(common::loopback_policy(&[addr.port()])).expect("fetcher");
    open.fetch_bytes(&ctx, FetchRequest::get(url.clone()))
        .await
        .expect("warming GET");

    let mut public_only = common::loopback_policy(&[addr.port()]);
    public_only.allow_loopback_for_tests = false;
    let guarded = Fetcher::new(public_only).expect("fetcher");
    let refused = guarded
        .fetch_bytes(&ctx, FetchRequest::get(url))
        .await
        .err()
        .map(|failure| failure.code());
    assert_eq!(refused, Some(ADDRESS_FORBIDDEN));
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
}
