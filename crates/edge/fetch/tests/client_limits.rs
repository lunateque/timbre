//! Integration tests for plugin header filtering, body byte limits, request
//! timeouts, `Debug` redaction and query-free `fetch.completed` logging.

mod common;

use std::time::Duration;
use timbre_edge_fetch::failures::{INVALID_HEADER, RESPONSE_TOO_LARGE, TIMEOUT};
use timbre_edge_fetch::{FetchRequest, Fetcher, MAX_PLUGIN_HEADER_BYTES, collect_chunks};
use timbre_kernel::Secret;
use timbre_kernel::testing::{json_field, json_string_field};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

#[tokio::test]
async fn forbidden_crlf_and_oversized_plugin_headers_are_rejected() {
    let (ctx, _logs) = common::test_ctx();
    let fetcher = Fetcher::new(common::loopback_policy(&[80])).expect("fetcher");

    let forbidden_names = [
        "Host",
        "connection",
        "Transfer-Encoding",
        "Content-Length",
        "TE",
        "Trailer",
        "Upgrade",
        "Proxy-Authorization",
        "proxy-connection",
        "Proxy-Custom",
    ];
    for name in forbidden_names {
        let req = FetchRequest::get("http://127.0.0.1/test").with_header(name, "val");
        let err = fetcher
            .fetch(&ctx, req)
            .await
            .err()
            .unwrap_or_else(|| panic!("expected forbidden header `{name}` to be rejected"));
        assert_eq!(err.code(), INVALID_HEADER, "header `{name}`");
    }

    let crlf_req =
        FetchRequest::get("http://127.0.0.1/test").with_header("X-Test", "ok\r\nEvil: injected");
    let crlf_err = fetcher
        .fetch(&ctx, crlf_req)
        .await
        .err()
        .expect("CRLF rejected");
    assert_eq!(crlf_err.code(), INVALID_HEADER);

    let big_value = "a".repeat(MAX_PLUGIN_HEADER_BYTES + 1);
    let oversized_req = FetchRequest::get("http://127.0.0.1/test")
        .with_headers(Secret::new(vec![("X-Big".to_owned(), big_value)]));
    let big_err = fetcher
        .fetch(&ctx, oversized_req)
        .await
        .err()
        .expect("> 8 KiB headers rejected");
    assert_eq!(big_err.code(), INVALID_HEADER);
}

#[tokio::test]
async fn response_max_bytes_and_timeout_are_enforced() {
    let declared_addr =
        common::spawn_http_server(
            |_req| async move { common::bytes_response(200, "x".repeat(256)) },
        )
        .await;

    // Raw chunked server with no Content-Length to exercise streaming byte cap.
    let chunked_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let chunked_addr = chunked_listener.local_addr().expect("addr");
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = chunked_listener.accept().await {
            let mut req_buf = [0_u8; 1024];
            let _ = sock.read(&mut req_buf).await;
            let chunk = "y".repeat(64);
            let raw = format!(
                "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n\
                 40\r\n{chunk}\r\n40\r\n{chunk}\r\n0\r\n\r\n"
            );
            let _ = sock.write_all(raw.as_bytes()).await;
            let _ = sock.flush().await;
            let _ = sock.shutdown().await;
        }
    });

    // Stalled server to test end-to-end request timeout.
    let slow_addr = common::spawn_http_server(|_req| async move {
        tokio::time::sleep(Duration::from_secs(2)).await;
        common::bytes_response(200, "too-late")
    })
    .await;

    let (ctx, _logs) = common::test_ctx();
    let mut policy =
        common::loopback_policy(&[declared_addr.port(), chunked_addr.port(), slow_addr.port()]);
    policy.max_bytes = 100;
    policy.timeout = Duration::from_millis(150);
    let fetcher = Fetcher::new(policy).expect("fetcher");

    let err_declared = fetcher
        .fetch_bytes(
            &ctx,
            FetchRequest::get(format!("http://{declared_addr}/big")),
        )
        .await
        .err()
        .expect("declared oversized body rejected");
    assert_eq!(err_declared.code(), RESPONSE_TOO_LARGE);

    let err_chunked = fetcher
        .fetch_bytes(
            &ctx,
            FetchRequest::get(format!("http://{chunked_addr}/stream")),
        )
        .await
        .err()
        .expect("chunked oversized body rejected");
    assert_eq!(err_chunked.code(), RESPONSE_TOO_LARGE);

    let err_timeout = fetcher
        .fetch_bytes(&ctx, FetchRequest::get(format!("http://{slow_addr}/slow")))
        .await
        .err()
        .expect("slow upstream timed out");
    assert_eq!(err_timeout.code(), TIMEOUT);
}

#[tokio::test]
async fn fetch_completed_log_and_debug_never_expose_query_or_headers() {
    let addr =
        common::spawn_http_server(|_req| async move { common::bytes_response(200, "audio-bytes") })
            .await;

    let (ctx, logs) = common::test_ctx();
    let fetcher = Fetcher::new(common::loopback_policy(&[addr.port()])).expect("fetcher");

    let req = FetchRequest::get(format!(
        "http://{addr}/tracks/42/stream?token=SECRET_QUERY_TOKEN_999&sig=PRIVATE_SIG"
    ))
    .with_header("Authorization", "Bearer SECRET_AUTH_HEADER_888");

    let debug_dump = format!("{req:?}");
    assert!(debug_dump.contains("/tracks/42/stream"));
    assert!(!debug_dump.contains("SECRET_QUERY_TOKEN_999"));
    assert!(!debug_dump.contains("PRIVATE_SIG"));
    assert!(!debug_dump.contains("SECRET_AUTH_HEADER_888"));

    let resp = fetcher
        .fetch_bytes(&ctx, req)
        .await
        .expect("fetch succeeds");
    assert_eq!(resp.bytes, b"audio-bytes");

    assert!(ctx.kernel().flush_log());
    let full_log = logs.text();
    assert!(!full_log.contains("SECRET_QUERY_TOKEN_999"));
    assert!(!full_log.contains("PRIVATE_SIG"));
    assert!(!full_log.contains("SECRET_AUTH_HEADER_888"));

    let completed = logs.lines_for("fetch.completed");
    assert_eq!(completed.len(), 1, "logs: {full_log}");
    let line = &completed[0];
    assert_eq!(
        json_string_field(line, "host").as_deref(),
        Some("127.0.0.1")
    );
    assert_eq!(
        json_string_field(line, "path").as_deref(),
        Some("/tracks/42/stream")
    );
    assert_eq!(json_field(line, "status").as_deref(), Some("200"));
    assert_eq!(json_field(line, "bytes").as_deref(), Some("11"));
    assert!(json_field(line, "elapsed_ms").is_some());
}

#[tokio::test]
async fn streaming_fetch_allows_large_active_streams_and_enforces_idle_timeout() {
    // Active slow-drip chunked server: 4 x 40 B = 160 B (> max_bytes 64) over ~165 ms (> timeout 140 ms).
    let active_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind active");
    let active_addr = active_listener.local_addr().expect("active addr");
    tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((mut sock, _)) = active_listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let mut req_buf = [0_u8; 1024];
                let _ = sock.read(&mut req_buf).await;
                let _ = sock
                    .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
                    .await;
                let chunk = "a".repeat(40);
                for idx in 0..4 {
                    if idx > 0 {
                        tokio::time::sleep(Duration::from_millis(55)).await;
                    }
                    let frame = format!("{:x}\r\n{chunk}\r\n", chunk.len());
                    if sock.write_all(frame.as_bytes()).await.is_err() {
                        return;
                    }
                    let _ = sock.flush().await;
                }
                let _ = sock.write_all(b"0\r\n\r\n").await;
                let _ = sock.flush().await;
            });
        }
    });

    // Mid-stream stalling server: sends 1 chunk then stalls beyond idle_timeout.
    let stall_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind stall");
    let stall_addr = stall_listener.local_addr().expect("stall addr");
    tokio::spawn(async move {
        if let Ok((mut sock, _)) = stall_listener.accept().await {
            let mut req_buf = [0_u8; 1024];
            let _ = sock.read(&mut req_buf).await;
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n")
                .await;
            let _ = sock.flush().await;
            tokio::time::sleep(Duration::from_millis(400)).await;
        }
    });

    let (ctx, _logs) = common::test_ctx();
    let mut policy = common::loopback_policy(&[active_addr.port(), stall_addr.port()]);
    policy.max_bytes = 64;
    policy.max_stream_bytes = None;
    policy.timeout = Duration::from_millis(140);
    policy.idle_timeout = Duration::from_millis(120);
    let fetcher = Fetcher::new(policy).expect("fetcher");

    // Streaming `fetch()` exceeds buffered max_bytes and outlives total timeout while chunks flow.
    let stream_resp = fetcher
        .fetch(
            &ctx,
            FetchRequest::get(format!("http://{active_addr}/radio")),
        )
        .await
        .expect("stream headers ok");
    let streamed = collect_chunks(stream_resp.body)
        .await
        .expect("active stream completes");
    assert_eq!(streamed.len(), 160);

    // Buffered `fetch_bytes()` still enforces policy.max_bytes.
    let buffered_err = fetcher
        .fetch_bytes(
            &ctx,
            FetchRequest::get(format!("http://{active_addr}/radio")),
        )
        .await
        .err()
        .expect("buffered fetch enforces max_bytes");
    assert_eq!(buffered_err.code(), RESPONSE_TOO_LARGE);

    // Stalled stream fails with TIMEOUT after idle_timeout even after delivering first chunk.
    let stall_resp = fetcher
        .fetch(
            &ctx,
            FetchRequest::get(format!("http://{stall_addr}/stall")),
        )
        .await
        .expect("stall headers ok");
    let stall_err = collect_chunks(stall_resp.body)
        .await
        .expect_err("stalled stream must time out");
    assert_eq!(stall_err.code(), TIMEOUT);
}
