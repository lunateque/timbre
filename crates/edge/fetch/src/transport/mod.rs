//! Direct pinned-IP and admin-proxied TCP + `tokio-rustls` + `hyper` HTTP/1.1
//! transport.
//!
//! Direct mode connects exclusively to pre-validated `SocketAddr` candidates
//! via `tokio::net::TcpStream::connect` so no HTTP client connector can
//! re-resolve DNS and bypass the SSRF guard.

mod attempt;
pub(crate) mod proxy;
pub(crate) mod proxy_parse;

pub(crate) use proxy::connect_via_proxy;
pub(crate) use proxy_parse::ProxyConfig;
pub use proxy_parse::validate_proxy_url;

use attempt::{HANDSHAKE_ATTEMPT, open_pinned, open_stream};

use crate::failures::FetchFailure;
use crate::url::{ParsedHost, ParsedUrl, Scheme};
use bytes::Bytes;
use http::header::{
    ACCEPT_ENCODING, CONNECTION, HOST, HeaderName, HeaderValue, IF_RANGE, RANGE, USER_AGENT,
};
use http::{Method, Request};
use http_body_util::Empty;
use hyper::body::Incoming;
use hyper_util::rt::TokioIo;
use rustls::crypto::aws_lc_rs;
use rustls::{ClientConfig, RootCertStore};
use rustls_pki_types::ServerName;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use timbre_kernel::Fallible;
use timbre_kernel::media::ByteSpan;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio::time::{Instant, timeout_at};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

const DEFAULT_USER_AGENT: &str = "timbre-fetch/0.1";

/// Build the shared `tokio-rustls` client connector using `webpki-roots` and
/// the `aws-lc-rs` crypto provider.
pub(crate) fn build_tls_connector() -> Fallible<TlsConnector> {
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(aws_lc_rs::default_provider());
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|err| {
            FetchFailure::TlsFailed {
                host: String::new(),
                reason: format!("TLS protocol setup failed: {err}"),
            }
            .boxed()
        })?
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(TlsConnector::from(Arc::new(config)))
}

enum TransportStream {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for TransportStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_read(cx, buf),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for TransportStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_write(cx, buf),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_flush(cx),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_shutdown(cx),
            Self::Tls(stream) => Pin::new(stream.as_mut()).poll_shutdown(cx),
        }
    }
}

/// Parameters for one outbound HTTP/1.1 hop.
pub(crate) struct SendParams<'a> {
    pub(crate) tls: &'a TlsConnector,
    pub(crate) url: &'a ParsedUrl,
    pub(crate) method: Method,
    pub(crate) range: Option<ByteSpan>,
    pub(crate) if_range: Option<&'a str>,
    pub(crate) headers: &'a [(HeaderName, HeaderValue)],
    pub(crate) deadline: Instant,
}

/// Connect across pre-validated `pinned_addrs` (falling back across DNS
/// records such as IPv6 to IPv4), negotiate TLS if `https://`, and execute
/// one HTTP/1.1 request within `deadline`.
pub(crate) async fn send_pinned(
    pinned_addrs: &[SocketAddr],
    params: SendParams<'_>,
) -> Fallible<http::Response<Incoming>> {
    let stream = open_pinned(pinned_addrs, &params, HANDSHAKE_ATTEMPT).await?;
    send_over_stream(stream, params).await
}

/// Connect through an admin-configured `http://` CONNECT or `socks5h://` proxy
/// tunnel, negotiate TLS if `https://`, and execute one HTTP/1.1 request.
pub(crate) async fn send_proxied(
    proxy: &ProxyConfig,
    params: SendParams<'_>,
) -> Fallible<http::Response<Incoming>> {
    let url = params.url;
    let stream = open_stream(&params, HANDSHAKE_ATTEMPT, |_, until| {
        connect_via_proxy(proxy, url, until)
    })
    .await?;
    send_over_stream(stream, params).await
}

async fn wrap_tls(
    tcp: TcpStream,
    params: &SendParams<'_>,
    until: Instant,
) -> Fallible<TransportStream> {
    let host_label = params.url.host_str();
    match params.url.scheme {
        Scheme::Http => Ok(TransportStream::Plain(tcp)),
        Scheme::Https => {
            let server_name = build_server_name(&params.url.host, &host_label)?;
            let tls_stream = timeout_at(until, params.tls.connect(server_name, tcp))
                .await
                .map_err(|_| {
                    FetchFailure::Timeout {
                        host: host_label.clone(),
                    }
                    .boxed()
                })?
                .map_err(|err| {
                    FetchFailure::TlsFailed {
                        host: host_label.clone(),
                        reason: err.to_string(),
                    }
                    .boxed()
                })?;
            Ok(TransportStream::Tls(Box::new(tls_stream)))
        }
    }
}

async fn send_over_stream(
    stream: TransportStream,
    params: SendParams<'_>,
) -> Fallible<http::Response<Incoming>> {
    let host_label = params.url.host_str();
    let io = TokioIo::new(stream);
    let (mut sender, conn) = timeout_at(params.deadline, hyper::client::conn::http1::handshake(io))
        .await
        .map_err(|_| {
            FetchFailure::Timeout {
                host: host_label.clone(),
            }
            .boxed()
        })?
        .map_err(|err| {
            FetchFailure::UpstreamError {
                reason: format!("HTTP/1.1 handshake failed: {err}"),
            }
            .boxed()
        })?;

    tokio::spawn(async move {
        let _ = conn.await;
    });

    let request = build_http_request(
        params.url,
        params.method,
        params.range,
        params.if_range,
        params.headers,
    )?;
    timeout_at(params.deadline, sender.send_request(request))
        .await
        .map_err(|_| FetchFailure::Timeout { host: host_label }.boxed())?
        .map_err(|err| {
            FetchFailure::UpstreamError {
                reason: format!("HTTP/1.1 request failed: {err}"),
            }
            .boxed()
        })
}

fn build_server_name(host: &ParsedHost, host_label: &str) -> Fallible<ServerName<'static>> {
    match host {
        ParsedHost::Domain(domain) => ServerName::try_from(domain.clone()).map_err(|err| {
            FetchFailure::TlsFailed {
                host: host_label.to_owned(),
                reason: format!("invalid SNI hostname: {err}"),
            }
            .boxed()
        }),
        ParsedHost::Ip(ip) => Ok(ServerName::from(*ip)),
    }
}

fn build_http_request(
    url: &ParsedUrl,
    method: Method,
    range: Option<ByteSpan>,
    if_range: Option<&str>,
    headers: &[(HeaderName, HeaderValue)],
) -> Fallible<Request<Empty<Bytes>>> {
    let mut builder = Request::builder()
        .method(method)
        .uri(url.request_target())
        .header(HOST, url.host_header())
        .header(CONNECTION, "close")
        .header(ACCEPT_ENCODING, "identity");

    let mut has_user_agent = false;
    for (name, value) in headers {
        if *name == USER_AGENT {
            has_user_agent = true;
        }
        builder = builder.header(name, value);
    }
    if !has_user_agent {
        builder = builder.header(USER_AGENT, DEFAULT_USER_AGENT);
    }
    if let Some(span) = range {
        builder = builder.header(RANGE, format!("bytes={}-{}", span.start(), span.end()));
    }
    if let Some(validator) = if_range {
        builder = builder.header(IF_RANGE, validator);
    }

    builder.body(Empty::new()).map_err(|err| {
        FetchFailure::InvalidUrl {
            reason: format!("could not construct HTTP request: {err}"),
        }
        .boxed()
    })
}

async fn connect_any_pinned(
    pinned_addrs: &[SocketAddr],
    host_label: &str,
    deadline: Instant,
) -> Fallible<TcpStream> {
    let mut last_err: Option<io::Error> = None;
    for &addr in pinned_addrs {
        match timeout_at(deadline, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(err)) => last_err = Some(err),
            Err(_) => {
                return Err(FetchFailure::Timeout {
                    host: host_label.to_owned(),
                }
                .boxed());
            }
        }
    }
    let reason = last_err.map_or_else(
        || "no verified addresses available".to_owned(),
        |err| err.to_string(),
    );
    Err(FetchFailure::ConnectFailed {
        host: host_label.to_owned(),
        reason,
    }
    .boxed())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn connect_any_pinned_falls_back_from_closed_addr_to_live_addr() {
        let dead_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind dead");
        let dead_addr = dead_listener.local_addr().expect("dead addr");
        drop(dead_listener);

        let live_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind live");
        let live_addr = live_listener.local_addr().expect("live addr");
        let accept = tokio::spawn(async move { live_listener.accept().await.is_ok() });

        let deadline = Instant::now() + Duration::from_secs(3);
        let stream = connect_any_pinned(&[dead_addr, live_addr], "dual.example", deadline)
            .await
            .expect("should fall back to live address");
        assert_eq!(stream.peer_addr().expect("peer"), live_addr);
        drop(stream);
        assert!(accept.await.expect("accept task"));
    }
}
