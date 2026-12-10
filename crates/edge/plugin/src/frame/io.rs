//! Async `read_frame` and `write_frame` over `tokio::io` pipes.

use super::codec::{decode_frame_typed, decode_header_typed, encode_frame};
use super::{Frame, HEADER_LEN};
use crate::failures::{PluginFailure, ProtocolViolation};
use timbre_kernel::Fallible;
use tokio::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _};

/// Structured error returned by [`read_frame_typed`] so the transport can
/// distinguish wire protocol violations from I/O errors without downcasting.
#[derive(Debug)]
pub(crate) enum FrameReadError {
    Protocol(ProtocolViolation),
    Io(String),
}

impl FrameReadError {
    pub(crate) fn into_failure(self) -> Box<dyn timbre_kernel::Failure> {
        match self {
            Self::Protocol(v) => PluginFailure::protocol(v),
            Self::Io(reason) => PluginFailure::IoError { reason }.boxed(),
        }
    }
}

/// Read one framed message, distinguishing protocol violations from I/O errors.
pub(crate) async fn read_frame_typed<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<Option<Frame>, FrameReadError> {
    let mut header = [0u8; HEADER_LEN];
    let mut filled = 0usize;
    while filled < HEADER_LEN {
        let Some(dst) = header.get_mut(filled..) else {
            break;
        };
        let n = reader
            .read(dst)
            .await
            .map_err(|err| FrameReadError::Io(format!("frame header read failed: {err}")))?;
        if n == 0 {
            if filled == 0 {
                return Ok(None);
            }
            return Err(FrameReadError::Io(format!(
                "unexpected EOF after {filled} of {HEADER_LEN} header bytes"
            )));
        }
        filled += n;
    }
    let parsed = decode_header_typed(header).map_err(FrameReadError::Protocol)?;
    let len = usize::try_from(parsed.len)
        .map_err(|_| FrameReadError::Protocol(ProtocolViolation::MalformedPayload))?;
    let mut payload = vec![0u8; len];
    if len > 0 {
        reader
            .read_exact(&mut payload)
            .await
            .map_err(|err| FrameReadError::Io(format!("frame payload read failed: {err}")))?;
    }
    decode_frame_typed(header, payload)
        .map(Some)
        .map_err(FrameReadError::Protocol)
}

/// Read one framed message from an async byte stream.
///
/// Returns `Ok(None)` only on clean EOF at the first byte of a header.
///
/// # Errors
/// Returns `plugin.protocol_error` on malformed headers/payloads, or
/// `plugin.io_error` on I/O failures or truncated frames.
pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Fallible<Option<Frame>> {
    read_frame_typed(reader)
        .await
        .map_err(FrameReadError::into_failure)
}

/// Encode and write one framed message to an async byte stream, then flush.
///
/// # Errors
/// Returns `plugin.protocol_error` on invalid frames or `plugin.io_error` on I/O failure.
pub async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, frame: &Frame) -> Fallible {
    let bytes = encode_frame(frame)?;
    writer.write_all(&bytes).await.map_err(|err| {
        PluginFailure::IoError {
            reason: format!("frame write failed: {err}"),
        }
        .boxed()
    })?;
    writer.flush().await.map_err(|err| {
        PluginFailure::IoError {
            reason: format!("frame flush failed: {err}"),
        }
        .boxed()
    })
}
