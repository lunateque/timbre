//! Optional transport-layer acceptor hook (such as TLS) for the HTTP edge.
//!
//! Keeping this seam abstract lets `edge/http` stay free of TLS dependencies
//! while enforcing connection limits, timeouts, keepalive and strict ALPN
//! protocol selection uniformly for cleartext and encrypted listeners.

use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;

/// Byte length of the HTTP/2 client connection preface (`PRI * HTTP/2.0\r\n\r\nSM\r\n\r\n`).
const HTTP2_PREFACE_LEN: usize = 24;

/// Async bidirectional byte stream accepted by [`TransportAcceptor`].
pub trait TransportStream: AsyncRead + AsyncWrite + Send + Unpin {}

impl<T: AsyncRead + AsyncWrite + Send + Unpin> TransportStream for T {}

/// Type-erased async stream returned by a [`TransportAcceptor`].
pub type BoxedStream = Pin<Box<dyn TransportStream>>;

/// Application protocol negotiated by the transport (for example via TLS ALPN).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NegotiatedProtocol {
    /// Serve HTTP/1.1 only on this connection.
    Http1,
    /// Serve HTTP/2 only on this connection.
    Http2,
}

/// An accepted transport stream ready for HTTP framing.
pub struct Accepted {
    /// The wrapped byte stream (for example a completed TLS session).
    pub io: BoxedStream,
    /// Application protocol decided during transport setup, or `None` to
    /// auto-detect from the first HTTP bytes.
    pub protocol: Option<NegotiatedProtocol>,
}

/// Optional transport wrapper run after TCP admission and before HTTP framing.
pub trait TransportAcceptor: Send + Sync {
    /// Complete transport setup on `stream` within `budget` (for example a TLS
    /// handshake). Returning `None` closes the connection immediately and
    /// releases its slots without invoking any HTTP route.
    fn accept(
        &self,
        stream: TcpStream,
        peer: SocketAddr,
        budget: Duration,
    ) -> Pin<Box<dyn Future<Output = Option<Accepted>> + Send>>;

    /// Optional `Strict-Transport-Security` header value attached to every HTTP
    /// response served over this transport.
    fn hsts_header(&self) -> Option<&'static str> {
        None
    }
}

/// Bounds reading the 24-byte HTTP/2 client connection preface on an
/// ALPN-negotiated TLS connection while allowing `h2` to flush its initial
/// server `SETTINGS` frame immediately.
pub(crate) struct PrefaceTimeoutIo<S> {
    inner: S,
    remaining: usize,
    deadline: Pin<Box<tokio::time::Sleep>>,
}

impl<S> PrefaceTimeoutIo<S> {
    pub(crate) fn new(inner: S, timeout: Duration) -> Self {
        Self {
            inner,
            remaining: HTTP2_PREFACE_LEN,
            deadline: Box::pin(tokio::time::sleep(timeout)),
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for PrefaceTimeoutIo<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.remaining == 0 {
            return Pin::new(&mut this.inner).poll_read(cx, buf);
        }
        let before = buf.filled().len();
        match Pin::new(&mut this.inner).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                let got = buf.filled().len().saturating_sub(before);
                this.remaining = this.remaining.saturating_sub(got);
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(err)) => Poll::Ready(Err(err)),
            Poll::Pending => match this.deadline.as_mut().poll(cx) {
                Poll::Ready(()) => Poll::Ready(Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "http/2 preface timed out",
                ))),
                Poll::Pending => Poll::Pending,
            },
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for PrefaceTimeoutIo<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}
