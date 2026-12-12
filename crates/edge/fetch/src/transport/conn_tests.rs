use super::*;
use crate::transport::build_tls_connector;
use http::header::HOST;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use tokio::net::{TcpListener, TcpStream};

/// A cleartext HTTP/2 server answering `200` only to requests that carry
/// the authority in the URI and no `Host` header.
async fn h2_server() -> (std::net::SocketAddr, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let accepted = Arc::new(AtomicUsize::new(0));
    let counter = Arc::clone(&accepted);
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            counter.fetch_add(1, Ordering::SeqCst);
            tokio::spawn(async move {
                let svc = hyper::service::service_fn(|req: http::Request<Incoming>| async move {
                    let well_formed =
                        req.uri().authority().is_some() && !req.headers().contains_key(HOST);
                    let status = if well_formed { 200 } else { 400 };
                    http::Response::builder()
                        .status(status)
                        .body(http_body_util::Full::new(Bytes::from_static(b"ok")))
                });
                let _ = hyper::server::conn::http2::Builder::new(TokioExecutor::new())
                    .serve_connection(TokioIo::new(stream), svc)
                    .await;
            });
        }
    });
    (addr, accepted)
}

#[tokio::test]
async fn concurrent_requests_share_one_http2_connection() {
    let (addr, accepted) = h2_server().await;
    let tcp = TcpStream::connect(addr).await.expect("connect");
    let deadline = Instant::now() + Duration::from_secs(5);
    let sender = handshake(TransportStream::Plain(tcp), true, "127.0.0.1", deadline)
        .await
        .expect("h2 handshake");

    let mut tasks = Vec::new();
    for n in 0..10 {
        let mut shared = sender.share().expect("h2 senders are shared");
        tasks.push(tokio::spawn(async move {
            let tls = build_tls_connector().expect("tls");
            let url = ParsedUrl::parse(&format!("http://{addr}/cover/{n}")).expect("url");
            let params = SendParams {
                tls: &tls,
                url: &url,
                method: http::Method::GET,
                range: None,
                if_range: None,
                headers: &[],
                deadline,
            };
            send(&mut shared, &params)
                .await
                .map(|response| response.status().as_u16())
                .ok()
        }));
    }
    let mut statuses = Vec::new();
    for task in tasks {
        statuses.push(task.await.expect("task"));
    }

    assert_eq!(statuses, vec![Some(200); 10]);
    assert_eq!(accepted.load(Ordering::SeqCst), 1);
}
