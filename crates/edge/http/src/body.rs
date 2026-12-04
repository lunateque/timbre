//! The response side of the wire: the kernel `Response` as a hyper body and
//! `http::Response`, and the framing rules that keep a connection usable.

use crate::log_events::CONTENT_LENGTH_INVALID;
use crate::params::{MAX_LOGGED_VALUE_BYTES, clip};
use http_body_util::{Empty, Full};
use hyper::body::{Bytes, Frame};
use timbre_kernel::Ctx;
use timbre_kernel::http::{Body, Method, Response};

/// The headers that describe the transfer framing rather than the payload:
/// hyper derives them from the body it is handing out, so a kernel
/// `Response` carrying its own (possibly wrong) value must not reach the wire
/// with it. Two exceptions allow a validated `content-length` through:
/// `Body::Stream` (hyper cannot size a stream itself) and `HEAD` responses on
/// 200 or 206 with `Body::Empty` (allowing byte-serving handlers to report
/// resource size without opening a stream). Framing headers are never passed
/// on 1xx, 204 or 304.
const FRAMING_HEADERS: &[&str] = &[
    "content-length",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "proxy-connection",
    "te",
    "upgrade",
    "strict-transport-security",
];

/// The hyper body type the server sends: empty, in-memory, or streamed.
pub(crate) enum Reply {
    /// No body.
    Empty(Empty<Bytes>),
    /// A body held whole.
    Full(Full<Bytes>),
    /// A body produced chunk by chunk from a kernel `Chunks` stream; the
    /// stream's errors close the body.
    Streamed(Streamed),
}

/// The kernel `Chunks` stream seen as a hyper `Body`.
pub(crate) struct Streamed {
    inner: std::pin::Pin<Box<dyn timbre_kernel::http::Chunks + Send>>,
    /// Remaining bytes permitted under the handler's trusted `content-length`;
    /// `None` when undeclared or refused. Enforced during polling (for HTTP/2
    /// parity) and reported by `size_hint`.
    remaining: Option<u64>,
    /// A stream that fails mid-body cannot fail the response any more: the
    /// head is already written. The context is what remains, so the failure
    /// reaches the log with its code.
    ctx: Ctx,
}

impl hyper::body::Body for Reply {
    type Data = Bytes;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        // Reply is an enum of Unpin bodies; the boxes inside are Unpin too.
        match std::pin::Pin::into_inner(self) {
            Self::Empty(body) => std::pin::Pin::new(body)
                .poll_frame(cx)
                .map(|frame| frame.map(|each| each.map_err(Into::into))),
            Self::Full(body) => std::pin::Pin::new(body)
                .poll_frame(cx)
                .map(|frame| frame.map(|each| each.map_err(Into::into))),
            Self::Streamed(body) => std::pin::Pin::new(body).poll_frame(cx),
        }
    }

    fn is_end_stream(&self) -> bool {
        match self {
            Self::Empty(body) => http_body::Body::is_end_stream(body),
            Self::Full(body) => http_body::Body::is_end_stream(body),
            Self::Streamed(_) => false,
        }
    }

    fn size_hint(&self) -> http_body::SizeHint {
        // The log's `bytes` field reads this; an undeclared stream stays
        // unknown, a declared one reports the promised length.
        match self {
            Self::Empty(body) => http_body::Body::size_hint(body),
            Self::Full(body) => http_body::Body::size_hint(body),
            Self::Streamed(body) => http_body::Body::size_hint(body),
        }
    }
}

impl hyper::body::Body for Streamed {
    type Data = Bytes;
    type Error = Box<dyn std::error::Error + Send + Sync>;

    fn poll_frame(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
        let this = std::pin::Pin::into_inner(self);
        if this.remaining == Some(0) {
            return std::task::Poll::Ready(None);
        }
        match this.inner.as_mut().poll_chunk(cx) {
            std::task::Poll::Pending => std::task::Poll::Pending,
            std::task::Poll::Ready(None) => {
                if this.remaining.is_some_and(|rem| rem > 0) {
                    timbre_kernel::log!(
                        this.ctx,
                        warn,
                        crate::log_events::STREAM_FAILED,
                        code = "http.stream_short"
                    );
                    return std::task::Poll::Ready(Some(Err(
                        "stream ended before declared content-length".into(),
                    )));
                }
                std::task::Poll::Ready(None)
            }
            std::task::Poll::Ready(Some(Ok(mut chunk))) => {
                if let Some(rem) = &mut this.remaining {
                    let len = u64::try_from(chunk.len()).unwrap_or(u64::MAX);
                    if len > *rem {
                        let keep = usize::try_from(*rem).unwrap_or(chunk.len());
                        chunk.truncate(keep);
                        *rem = 0;
                    } else {
                        *rem -= len;
                    }
                }
                std::task::Poll::Ready(Some(Ok(Frame::data(Bytes::from(chunk)))))
            }
            std::task::Poll::Ready(Some(Err(failure))) => {
                timbre_kernel::log!(
                    this.ctx,
                    warn,
                    crate::log_events::STREAM_FAILED,
                    code = failure.code().as_str()
                );
                std::task::Poll::Ready(Some(Err(format!("{failure:?}").into())))
            }
        }
    }

    fn size_hint(&self) -> http_body::SizeHint {
        // The remaining declared length is a promise the edge keeps to hyper
        // and reports to the request log before polling begins.
        self.remaining
            .map_or_else(http_body::SizeHint::new, http_body::SizeHint::with_exact)
    }
}

/// The kernel body as the hyper body the server sends. `declared` is the
/// byte count a stream handler promised with a trusted `content-length`.
pub(crate) fn reply(body: Body, ctx: &Ctx, declared: Option<u64>) -> Reply {
    match body {
        Body::Empty => Reply::Empty(Empty::new()),
        Body::Bytes(bytes) => Reply::Full(Full::new(Bytes::from(bytes))),
        Body::Stream(chunks) => Reply::Streamed(Streamed {
            inner: chunks,
            remaining: declared,
            ctx: ctx.clone(),
        }),
    }
}

/// Convert a kernel response; a refused builder means a header name the wire
/// rejects, which is the server's fault: 500.
pub(crate) fn to_hyper(response: Response, ctx: &Ctx, method: Method) -> http::Response<Reply> {
    if response.status < 200 {
        let fallback = plain(500, Some("The server failed to answer.".to_owned()));
        return strip_head_body(method.as_str(), fallback);
    }
    let bodyless = matches!(response.status, 204 | 304);
    let (body, declared, wire_length) = if bodyless {
        (Body::Empty, None, None)
    } else if method == Method::Head {
        let len = match &response.body {
            Body::Bytes(bytes) => Some(u64::try_from(bytes.len()).unwrap_or(u64::MAX)),
            Body::Stream(_) => declared_length(&response.headers, ctx),
            Body::Empty if matches!(response.status, 200 | 206) => {
                declared_length(&response.headers, ctx)
            }
            Body::Empty => None,
        };
        (Body::Empty, None, len)
    } else {
        match response.body {
            Body::Stream(chunks) => {
                let len = declared_length(&response.headers, ctx);
                (Body::Stream(chunks), len, len)
            }
            other => (other, None, None),
        }
    };
    let mut builder = http::Response::builder().status(response.status);
    for (name, value) in &response.headers {
        if is_framing_header(name) {
            continue;
        }
        builder = builder.header(name.as_str(), value.clone());
    }
    if let Some(length) = wire_length {
        builder = builder.header("content-length", length.to_string());
    }
    match builder.body(reply(body, ctx, declared)) {
        Ok(built) => built,
        Err(_) => strip_head_body(
            method.as_str(),
            plain(500, Some("The server failed to answer.".to_owned())),
        ),
    }
}

/// Finalize a reply before writing to the wire: strip any body frames on
/// `HEAD` and enforce transport ownership of `Strict-Transport-Security`.
pub(crate) fn finalize_reply(
    method: &str,
    reply: http::Response<Reply>,
    hsts: Option<&'static str>,
) -> http::Response<Reply> {
    let mut reply = strip_head_body(method, reply);
    // HSTS belongs exclusively to the transport layer: a module must neither
    // disable/override it (`max-age=0`) nor emit it over plain HTTP.
    reply
        .headers_mut()
        .remove(http::header::STRICT_TRANSPORT_SECURITY);
    if let Some(value) = hsts
        && let Ok(parsed) = http::HeaderValue::from_str(value)
    {
        reply
            .headers_mut()
            .insert(http::header::STRICT_TRANSPORT_SECURITY, parsed);
    }
    reply
}

/// Ensure a `HEAD` reply never carries body frames on HTTP/2, preserving a
/// canonical `content-length` on non-bodyless statuses when absent.
pub(crate) fn strip_head_body(method: &str, reply: http::Response<Reply>) -> http::Response<Reply> {
    if method != "HEAD" || matches!(reply.body(), Reply::Empty(_)) {
        return reply;
    }
    let (mut parts, body) = reply.into_parts();
    let status = parts.status.as_u16();
    if status >= 200
        && !matches!(status, 204 | 304)
        && !parts.headers.contains_key(http::header::CONTENT_LENGTH)
        && let Some(exact) = http_body::Body::size_hint(&body).exact()
    {
        parts
            .headers
            .insert(http::header::CONTENT_LENGTH, http::HeaderValue::from(exact));
    }
    http::Response::from_parts(parts, Reply::Empty(Empty::new()))
}

/// The size a handler declared for a streamed body: exactly one
/// `content-length` header whose value is non-empty ASCII digits a `u64`
/// holds. Anything else - a malformed value, several values (even agreeing
/// ones, which hyper would fold into one line the edge cannot vouch for) -
/// is dropped from the wire and logged, because hyper frames the response by
/// this number: a length the edge does not trust must not reach the client.
fn declared_length(headers: &[(String, Vec<u8>)], ctx: &Ctx) -> Option<u64> {
    let values: Vec<&[u8]> = headers
        .iter()
        .filter(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map(|(_, value)| value.as_slice())
        .collect();
    match values.as_slice() {
        // No declaration is normal: the stream stays hyper's to chunk.
        [] => None,
        [only] => parse_length(only).or_else(|| {
            refused_length(ctx, &values);
            None
        }),
        many => {
            refused_length(ctx, many);
            None
        }
    }
}

/// A length value: non-empty ASCII digits, within `u64`. Leading zeros are
/// digits too and hold their value; `+12` or `12abc` do not parse.
fn parse_length(value: &[u8]) -> Option<u64> {
    if value.is_empty() || !value.iter().all(u8::is_ascii_digit) {
        return None;
    }
    // ASCII digits are always valid UTF-8, but the conversion says no
    // explicitly rather than trusting the loop above to stay in step.
    std::str::from_utf8(value).ok()?.parse::<u64>().ok()
}

/// One line saying the handler's `content-length` was not trusted; the value
/// is what arrived, clipped like every other logged one, so the fix is
/// readable from the log.
fn refused_length(ctx: &Ctx, values: &[&[u8]]) {
    let joined = values
        .iter()
        .map(|value| String::from_utf8_lossy(value).into_owned())
        .collect::<Vec<String>>()
        .join(", ");
    timbre_kernel::log!(
        ctx,
        warn,
        CONTENT_LENGTH_INVALID,
        value = clip(&joined, MAX_LOGGED_VALUE_BYTES)
    );
}

/// Whether `name` is one of the framing headers hyper owns.
#[must_use]
pub(crate) fn is_framing_header(name: &str) -> bool {
    FRAMING_HEADERS
        .iter()
        .any(|header| name.eq_ignore_ascii_case(header))
}

/// A plain-text (or empty) response the server produces itself.
pub(crate) fn plain(status: u16, message: Option<String>) -> http::Response<Reply> {
    let body = message.map_or_else(
        || Reply::Empty(Empty::new()),
        |text| Reply::Full(Full::new(Bytes::from(text))),
    );
    match http::Response::builder()
        .status(status)
        .header("content-type", "text/plain; charset=utf-8")
        .body(body)
    {
        Ok(built) => built,
        // The one infallible reply: no headers, empty body.
        Err(_) => http::Response::new(Reply::Empty(Empty::new())),
    }
}

/// Bytes counted for the log line: known for in-memory bodies and for a
/// stream whose handler declared a trusted `content-length`, `0` for a
/// stream whose size nobody knows up front.
pub(crate) fn body_bytes(reply: &http::Response<Reply>) -> u64 {
    use http_body::Body as _;
    // `SizeHint::upper` is already a `u64`.
    reply.body().size_hint().upper().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transport_owns_hsts_and_strips_module_overrides_and_plain_leaks() {
        let mut spoofed = plain(200, Some("ok".to_owned()));
        spoofed.headers_mut().append(
            http::header::STRICT_TRANSPORT_SECURITY,
            http::HeaderValue::from_static("max-age=0"),
        );
        spoofed.headers_mut().append(
            http::header::STRICT_TRANSPORT_SECURITY,
            http::HeaderValue::from_static("max-age=60"),
        );

        let with_hsts = finalize_reply("GET", spoofed, Some("max-age=31536000"));
        let vals: Vec<&str> = with_hsts
            .headers()
            .get_all(http::header::STRICT_TRANSPORT_SECURITY)
            .iter()
            .map(|v| v.to_str().expect("ascii"))
            .collect();
        assert_eq!(vals, vec!["max-age=31536000"]);

        let without_hsts = finalize_reply("GET", with_hsts, None);
        assert!(
            without_hsts
                .headers()
                .get(http::header::STRICT_TRANSPORT_SECURITY)
                .is_none(),
            "plain HTTP must never leak Strict-Transport-Security"
        );
    }
}
