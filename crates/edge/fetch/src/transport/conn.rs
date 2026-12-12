//! One client connection over an established stream: HTTP/2 when TLS
//! negotiated `h2`, HTTP/1.1 otherwise, and requests sent over it.

use super::{SendParams, TransportStream};
use crate::failures::FetchFailure;
use crate::url::ParsedUrl;
use bytes::Bytes;
use http::Request;
use http::header::{ACCEPT_ENCODING, HOST, HeaderName, HeaderValue, IF_RANGE, RANGE, USER_AGENT};
use http_body_util::Empty;
use hyper::body::Incoming;
use hyper::client::conn::{http1, http2};
use hyper_util::rt::{TokioExecutor, TokioIo};
use timbre_kernel::media::ByteSpan;
use timbre_kernel::{Failure, Fallible};
use tokio::time::{Instant, timeout_at};

const DEFAULT_USER_AGENT: &str = "timbre-fetch/0.1";

/// The sending half of a client connection.
pub(super) enum Sender {
    /// One request at a time; reusable once the previous body is read.
    H1(http1::SendRequest<Empty<Bytes>>),
    /// Many concurrent requests over one connection; clones share it.
    H2(http2::SendRequest<Empty<Bytes>>),
}

impl Sender {
    /// Whether a request can be sent now.
    pub(super) fn is_ready(&self) -> bool {
        match self {
            Self::H1(sender) => sender.is_ready(),
            Self::H2(sender) => sender.is_ready(),
        }
    }

    pub(super) fn is_closed(&self) -> bool {
        match self {
            Self::H1(sender) => sender.is_closed(),
            Self::H2(sender) => sender.is_closed(),
        }
    }

    pub(super) fn share(&self) -> Option<Self> {
        match self {
            Self::H1(_) => None,
            Self::H2(sender) => Some(Self::H2(sender.clone())),
        }
    }
}

/// Why a request got no response head.
pub(super) enum SendError {
    /// The connection failed; a fresh one may succeed.
    Connection(Box<dyn Failure>),
    /// The deadline passed or the request could not be built.
    Final(Box<dyn Failure>),
}

impl SendError {
    pub(super) fn into_failure(self) -> Box<dyn Failure> {
        match self {
            Self::Connection(failure) | Self::Final(failure) => failure,
        }
    }
}

/// Start a client connection over `stream`, HTTP/2 when `h2`.
pub(super) async fn handshake(
    stream: TransportStream,
    h2: bool,
    host_label: &str,
    deadline: Instant,
) -> Fallible<Sender> {
    let io = TokioIo::new(stream);
    let timeout = || {
        FetchFailure::Timeout {
            host: host_label.to_owned(),
        }
        .boxed()
    };
    let failed = |err: hyper::Error| {
        FetchFailure::UpstreamError {
            reason: format!("HTTP handshake failed: {err}"),
        }
        .boxed()
    };
    if h2 {
        let (sender, conn) = timeout_at(deadline, http2::handshake(TokioExecutor::new(), io))
            .await
            .map_err(|_| timeout())?
            .map_err(failed)?;
        tokio::spawn(async move {
            let _ = conn.await;
        });
        return Ok(Sender::H2(sender));
    }
    let (sender, conn) = timeout_at(deadline, http1::handshake(io))
        .await
        .map_err(|_| timeout())?
        .map_err(failed)?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(Sender::H1(sender))
}

/// Send one request described by `params` and wait for the response head.
pub(super) async fn send(
    sender: &mut Sender,
    params: &SendParams<'_>,
) -> Result<http::Response<Incoming>, SendError> {
    let h2 = matches!(sender, Sender::H2(_));
    let request = build_http_request(params, h2).map_err(SendError::Final)?;
    let result = match sender {
        Sender::H1(sender) => timeout_at(params.deadline, sender.send_request(request)).await,
        Sender::H2(sender) => timeout_at(params.deadline, sender.send_request(request)).await,
    };
    match result {
        Ok(Ok(response)) => Ok(response),
        Ok(Err(err)) => Err(SendError::Connection(
            FetchFailure::UpstreamError {
                reason: format!("HTTP request failed: {err}"),
            }
            .boxed(),
        )),
        Err(_) => Err(SendError::Final(
            FetchFailure::Timeout {
                host: params.url.host_str(),
            }
            .boxed(),
        )),
    }
}

fn build_http_request(params: &SendParams<'_>, h2: bool) -> Fallible<Request<Empty<Bytes>>> {
    let url: &ParsedUrl = params.url;
    // HTTP/2 carries the authority in the request URI and has no `Host`.
    let mut builder = if h2 {
        Request::builder().uri(url.to_url_string())
    } else {
        Request::builder()
            .uri(url.request_target())
            .header(HOST, url.host_header())
    };
    builder = builder
        .method(params.method.clone())
        .header(ACCEPT_ENCODING, "identity");

    let headers: &[(HeaderName, HeaderValue)] = params.headers;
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
    let range: Option<ByteSpan> = params.range;
    if let Some(span) = range {
        builder = builder.header(RANGE, format!("bytes={}-{}", span.start(), span.end()));
    }
    if let Some(validator) = params.if_range {
        builder = builder.header(IF_RANGE, validator);
    }
    builder.body(Empty::new()).map_err(|err| {
        FetchFailure::InvalidUrl {
            reason: format!("could not construct HTTP request: {err}"),
        }
        .boxed()
    })
}

#[cfg(test)]
#[path = "conn_tests.rs"]
mod tests;
