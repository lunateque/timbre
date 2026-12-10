//! Typed RPC envelopes (`PluginAccount`, `ReqEnvelope`, `ErrEnvelope`) and
//! credit-tracked [`DataStream`] for `timbre-provider-v1` requests.

use crate::failures::{PluginFailure, ProtocolViolation};
use crate::frame::MAX_DATA_FRAME;
use crate::protocol::CredentialsUpdate;
use crate::transport::TransportState;
use bytes::{Bytes, BytesMut};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::task::{Context, Poll, Waker};
use timbre_kernel::http::Chunks;
use timbre_kernel::{BoxFuture, Failure, Fallible, Secret};

/// Async host hook invoked when a plugin sends `CREDENTIALS_UPDATED` (`0x0B`).
///
/// Returning `Ok(true)` acknowledges that the new credential generation was
/// persisted; `Ok(false)` reports a stale CAS generation.
pub type CredentialsCallback =
    Arc<dyn Fn(CredentialsUpdate) -> BoxFuture<Fallible<bool>> + Send + Sync>;

/// Per-request account context sent inside a `REQ` envelope.
///
/// The credential payload is wrapped in [`Secret`] so it is never printed
/// in logs or `Debug` output.
#[derive(Clone, Debug)]
pub struct PluginAccount {
    /// Provider-scoped account identifier.
    pub account: String,
    /// Monotonic credential generation stored in the host vault.
    pub generation: u64,
    /// Serialized credential payload (OAuth token, cookies, or session secret).
    pub credential: Secret<String>,
}

#[derive(Serialize, Deserialize)]
struct WirePluginAccount {
    account: String,
    generation: u64,
    credential: String,
}

impl Serialize for PluginAccount {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let wire = WirePluginAccount {
            account: self.account.clone(),
            generation: self.generation,
            credential: self.credential.expose().clone(),
        };
        wire.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PluginAccount {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let wire = WirePluginAccount::deserialize(deserializer)?;
        Ok(Self {
            account: wire.account,
            generation: wire.generation,
            credential: Secret::new(wire.credential),
        })
    }
}

/// Wire JSON body of a host-initiated `REQ` (`0x02`) frame.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReqEnvelope {
    /// Operation identifier (for example `"search"`, `"fetch"`, `"locate"`, `"read"`, `"timed"`).
    pub op: String,
    /// Relative request deadline in milliseconds enforced by host and plugin.
    pub deadline_ms: u64,
    /// Optional per-user credentials for authenticated requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<PluginAccount>,
    /// Operation-specific JSON arguments.
    pub params: serde_json::Value,
}

impl ReqEnvelope {
    /// Serialize this request envelope into UTF-8 JSON bytes.
    ///
    /// # Errors
    /// Returns `plugin.protocol_error` if JSON serialization fails.
    pub fn encode(&self) -> Fallible<Vec<u8>> {
        serde_json::to_vec(self)
            .map_err(|_| PluginFailure::protocol(ProtocolViolation::MalformedPayload))
    }

    /// Deserialize a `REQ` envelope from UTF-8 JSON bytes.
    ///
    /// # Errors
    /// Returns `plugin.protocol_error` if JSON parsing fails.
    pub fn decode(payload: &[u8]) -> Fallible<Self> {
        serde_json::from_slice(payload)
            .map_err(|_| PluginFailure::protocol(ProtocolViolation::MalformedPayload))
    }
}

const fn default_err_status() -> u16 {
    502
}

/// Wire JSON body of a plugin `ERR` (`0x04`) frame.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrEnvelope {
    /// Machine-readable plugin error code.
    pub code: String,
    /// Untrusted human-readable diagnostic message (logs only).
    #[serde(default)]
    pub message: String,
    /// Suggested HTTP status code (clamped to `400..=599` by the host).
    #[serde(default = "default_err_status")]
    pub status: u16,
    /// Whether retrying the request may succeed.
    #[serde(default)]
    pub retryable: bool,
}

impl ErrEnvelope {
    /// Serialize this error envelope into UTF-8 JSON bytes.
    ///
    /// # Errors
    /// Returns `plugin.protocol_error` if JSON serialization fails.
    pub fn encode(&self) -> Fallible<Vec<u8>> {
        serde_json::to_vec(self)
            .map_err(|_| PluginFailure::protocol(ProtocolViolation::MalformedPayload))
    }

    /// Deserialize an `ERR` envelope from UTF-8 JSON bytes.
    ///
    /// # Errors
    /// Returns `plugin.protocol_error` if JSON parsing fails.
    pub fn decode(payload: &[u8]) -> Fallible<Self> {
        serde_json::from_slice(payload)
            .map_err(|_| PluginFailure::protocol(ProtocolViolation::MalformedPayload))
    }

    /// Convert this wire envelope into a typed [`PluginFailure::RpcError`].
    pub fn into_failure(self) -> PluginFailure {
        let status = if (400..=599).contains(&self.status) {
            self.status
        } else {
            502
        };
        PluginFailure::RpcError {
            remote_code: self.code,
            status,
            message: self.message,
            retryable: self.retryable,
        }
    }
}

/// Credit-bounded byte buffer shared between the non-blocking `stdout` reader
/// and a [`DataStream`] consumer.
///
/// Total buffered bytes never exceed `INITIAL_WINDOW` (256 KiB) because the
/// reader enforces credit accounting before pushing any chunk, and coalescing
/// into one `BytesMut` defeats 1-byte-frame allocation amplification.
pub(crate) struct StreamBuffer {
    inner: Mutex<StreamBufInner>,
}

struct StreamBufInner {
    buf: BytesMut,
    eof: bool,
    error: Option<Box<dyn Failure>>,
    waker: Option<Waker>,
}

impl StreamBuffer {
    pub(crate) fn new() -> Self {
        Self {
            inner: Mutex::new(StreamBufInner {
                buf: BytesMut::new(),
                eof: false,
                error: None,
                waker: None,
            }),
        }
    }

    pub(crate) fn push_data(&self, bytes: &[u8], end_stream: bool) {
        let waker = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if !bytes.is_empty() {
                guard.buf.extend_from_slice(bytes);
            }
            if end_stream {
                guard.eof = true;
            }
            guard.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }

    pub(crate) fn finish_eof(&self) {
        let waker = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            guard.eof = true;
            guard.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }

    pub(crate) fn push_error(&self, err: Box<dyn Failure>) {
        let waker = {
            let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
            if guard.error.is_none() {
                guard.error = Some(err);
            }
            guard.waker.take()
        };
        if let Some(w) = waker {
            w.wake();
        }
    }

    fn poll_take(&self, cx: &mut Context<'_>) -> Poll<Option<Fallible<Bytes>>> {
        let mut guard = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if !guard.buf.is_empty() {
            let max_chunk = usize::try_from(MAX_DATA_FRAME).unwrap_or(16_384);
            let take = guard.buf.len().min(max_chunk);
            let chunk = guard.buf.split_to(take).freeze();
            return Poll::Ready(Some(Ok(chunk)));
        }
        if let Some(err) = guard.error.take() {
            return Poll::Ready(Some(Err(err)));
        }
        if guard.eof {
            return Poll::Ready(None);
        }
        guard.waker = Some(cx.waker().clone());
        Poll::Pending
    }
}

/// Streaming `DATA` body returned by [`PluginClient::call_stream`](crate::PluginClient::call_stream).
///
/// Draining bytes triggers `WINDOW` credit refills at each 64 KiB threshold;
/// dropping an unfinished stream automatically sends `CANCEL` to the plugin
/// and enters the 5-second post-`CANCEL` grace drop window.
pub struct DataStream {
    stream_id: u32,
    buffer: Arc<StreamBuffer>,
    transport: Arc<TransportState>,
    finished: bool,
}

impl DataStream {
    pub(crate) fn new(
        stream_id: u32,
        buffer: Arc<StreamBuffer>,
        transport: Arc<TransportState>,
    ) -> Self {
        Self {
            stream_id,
            buffer,
            transport,
            finished: false,
        }
    }

    /// Return the host-allocated odd stream identifier for this stream.
    pub const fn stream_id(&self) -> u32 {
        self.stream_id
    }

    /// Receive the next chunk of `DATA` bytes, or `None` on clean EOF.
    pub async fn next_chunk(&mut self) -> Option<Fallible<Bytes>> {
        std::future::poll_fn(|cx| self.poll_next_bytes(cx)).await
    }

    /// Explicitly cancel this stream, sending `CANCEL` to the plugin.
    pub fn cancel(&mut self) {
        if !self.finished {
            self.finished = true;
            self.transport.cancel_stream(self.stream_id);
        }
    }

    fn poll_next_bytes(&mut self, cx: &mut Context<'_>) -> Poll<Option<Fallible<Bytes>>> {
        if self.finished {
            return Poll::Ready(None);
        }
        match self.buffer.poll_take(cx) {
            Poll::Ready(Some(Ok(chunk))) => {
                self.transport.on_drain(self.stream_id, chunk.len());
                Poll::Ready(Some(Ok(chunk)))
            }
            Poll::Ready(Some(Err(err))) => {
                self.finished = true;
                self.transport.close_stream(self.stream_id);
                Poll::Ready(Some(Err(err)))
            }
            Poll::Ready(None) => {
                self.finished = true;
                self.transport.close_stream(self.stream_id);
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Chunks for DataStream {
    fn poll_chunk(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Fallible<Vec<u8>>>> {
        match self.poll_next_bytes(cx) {
            Poll::Ready(Some(Ok(bytes))) => Poll::Ready(Some(Ok(bytes.to_vec()))),
            Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(err))),
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

impl Drop for DataStream {
    fn drop(&mut self) {
        if self.finished {
            self.transport.close_stream(self.stream_id);
        } else {
            self.finished = true;
            self.transport.cancel_stream(self.stream_id);
        }
    }
}
