//! Frame stream I/O, payload decoders, and [`FrameError`].

use crate::frame::{Frame, FrameHeader, FrameType, HEADER_LEN, HELLO_MAGIC};
use std::fmt;
use std::io::{self, Read, Write};

impl Frame {
    /// Encode this frame into a contiguous wire buffer (`header || payload`).
    ///
    /// # Errors
    /// Returns [`FrameError`] if the header fails validation or does not match
    /// `payload.len()`.
    pub fn encode_to_vec(&self) -> Result<Vec<u8>, FrameError> {
        let mut buf = Vec::with_capacity(HEADER_LEN.saturating_add(self.payload.len()));
        self.encode_into(&mut buf)?;
        Ok(buf)
    }

    /// Append the encoded frame (`header || payload`) into `buf`.
    ///
    /// # Errors
    /// Returns [`FrameError`] if the header fails validation or does not match
    /// `payload.len()`.
    pub fn encode_into(&self, buf: &mut Vec<u8>) -> Result<(), FrameError> {
        let actual_len =
            u32::try_from(self.payload.len()).map_err(|_| FrameError::PayloadTooLarge {
                frame_type: self.header.frame_type,
                len: u32::MAX,
                max: self.header.frame_type.max_payload_len(),
            })?;
        if actual_len != self.header.len {
            return Err(FrameError::InvalidPayload(
                "frame header length does not match payload length",
            ));
        }
        let header_bytes = self.header.encode()?;
        buf.extend_from_slice(&header_bytes);
        buf.extend_from_slice(&self.payload);
        Ok(())
    }

    /// Decode a 4-byte LE `Window` increment, validating `len == 4` and `> 0`.
    ///
    /// # Errors
    /// Returns [`FrameError::InvalidPayload`] if malformed.
    pub fn decode_window(&self) -> Result<u32, FrameError> {
        let Ok(bytes) = <[u8; 4]>::try_from(self.payload.as_slice()) else {
            return Err(FrameError::InvalidPayload(
                "window frame must have a 4-byte payload",
            ));
        };
        let increment = u32::from_le_bytes(bytes);
        if increment == 0 {
            return Err(FrameError::InvalidPayload(
                "window increment must be greater than zero",
            ));
        }
        Ok(increment)
    }

    /// Decode an 8-byte LE `Ping` / `Pong` nonce.
    ///
    /// # Errors
    /// Returns [`FrameError::InvalidPayload`] if payload length is not 8 bytes.
    pub fn decode_nonce(&self) -> Result<u64, FrameError> {
        let Ok(bytes) = <[u8; 8]>::try_from(self.payload.as_slice()) else {
            return Err(FrameError::InvalidPayload(
                "ping/pong frame must have an 8-byte payload",
            ));
        };
        Ok(u64::from_le_bytes(bytes))
    }

    /// Validate and strip the 4-byte [`HELLO_MAGIC`] prefix from a `Hello` payload.
    ///
    /// # Errors
    /// Returns [`FrameError::InvalidHelloMagic`] if the payload does not start
    /// with `b"TPV1"`.
    pub fn strip_hello_magic(&self) -> Result<&[u8], FrameError> {
        self.payload
            .strip_prefix(HELLO_MAGIC)
            .ok_or(FrameError::InvalidHelloMagic)
    }
}

/// Errors encountered while encoding or decoding a `timbre-provider-v1` frame.
#[derive(Debug)]
pub enum FrameError {
    /// Underlying reader/writer I/O error.
    Io(io::Error),
    /// Unknown `FrameType` wire byte.
    UnknownFrameType(u8),
    /// Flags byte contained bits outside [`crate::frame::FLAG_END`].
    InvalidFlags(u8),
    /// Reserved 16-bit header field was non-zero.
    NonZeroReserved(u16),
    /// Frame payload exceeded the wire size limit for its type.
    PayloadTooLarge {
        /// Frame type being decoded or encoded.
        frame_type: FrameType,
        /// Declared or actual payload length.
        len: u32,
        /// Permitted maximum length for `frame_type`.
        max: u32,
    },
    /// `Hello` frame payload did not begin with `b"TPV1"`.
    InvalidHelloMagic,
    /// Frame payload violated type-specific length or value rules.
    InvalidPayload(&'static str),
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(err) => write!(f, "frame I/O error: {err}"),
            Self::UnknownFrameType(byte) => write!(f, "unknown frame type 0x{byte:02x}"),
            Self::InvalidFlags(flags) => write!(f, "invalid frame flags 0x{flags:02x}"),
            Self::NonZeroReserved(val) => write!(f, "non-zero reserved header field 0x{val:04x}"),
            Self::PayloadTooLarge {
                frame_type,
                len,
                max,
            } => write!(
                f,
                "{frame_type:?} frame payload length {len} exceeds maximum {max}"
            ),
            Self::InvalidHelloMagic => f.write_str("hello payload missing TPV1 magic prefix"),
            Self::InvalidPayload(msg) => f.write_str(msg),
        }
    }
}

impl std::error::Error for FrameError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(err) => Some(err),
            _ => None,
        }
    }
}

impl From<io::Error> for FrameError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Read the next complete [`Frame`] from `reader`.
///
/// Returns `Ok(None)` strictly on a clean EOF at the start of a frame header.
/// A truncated header or payload returns `Err(FrameError::Io(UnexpectedEof))`.
///
/// # Errors
/// Returns [`FrameError`] on I/O failure, unexpected EOF mid-frame, or header
/// validation failure.
pub fn read_frame<R: Read>(reader: &mut R) -> Result<Option<Frame>, FrameError> {
    let mut header_buf = [0_u8; HEADER_LEN];
    let mut read_so_far = 0;
    while read_so_far < HEADER_LEN {
        let Some(slice) = header_buf.get_mut(read_so_far..) else {
            break;
        };
        match reader.read(slice) {
            Ok(0) => {
                if read_so_far == 0 {
                    return Ok(None);
                }
                return Err(FrameError::Io(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated frame header",
                )));
            }
            Ok(n) => read_so_far += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(FrameError::Io(err)),
        }
    }
    let header = FrameHeader::decode(header_buf)?;
    let payload_len = usize::try_from(header.len).map_err(|_| FrameError::PayloadTooLarge {
        frame_type: header.frame_type,
        len: header.len,
        max: header.frame_type.max_payload_len(),
    })?;
    let mut payload = vec![0_u8; payload_len];
    if payload_len > 0 {
        reader.read_exact(&mut payload)?;
    }
    Ok(Some(Frame { header, payload }))
}

/// Write a validated [`Frame`] in a single contiguous buffer write and flush.
///
/// # Errors
/// Returns [`FrameError`] if frame encoding fails or writing to `writer` fails.
pub fn write_frame<W: Write>(writer: &mut W, frame: &Frame) -> Result<(), FrameError> {
    let bytes = frame.encode_to_vec()?;
    writer.write_all(&bytes)?;
    writer.flush()?;
    Ok(())
}
