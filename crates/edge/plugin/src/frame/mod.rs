//! `timbre-provider-v1` 12-byte little-endian binary framing and async I/O.
//!
//! Wire header layout:
//! - `bytes[0..4]`: `len: u32` (little-endian payload byte count)
//! - `bytes[4]`: `frame_type: u8` (`0x01..=0x0B`)
//! - `bytes[5]`: `flags: u8` (`FLAG_END = 0x01`; all other bits MUST be `0`)
//! - `bytes[6..8]`: `reserved: u16` (little-endian; MUST be `0`)
//! - `bytes[8..12]`: `stream_id: u32` (little-endian; `0` connection-level,
//!   odd host-initiated, even non-zero plugin-initiated)

mod codec;
mod io;

pub use codec::{decode_frame, decode_header, encode_frame};
pub(crate) use io::{FrameReadError, read_frame_typed};
pub use io::{read_frame, write_frame};

use crate::failures::{PluginFailure, ProtocolViolation};
use crate::protocol::{CredentialsUpdate, GoAwayPayload, HostHello, PluginHello};
use timbre_kernel::Fallible;

/// Fixed binary frame header size in bytes.
pub const HEADER_LEN: usize = 12;
/// Maximum payload bytes allowed for a `DATA` (`0x05`) frame (16 KiB).
pub const MAX_DATA_FRAME: u32 = 16_384;
/// Maximum payload bytes allowed for any control frame (1 MiB).
pub const MAX_CONTROL_FRAME: u32 = 1_048_576;
/// Flag bit marking the final frame of a stream.
pub const FLAG_END: u8 = 0x01;
/// 4-byte ASCII magic prefix required on every `HELLO` payload.
pub const HELLO_MAGIC: &[u8; 4] = b"TPV1";
/// Current `timbre-provider-v1` protocol version number.
pub const PROTOCOL_VERSION: u32 = 1;

/// Wire frame discriminator byte (`bytes[4]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FrameType {
    /// Connection handshake carrying `TPV1<json>`.
    Hello = 0x01,
    /// Host-initiated JSON RPC request envelope.
    Req = 0x02,
    /// JSON RPC response metadata or unary payload.
    Resp = 0x03,
    /// Structured JSON RPC error envelope.
    Err = 0x04,
    /// Streamed binary audio chunk (capped at 16 KiB).
    Data = 0x05,
    /// Per-stream credit refill (exact 4-byte LE `u32 > 0`).
    Window = 0x06,
    /// Stream cancellation signal (empty payload).
    Cancel = 0x07,
    /// Connection liveness probe (exact 8-byte LE `u64` nonce).
    Ping = 0x08,
    /// Connection liveness acknowledgement (exact 8-byte LE `u64` nonce).
    Pong = 0x09,
    /// Graceful drain notification (optional UTF-8 JSON `{"reason":"..."}`).
    GoAway = 0x0A,
    /// Plugin-initiated credential refresh notification (even `stream_id`).
    CredentialsUpdated = 0x0B,
}

impl FrameType {
    /// Decode a wire frame type byte.
    pub const fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0x01 => Some(Self::Hello),
            0x02 => Some(Self::Req),
            0x03 => Some(Self::Resp),
            0x04 => Some(Self::Err),
            0x05 => Some(Self::Data),
            0x06 => Some(Self::Window),
            0x07 => Some(Self::Cancel),
            0x08 => Some(Self::Ping),
            0x09 => Some(Self::Pong),
            0x0A => Some(Self::GoAway),
            0x0B => Some(Self::CredentialsUpdated),
            _ => None,
        }
    }

    /// Return the raw wire discriminator byte.
    pub const fn as_byte(self) -> u8 {
        self as u8
    }

    /// Maximum permitted payload length in bytes for this frame type.
    pub const fn max_payload_len(self) -> u32 {
        match self {
            Self::Data => MAX_DATA_FRAME,
            _ => MAX_CONTROL_FRAME,
        }
    }

    /// Whether `stream_id` satisfies connection/host/plugin parity rules.
    pub const fn is_valid_stream_id(self, stream_id: u32) -> bool {
        match self {
            Self::Hello | Self::Ping | Self::Pong | Self::GoAway => stream_id == 0,
            Self::Req | Self::Data | Self::Window => stream_id % 2 == 1,
            Self::CredentialsUpdated => stream_id != 0 && stream_id.is_multiple_of(2),
            Self::Resp | Self::Err | Self::Cancel => stream_id != 0,
        }
    }
}

/// Decoded and validated 12-byte frame header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameHeader {
    /// Payload length in bytes.
    pub len: u32,
    /// Frame discriminator.
    pub frame_type: FrameType,
    /// Validated flag bits (only [`FLAG_END`] may be set).
    pub flags: u8,
    /// Validated stream identifier.
    pub stream_id: u32,
}

/// Complete validated `timbre-provider-v1` wire frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Frame discriminator.
    pub frame_type: FrameType,
    /// Flag bits (`0` or [`FLAG_END`]).
    pub flags: u8,
    /// Connection (`0`), host (odd), or plugin (even non-zero) stream id.
    pub stream_id: u32,
    /// Validated raw payload bytes.
    pub payload: Vec<u8>,
}

impl Frame {
    /// Returns `true` when [`FLAG_END`] is set on this frame.
    pub const fn is_end(&self) -> bool {
        (self.flags & FLAG_END) != 0
    }

    /// Construct a host `HELLO` frame.
    ///
    /// # Errors
    /// Returns `plugin.protocol_error` if `hello` violates protocol bounds.
    pub fn hello_host(hello: &HostHello) -> Fallible<Self> {
        Ok(Self {
            frame_type: FrameType::Hello,
            flags: 0,
            stream_id: 0,
            payload: hello.encode()?,
        })
    }

    /// Construct a plugin `HELLO` frame.
    ///
    /// # Errors
    /// Returns `plugin.protocol_error` if `hello` fails validation.
    pub fn hello_plugin(hello: &PluginHello) -> Fallible<Self> {
        Ok(Self {
            frame_type: FrameType::Hello,
            flags: 0,
            stream_id: 0,
            payload: hello.encode()?,
        })
    }

    /// Construct a `REQ` frame from serialized JSON bytes.
    pub fn req(stream_id: u32, json_payload: Vec<u8>) -> Self {
        Self {
            frame_type: FrameType::Req,
            flags: FLAG_END,
            stream_id,
            payload: json_payload,
        }
    }

    /// Construct a `RESP` frame carrying JSON metadata or unary reply data.
    ///
    /// # Errors
    /// Returns `plugin.protocol_error` if JSON serialization fails.
    pub fn resp(stream_id: u32, value: &serde_json::Value, end: bool) -> Fallible<Self> {
        let payload = serde_json::to_vec(value)
            .map_err(|_| PluginFailure::protocol(ProtocolViolation::MalformedPayload))?;
        Ok(Self {
            frame_type: FrameType::Resp,
            flags: if end { FLAG_END } else { 0 },
            stream_id,
            payload,
        })
    }

    /// Construct an `ERR` frame from serialized JSON bytes.
    pub fn err(stream_id: u32, json_payload: Vec<u8>) -> Self {
        Self {
            frame_type: FrameType::Err,
            flags: FLAG_END,
            stream_id,
            payload: json_payload,
        }
    }

    /// Construct a `DATA` frame.
    pub fn data(stream_id: u32, payload: Vec<u8>, end: bool) -> Self {
        Self {
            frame_type: FrameType::Data,
            flags: if end { FLAG_END } else { 0 },
            stream_id,
            payload,
        }
    }

    /// Construct a `WINDOW` credit refill frame (`increment` MUST be `> 0`).
    pub fn window(stream_id: u32, increment: u32) -> Self {
        Self {
            frame_type: FrameType::Window,
            flags: 0,
            stream_id,
            payload: increment.to_le_bytes().to_vec(),
        }
    }

    /// Construct a `CANCEL` frame with an empty payload.
    pub fn cancel(stream_id: u32) -> Self {
        Self {
            frame_type: FrameType::Cancel,
            flags: 0,
            stream_id,
            payload: Vec::new(),
        }
    }

    /// Construct a `PING` frame with an 8-byte little-endian nonce.
    pub fn ping(nonce: u64) -> Self {
        Self {
            frame_type: FrameType::Ping,
            flags: 0,
            stream_id: 0,
            payload: nonce.to_le_bytes().to_vec(),
        }
    }

    /// Construct a `PONG` frame echoing an 8-byte little-endian nonce.
    pub fn pong(nonce: u64) -> Self {
        Self {
            frame_type: FrameType::Pong,
            flags: 0,
            stream_id: 0,
            payload: nonce.to_le_bytes().to_vec(),
        }
    }

    /// Construct a `GOAWAY` frame with an optional drain reason.
    ///
    /// # Errors
    /// Returns `plugin.protocol_error` if JSON encoding fails.
    pub fn goaway(reason: Option<&str>) -> Fallible<Self> {
        let payload = match reason {
            None => Vec::new(),
            Some(text) => serde_json::to_vec(&GoAwayPayload {
                reason: text.to_owned(),
            })
            .map_err(|_| PluginFailure::protocol(ProtocolViolation::MalformedPayload))?,
        };
        Ok(Self {
            frame_type: FrameType::GoAway,
            flags: 0,
            stream_id: 0,
            payload,
        })
    }

    /// Construct a `CREDENTIALS_UPDATED` frame on an even non-zero stream id.
    ///
    /// # Errors
    /// Returns `plugin.protocol_error` if JSON encoding fails.
    pub fn credentials_updated(stream_id: u32, update: &CredentialsUpdate) -> Fallible<Self> {
        Ok(Self {
            frame_type: FrameType::CredentialsUpdated,
            flags: FLAG_END,
            stream_id,
            payload: update.encode()?,
        })
    }

    /// Extract the positive 4-byte LE credit increment from a `WINDOW` frame.
    ///
    /// # Errors
    /// Returns `plugin.protocol_error` if this is not a valid `WINDOW` frame.
    pub fn window_increment(&self) -> Fallible<u32> {
        if self.frame_type != FrameType::Window {
            return Err(PluginFailure::protocol(
                ProtocolViolation::UnexpectedFrame {
                    frame_type: self.frame_type.as_byte(),
                    stream_id: self.stream_id,
                },
            ));
        }
        codec::decode_window_payload(&self.payload).map_err(PluginFailure::protocol)
    }

    /// Extract the 8-byte LE nonce from a `PING` or `PONG` frame.
    ///
    /// # Errors
    /// Returns `plugin.protocol_error` if this is not a `PING`/`PONG` frame.
    pub fn ping_nonce(&self) -> Fallible<u64> {
        if !matches!(self.frame_type, FrameType::Ping | FrameType::Pong) {
            return Err(PluginFailure::protocol(
                ProtocolViolation::UnexpectedFrame {
                    frame_type: self.frame_type.as_byte(),
                    stream_id: self.stream_id,
                },
            ));
        }
        codec::decode_nonce_payload(self.frame_type, &self.payload).map_err(PluginFailure::protocol)
    }

    /// Parse the optional reason text from a `GOAWAY` frame.
    ///
    /// # Errors
    /// Returns `plugin.protocol_error` if payload is not empty or valid JSON.
    pub fn goaway_reason(&self) -> Fallible<Option<String>> {
        if self.frame_type != FrameType::GoAway {
            return Err(PluginFailure::protocol(
                ProtocolViolation::UnexpectedFrame {
                    frame_type: self.frame_type.as_byte(),
                    stream_id: self.stream_id,
                },
            ));
        }
        if self.payload.is_empty() {
            return Ok(None);
        }
        let parsed: GoAwayPayload = serde_json::from_slice(&self.payload)
            .map_err(|_| PluginFailure::protocol(ProtocolViolation::MalformedPayload))?;
        Ok((!parsed.reason.is_empty()).then_some(parsed.reason))
    }
}
