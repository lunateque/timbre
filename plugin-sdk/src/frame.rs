//! Wire framing types and header codec for `timbre-provider-v1`.
//!
//! Every frame carries a 12-byte little-endian header:
//! - `bytes[0..4]`: payload length (`u32`, LE)
//! - `bytes[4]`: [`FrameType`] (`u8`)
//! - `bytes[5]`: flags (`u8`; only [`FLAG_END`] `0x01` is valid)
//! - `bytes[6..8]`: reserved (`u16`, LE; must be `0`)
//! - `bytes[8..12]`: stream id (`u32`, LE; `0` = connection, odd = host, even = plugin)

pub use crate::frame_io::{FrameError, read_frame, write_frame};

/// Fixed length of a `timbre-provider-v1` frame header in bytes.
pub const HEADER_LEN: usize = 12;

/// Maximum payload size of a [`FrameType::Data`] frame (16 KiB).
pub const MAX_DATA_FRAME: u32 = 16_384;

/// Maximum payload size of any non-`Data` control frame (1 MiB).
pub const MAX_CONTROL_FRAME: u32 = 1_048_576;

/// Flag indicating this frame closes the stream in the sender's direction.
pub const FLAG_END: u8 = 0x01;

/// Four-byte magic prefix required at the start of every [`FrameType::Hello`] payload.
pub const HELLO_MAGIC: &[u8; 4] = b"TPV1";

/// Wire frame type byte (`bytes[4]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum FrameType {
    /// Connection handshake carrying `TPV1` followed by UTF-8 JSON.
    Hello = 0x01,
    /// Host-to-plugin request carrying UTF-8 JSON.
    Req = 0x02,
    /// Plugin-to-host response carrying UTF-8 JSON.
    Resp = 0x03,
    /// Plugin-to-host error carrying UTF-8 JSON.
    Err = 0x04,
    /// Stream body bytes (`<= 16_384` bytes).
    Data = 0x05,
    /// Stream flow-control credit increment (4-byte LE `u32`, `> 0`).
    Window = 0x06,
    /// Stream cancellation (empty payload).
    Cancel = 0x07,
    /// Keepalive request (8-byte LE `u64` nonce).
    Ping = 0x08,
    /// Keepalive response (8-byte LE `u64` nonce).
    Pong = 0x09,
    /// Graceful drain notification (optional UTF-8 JSON `{"reason":"..."}`).
    GoAway = 0x0A,
    /// Plugin-to-host credential rotation notice (UTF-8 JSON).
    CredentialsUpdated = 0x0B,
}

impl FrameType {
    /// Convert a raw wire byte into a [`FrameType`].
    ///
    /// # Errors
    /// Returns [`FrameError::UnknownFrameType`] if `byte` is not assigned.
    pub const fn from_byte(byte: u8) -> Result<Self, FrameError> {
        match byte {
            0x01 => Ok(Self::Hello),
            0x02 => Ok(Self::Req),
            0x03 => Ok(Self::Resp),
            0x04 => Ok(Self::Err),
            0x05 => Ok(Self::Data),
            0x06 => Ok(Self::Window),
            0x07 => Ok(Self::Cancel),
            0x08 => Ok(Self::Ping),
            0x09 => Ok(Self::Pong),
            0x0A => Ok(Self::GoAway),
            0x0B => Ok(Self::CredentialsUpdated),
            other => Err(FrameError::UnknownFrameType(other)),
        }
    }

    /// Encode this frame type into its wire byte.
    pub const fn as_byte(self) -> u8 {
        self as u8
    }

    /// Maximum permitted payload length in bytes for this frame type.
    pub const fn max_payload_len(self) -> u32 {
        match self {
            Self::Data => MAX_DATA_FRAME,
            Self::Hello
            | Self::Req
            | Self::Resp
            | Self::Err
            | Self::Window
            | Self::Cancel
            | Self::Ping
            | Self::Pong
            | Self::GoAway
            | Self::CredentialsUpdated => MAX_CONTROL_FRAME,
        }
    }

    /// Returns `true` for control frames that dequeue ahead of `Data` frames.
    pub const fn is_control(self) -> bool {
        !matches!(self, Self::Data)
    }
}

/// Decoded 12-byte `timbre-provider-v1` frame header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameHeader {
    /// Payload byte length.
    pub len: u32,
    /// Frame type tag.
    pub frame_type: FrameType,
    /// Bitflags (`0` or [`FLAG_END`]).
    pub flags: u8,
    /// Stream identifier (`0` for connection-level frames).
    pub stream_id: u32,
}

impl FrameHeader {
    /// Encode this header into its exact 12-byte little-endian wire layout.
    ///
    /// # Errors
    /// Returns [`FrameError`] if `flags` has unknown bits or `len` exceeds the
    /// frame type's maximum payload size.
    pub fn encode(self) -> Result<[u8; HEADER_LEN], FrameError> {
        if self.flags & !FLAG_END != 0 {
            return Err(FrameError::InvalidFlags(self.flags));
        }
        let max = self.frame_type.max_payload_len();
        if self.len > max {
            return Err(FrameError::PayloadTooLarge {
                frame_type: self.frame_type,
                len: self.len,
                max,
            });
        }
        let [l0, l1, l2, l3] = self.len.to_le_bytes();
        let [s0, s1, s2, s3] = self.stream_id.to_le_bytes();
        Ok([
            l0,
            l1,
            l2,
            l3,
            self.frame_type.as_byte(),
            self.flags,
            0,
            0,
            s0,
            s1,
            s2,
            s3,
        ])
    }

    /// Decode and validate a 12-byte little-endian wire header.
    ///
    /// # Errors
    /// Returns [`FrameError`] on unknown frame type, invalid flags, non-zero
    /// reserved bytes, or oversized payload length.
    pub fn decode(raw: [u8; HEADER_LEN]) -> Result<Self, FrameError> {
        let [l0, l1, l2, l3, kind, flags, r0, r1, s0, s1, s2, s3] = raw;
        let len = u32::from_le_bytes([l0, l1, l2, l3]);
        let frame_type = FrameType::from_byte(kind)?;
        if flags & !FLAG_END != 0 {
            return Err(FrameError::InvalidFlags(flags));
        }
        let reserved = u16::from_le_bytes([r0, r1]);
        if reserved != 0 {
            return Err(FrameError::NonZeroReserved(reserved));
        }
        let max = frame_type.max_payload_len();
        if len > max {
            return Err(FrameError::PayloadTooLarge {
                frame_type,
                len,
                max,
            });
        }
        let stream_id = u32::from_le_bytes([s0, s1, s2, s3]);
        Ok(Self {
            len,
            frame_type,
            flags,
            stream_id,
        })
    }

    /// Returns `true` when [`FLAG_END`] is set.
    pub const fn is_end(self) -> bool {
        (self.flags & FLAG_END) != 0
    }
}

/// Complete validated `timbre-provider-v1` wire frame.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    /// Decoded frame header.
    pub header: FrameHeader,
    /// Frame payload bytes (`payload.len() == header.len`).
    pub payload: Vec<u8>,
}

impl Frame {
    /// Construct a validated [`Frame`].
    ///
    /// # Errors
    /// Returns [`FrameError`] if `flags` is invalid or `payload` exceeds the
    /// maximum size for `frame_type`.
    pub fn new(
        frame_type: FrameType,
        flags: u8,
        stream_id: u32,
        payload: Vec<u8>,
    ) -> Result<Self, FrameError> {
        if flags & !FLAG_END != 0 {
            return Err(FrameError::InvalidFlags(flags));
        }
        let max = frame_type.max_payload_len();
        let len = u32::try_from(payload.len()).map_err(|_| FrameError::PayloadTooLarge {
            frame_type,
            len: u32::MAX,
            max,
        })?;
        if len > max {
            return Err(FrameError::PayloadTooLarge {
                frame_type,
                len,
                max,
            });
        }
        Ok(Self {
            header: FrameHeader {
                len,
                frame_type,
                flags,
                stream_id,
            },
            payload,
        })
    }

    /// Construct a `Hello` frame (`stream_id = 0`) prefixed with [`HELLO_MAGIC`].
    ///
    /// # Errors
    /// Returns [`FrameError`] if the combined payload exceeds [`MAX_CONTROL_FRAME`].
    pub fn hello(json_bytes: &[u8]) -> Result<Self, FrameError> {
        let mut payload = Vec::with_capacity(HELLO_MAGIC.len().saturating_add(json_bytes.len()));
        payload.extend_from_slice(HELLO_MAGIC);
        payload.extend_from_slice(json_bytes);
        Self::new(FrameType::Hello, 0, 0, payload)
    }

    /// Construct a `Req` frame (`flags = FLAG_END`).
    ///
    /// # Errors
    /// Returns [`FrameError`] if `json_bytes` exceeds [`MAX_CONTROL_FRAME`].
    pub fn req(stream_id: u32, json_bytes: Vec<u8>) -> Result<Self, FrameError> {
        Self::new(FrameType::Req, FLAG_END, stream_id, json_bytes)
    }

    /// Construct a `Resp` frame.
    ///
    /// # Errors
    /// Returns [`FrameError`] if `flags` is invalid or `json_bytes` exceeds [`MAX_CONTROL_FRAME`].
    pub fn resp(stream_id: u32, flags: u8, json_bytes: Vec<u8>) -> Result<Self, FrameError> {
        Self::new(FrameType::Resp, flags, stream_id, json_bytes)
    }

    /// Construct a terminal `Err` frame (`flags = FLAG_END`).
    ///
    /// # Errors
    /// Returns [`FrameError`] if `json_bytes` exceeds [`MAX_CONTROL_FRAME`].
    pub fn err(stream_id: u32, json_bytes: Vec<u8>) -> Result<Self, FrameError> {
        Self::new(FrameType::Err, FLAG_END, stream_id, json_bytes)
    }

    /// Construct a `Data` frame (`<= MAX_DATA_FRAME` bytes).
    ///
    /// # Errors
    /// Returns [`FrameError`] if `flags` is invalid or `bytes` exceeds [`MAX_DATA_FRAME`].
    pub fn data(stream_id: u32, flags: u8, bytes: Vec<u8>) -> Result<Self, FrameError> {
        Self::new(FrameType::Data, flags, stream_id, bytes)
    }

    /// Construct a `Window` credit increment frame (`increment > 0`).
    ///
    /// # Errors
    /// Returns [`FrameError::InvalidPayload`] if `increment == 0`.
    pub fn window(stream_id: u32, increment: u32) -> Result<Self, FrameError> {
        if increment == 0 {
            return Err(FrameError::InvalidPayload(
                "window increment must be greater than zero",
            ));
        }
        Self::new(
            FrameType::Window,
            0,
            stream_id,
            increment.to_le_bytes().to_vec(),
        )
    }

    /// Construct a `Cancel` frame (empty payload).
    pub fn cancel(stream_id: u32) -> Self {
        Self {
            header: FrameHeader {
                len: 0,
                frame_type: FrameType::Cancel,
                flags: 0,
                stream_id,
            },
            payload: Vec::new(),
        }
    }

    /// Construct a connection-level `Ping` frame (`stream_id = 0`).
    pub fn ping(nonce: u64) -> Self {
        Self {
            header: FrameHeader {
                len: 8,
                frame_type: FrameType::Ping,
                flags: 0,
                stream_id: 0,
            },
            payload: nonce.to_le_bytes().to_vec(),
        }
    }

    /// Construct a connection-level `Pong` frame (`stream_id = 0`).
    pub fn pong(nonce: u64) -> Self {
        Self {
            header: FrameHeader {
                len: 8,
                frame_type: FrameType::Pong,
                flags: 0,
                stream_id: 0,
            },
            payload: nonce.to_le_bytes().to_vec(),
        }
    }

    /// Construct a connection-level `GoAway` frame (`stream_id = 0`).
    ///
    /// # Errors
    /// Returns [`FrameError`] if `payload` exceeds [`MAX_CONTROL_FRAME`].
    pub fn go_away(payload: Vec<u8>) -> Result<Self, FrameError> {
        Self::new(FrameType::GoAway, 0, 0, payload)
    }

    /// Construct a plugin-initiated `CredentialsUpdated` frame (`even non-zero stream_id`,
    /// `flags = FLAG_END`).
    ///
    /// # Errors
    /// Returns [`FrameError`] if `stream_id` is not an even non-zero integer or
    /// `json_bytes` exceeds [`MAX_CONTROL_FRAME`].
    pub fn credentials_updated(stream_id: u32, json_bytes: Vec<u8>) -> Result<Self, FrameError> {
        if stream_id == 0 || !stream_id.is_multiple_of(2) {
            return Err(FrameError::InvalidPayload(
                "credentials_updated must use an even non-zero stream_id",
            ));
        }
        Self::new(
            FrameType::CredentialsUpdated,
            FLAG_END,
            stream_id,
            json_bytes,
        )
    }
}

#[cfg(test)]
#[path = "frame_tests.rs"]
mod tests;
