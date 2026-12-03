//! `HEAD` with `Body::Empty` and a validated `content-length`: allowed only on
//! 200 and 206, never on 204 or 304, keeping the body empty so keep-alive
//! connections stay framed on both HTTP/1.1 and HTTP/2.

#![expect(
    clippy::expect_used,
    reason = "integration test server and wire helpers fail the test on setup error"
)]

use http_body_util::BodyExt as _;
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};
use timbre_edge_http::{HttpConfig, serve};
use timbre_kernel::http::{Body, Method, Request, Response};
use timbre_kernel::{
    BoxFuture, Ctx, Fallible, Format, Guard, LogFilter, Logger, Registry, Runtime, ThreadRuntime,
};

#[derive(Default)]
struct LogSink(Mutex<Vec<u8>>);

struct LogWriter(Arc<LogSink>);

impl std::io::Write for LogWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn head_ok(_: Ctx, _: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async {
        Ok(Response::new(200)
            .with_header("content-length", b"4096")
            .with_body(Body::Empty))
    })
}

fn head_partial(_: Ctx, _: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async {
        Ok(Response::new(206)
            .with_header("content-length", b"100")
            .with_header("content-range", b"bytes 0-99/4096")
            .with_body(Body::Empty))
    })
}

fn head_no_content(_: Ctx, _: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async {
        Ok(Response::new(204)
            .with_header("content-length", b"4096")
            .with_body(Body::Empty))
    })
}

fn head_not_modified(_: Ctx, _: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async {
        Ok(Response::new(304)
            .with_header("content-length", b"4096")
            .with_body(Body::Empty))
    })
}

fn head_bytes(_: Ctx, _: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async { Ok(Response::new(200).with_body(Body::text("head-bytes"))) })
}

fn head_bad_length(_: Ctx, _: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async {
        Ok(Response::new(200)
            .with_header("content-length", b"12")
            .with_header("content-length", b"12")
            .with_body(Body::Empty))
    })
}

fn echo(_: Ctx, _: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async { Ok(Response::new(200).with_body(Body::text("pong"))) })
}

struct HeadServer {
    address: SocketAddr,
    runtime: Arc<ThreadRuntime>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl HeadServer {
    fn start() -> Self {
        let mut registry = Registry::new();
        for (method, path, handler) in [
            (Method::Head, "/ok", head_ok as fn(_, _) -> _),
            (Method::Head, "/partial", head_partial),
            (Method::Head, "/no-content", head_no_content),
            (Method::Head, "/not-modified", head_not_modified),
            (Method::Head, "/bytes", head_bytes),
            (Method::Head, "/bad-length", head_bad_length),
            (Method::Get, "/echo", echo),
        ] {
            registry
                .route(method, path, Guard::Public, handler)
                .expect("route");
        }
        let log = Arc::new(LogSink::default());
        let runtime = Arc::new(ThreadRuntime::new());
        let logger = Logger::new(
            LogFilter::default(),
            Format::Json,
            Box::new(LogWriter(Arc::clone(&log))),
            SystemTime::now,
        );
        let kernel = registry.finish(logger, Arc::clone(&runtime) as Arc<dyn Runtime>);
        let ctx = Ctx::root(&kernel);
        let config = HttpConfig {
            listen: vec!["127.0.0.1:0".to_owned()],
            ..HttpConfig::default()
        };
        let thread = std::thread::spawn(move || {
            let tokio = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("tokio");
            drop(tokio.block_on(serve(ctx, config)));
        });
        let mut address = None;
        for _ in 0..2000 {
            kernel.flush_log();
            let raw = log.0.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let text = String::from_utf8_lossy(&raw);
            address = text.lines().find_map(|line| {
                if !line.contains(r#""event":"http.listening""#) {
                    return None;
                }
                line.split(r#""addr":""#)
                    .nth(1)?
                    .split('"')
                    .next()?
                    .parse::<SocketAddr>()
                    .ok()
            });
            if address.is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Self {
            address: address.expect("bound address"),
            runtime,
            thread: Some(thread),
        }
    }
}

impl Drop for HeadServer {
    fn drop(&mut self) {
        self.runtime.trigger_shutdown();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

fn read_head(conn: &mut TcpStream) -> String {
    let mut buf = Vec::new();
    let mut byte = [0u8; 1];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = conn.read(&mut byte).expect("read head");
        assert_ne!(n, 0, "closed before head end");
        buf.push(byte[0]);
    }
    String::from_utf8_lossy(&buf).into_owned()
}

fn read_get_response(conn: &mut TcpStream) -> (String, String) {
    let head = read_head(conn);
    let len = head
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse::<usize>().ok())
                .flatten()
        })
        .expect("content-length on echo");
    let mut body = vec![0u8; len];
    conn.read_exact(&mut body).expect("read body");
    (head, String::from_utf8_lossy(&body).into_owned())
}

fn keepalive(method: &str, path: &str) -> String {
    format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: keep-alive\r\n\r\n")
}

#[test]
fn head_empty_passes_length_on_200_and_206_and_keeps_http1_connection_alive() {
    let server = HeadServer::start();
    let mut conn = TcpStream::connect(server.address).expect("connect");
    conn.set_read_timeout(Some(Duration::from_secs(5)))
        .expect("timeout");

    conn.write_all(keepalive("HEAD", "/ok").as_bytes())
        .expect("write head 200");
    let head = read_head(&mut conn).to_ascii_lowercase();
    assert!(head.starts_with("http/1.1 200"), "{head}");
    assert!(head.contains("content-length: 4096"), "{head}");

    conn.write_all(keepalive("GET", "/echo").as_bytes())
        .expect("write get");
    let (h2, b2) = read_get_response(&mut conn);
    assert!(h2.starts_with("HTTP/1.1 200"), "{h2}");
    assert_eq!(b2, "pong");

    conn.write_all(keepalive("HEAD", "/partial").as_bytes())
        .expect("write head 206");
    let head = read_head(&mut conn).to_ascii_lowercase();
    assert!(head.starts_with("http/1.1 206"), "{head}");
    assert!(head.contains("content-length: 100"), "{head}");

    conn.write_all(keepalive("HEAD", "/no-content").as_bytes())
        .expect("write head 204");
    let head = read_head(&mut conn).to_ascii_lowercase();
    assert!(head.starts_with("http/1.1 204"), "{head}");
    assert!(!head.contains("content-length"), "{head}");

    conn.write_all(keepalive("HEAD", "/not-modified").as_bytes())
        .expect("write head 304");
    let head = read_head(&mut conn).to_ascii_lowercase();
    assert!(head.starts_with("http/1.1 304"), "{head}");
    assert!(!head.contains("content-length"), "{head}");

    conn.write_all(keepalive("GET", "/echo").as_bytes())
        .expect("write final get");
    let (_, b3) = read_get_response(&mut conn);
    assert_eq!(b3, "pong");
}

async fn h2_send(
    sender: &mut hyper::client::conn::http2::SendRequest<http_body_util::Empty<hyper::body::Bytes>>,
    method: http::Method,
    path: &str,
) -> (u16, Option<String>, Vec<u8>) {
    let resp = sender
        .send_request(
            hyper::Request::builder()
                .method(method)
                .uri(path)
                .body(http_body_util::Empty::<hyper::body::Bytes>::new())
                .expect("h2 request"),
        )
        .await
        .expect("h2 response");
    let status = resp.status().as_u16();
    let cl = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let body = resp
        .into_body()
        .collect()
        .await
        .expect("body")
        .to_bytes()
        .to_vec();
    (status, cl, body)
}

#[test]
fn head_empty_passes_length_and_keeps_http2_connection_alive() {
    let server = HeadServer::start();
    let address = server.address;
    let tokio = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("tokio");
    tokio.block_on(async move {
        let stream = tokio::net::TcpStream::connect(address)
            .await
            .expect("connect");
        let io = hyper_util::rt::TokioIo::new(stream);
        let (mut sender, connection) =
            hyper::client::conn::http2::handshake(hyper_util::rt::TokioExecutor::new(), io)
                .await
                .expect("h2 handshake");
        let driver = tokio::spawn(async move {
            let _ = connection.await;
        });

        assert_eq!(
            h2_send(&mut sender, http::Method::HEAD, "/ok").await,
            (200, Some("4096".to_owned()), Vec::new())
        );
        assert_eq!(
            h2_send(&mut sender, http::Method::HEAD, "/not-modified").await,
            (304, None, Vec::new())
        );
        assert_eq!(
            h2_send(&mut sender, http::Method::HEAD, "/no-content").await,
            (204, None, Vec::new())
        );
        assert_eq!(
            h2_send(&mut sender, http::Method::HEAD, "/bytes").await,
            (200, Some("10".to_owned()), Vec::new())
        );
        assert_eq!(
            h2_send(&mut sender, http::Method::HEAD, "/bad-length").await,
            (200, None, Vec::new())
        );
        let (s404, _, b404) = h2_send(&mut sender, http::Method::HEAD, "/missing").await;
        assert_eq!(s404, 404);
        assert_eq!(b404, b"");
        assert_eq!(
            h2_send(&mut sender, http::Method::HEAD, "/partial").await,
            (206, Some("100".to_owned()), Vec::new())
        );
        let (s_get, _, b_get) = h2_send(&mut sender, http::Method::GET, "/echo").await;
        assert_eq!(s_get, 200);
        assert_eq!(b_get, b"pong");
        drop(driver);
    });
}
