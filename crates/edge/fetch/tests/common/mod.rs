//! Shared test harness for `timbre-edge-fetch` live-server integration tests.

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use std::future::Future;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use timbre_edge_fetch::FetchPolicy;
use timbre_kernel::testing::{Shared, fixed};
use timbre_kernel::{Ctx, Format, LogFilter, Logger, Registry, ThreadRuntime};
use tokio::net::TcpListener;

/// Build a test kernel [`Ctx`] wired to a JSON [`Shared`] log buffer.
#[expect(clippy::expect_used, reason = "test harness setup")]
pub(crate) fn test_ctx() -> (Ctx, Shared) {
    let sink = Shared::default();
    let filter = LogFilter::parse("debug").expect("valid filter");
    let logger = Logger::new(filter, Format::Json, Box::new(sink.clone()), fixed);
    let runtime = Arc::new(ThreadRuntime::new());
    let kernel = Registry::new().finish(logger, runtime);
    (Ctx::root(&kernel), sink)
}

/// Build a test-only [`FetchPolicy`] permitting plain HTTP to loopback on `ports`.
pub(crate) fn loopback_policy(ports: &[u16]) -> FetchPolicy {
    FetchPolicy {
        allow_http: true,
        fetch_hosts: vec![
            "127.0.0.1".to_owned(),
            "localhost".to_owned(),
            "::1".to_owned(),
        ],
        any_public_host: false,
        proxy_url: None,
        max_redirects: 5,
        max_bytes: 1024 * 1024,
        max_stream_bytes: None,
        timeout: Duration::from_secs(5),
        idle_timeout: Duration::from_secs(5),
        allowed_ports: ports.to_vec(),
        allow_loopback_for_tests: true,
    }
}

/// Spawn a local HTTP/1.1 test server on an ephemeral loopback port.
pub(crate) async fn spawn_http_server<F, Fut>(handler: F) -> SocketAddr
where
    F: Fn(http::Request<Incoming>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = http::Response<Full<Bytes>>> + Send + 'static,
{
    spawn_counted_http_server(handler).await.0
}

/// [`spawn_http_server`] that also counts accepted connections.
#[expect(clippy::expect_used, reason = "test harness setup")]
pub(crate) async fn spawn_counted_http_server<F, Fut>(handler: F) -> (SocketAddr, Arc<AtomicUsize>)
where
    F: Fn(http::Request<Incoming>) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = http::Response<Full<Bytes>>> + Send + 'static,
{
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind loopback listener");
    let addr = listener.local_addr().expect("listener local_addr");
    let handler = Arc::new(handler);
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&accepted);

    tokio::spawn(async move {
        while let Ok((stream, _peer)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            let handler = Arc::clone(&handler);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let svc = service_fn(move |req: http::Request<Incoming>| {
                    let handler = Arc::clone(&handler);
                    async move { Ok::<_, std::convert::Infallible>(handler(req).await) }
                });
                let _ = http1::Builder::new().serve_connection(io, svc).await;
            });
        }
    });

    (addr, accepted)
}

/// Build a plain `Full<Bytes>` response with status and body bytes.
#[expect(clippy::expect_used, reason = "test harness response builder")]
pub(crate) fn bytes_response(status: u16, body: impl Into<Bytes>) -> http::Response<Full<Bytes>> {
    http::Response::builder()
        .status(status)
        .body(Full::new(body.into()))
        .expect("valid response")
}
