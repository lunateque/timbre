//! Synchronous header/frame encoding, decoding, and payload validation.

use super::{FLAG_END, Frame, FrameHeader, FrameType, HEADER_LEN, HELLO_MAGIC};
use crate::failures::{PluginFailure, ProtocolViolation};
use crate::protocol::{CredentialsUpdate, GoAwayPayload};
use bytes::BufMut as _;
use timbre_kernel::Fallible;

/// Validate and decode a 12-byte little-endian frame header before allocating
/// any payload buffer.
///
/// # Errors
/// Returns `plugin.protocol_error` on any invalid header field or size cap violation.
pub fn decode_header(header: [u8; HEADER_LEN]) -> Fallible<FrameHeader> {
    decode_header_typed(header).map_err(PluginFailure::protocol)
}

pub(crate) fn decode_header_typed(
    header: [u8; HEADER_LEN],
) -> Result<FrameHeader, ProtocolViolation> {
    let [b0, b1, b2, b3, ty, flags, r0, r1, s0, s1, s2, s3] = header;
    let len = u32::from_le_bytes([b0, b1, b2, b3]);
    let frame_type = FrameType::from_byte(ty).ok_or(ProtocolViolation::UnknownFrameType(ty))?;
    if flags & !FLAG_END != 0 {
        return Err(ProtocolViolation::InvalidFlags(flags));
    }
    let reserved = u16::from_le_bytes([r0, r1]);
    if reserved != 0 {
        return Err(ProtocolViolation::NonZeroReserved(reserved));
    }
    let stream_id = u32::from_le_bytes([s0, s1, s2, s3]);
    let max = frame_type.max_payload_len();
    if len > max {
        return Err(ProtocolViolation::FrameTooLarge {
            frame_type: ty,
            len,
            max,
        });
    }
    if !frame_type.is_valid_stream_id(stream_id) {
        return Err(ProtocolViolation::InvalidStreamId {
            frame_type: ty,
            stream_id,
        });
    }
    Ok(FrameHeader {
        len,
        frame_type,
        flags,
        stream_id,
    })
}

/// Decode and validate a complete frame from its 12-byte header and payload bytes.
///
/// # Errors
/// Returns `plugin.protocol_error` on any wire constraint or payload validation failure.
pub fn decode_frame(header: [u8; HEADER_LEN], payload: Vec<u8>) -> Fallible<Frame> {
    decode_frame_typed(header, payload).map_err(PluginFailure::protocol)
}

pub(crate) fn decode_frame_typed(
    header: [u8; HEADER_LEN],
    payload: Vec<u8>,
) -> Result<Frame, ProtocolViolation> {
    let hdr = decode_header_typed(header)?;
    let expected = usize::try_from(hdr.len).map_err(|_| ProtocolViolation::MalformedPayload)?;
    if payload.len() != expected {
        return Err(ProtocolViolation::InvalidPayloadLength {
            frame_type: hdr.frame_type.as_byte(),
            expected,
            actual: payload.len(),
        });
    }
    validate_payload(hdr.frame_type, &payload)?;
    Ok(Frame {
        frame_type: hdr.frame_type,
        flags: hdr.flags,
        stream_id: hdr.stream_id,
        payload,
    })
}

/// Validate and serialize a [`Frame`] into its 12-byte LE header + payload wire bytes.
///
/// # Errors
/// Returns `plugin.protocol_error` if any header or payload constraint is violated.
pub fn encode_frame(frame: &Frame) -> Fallible<Vec<u8>> {
    if frame.flags & !FLAG_END != 0 {
        return Err(PluginFailure::protocol(ProtocolViolation::InvalidFlags(
            frame.flags,
        )));
    }
    let max = frame.frame_type.max_payload_len();
    let len = u32::try_from(frame.payload.len()).map_err(|_| {
        PluginFailure::protocol(ProtocolViolation::FrameTooLarge {
            frame_type: frame.frame_type.as_byte(),
            len: u32::MAX,
            max,
        })
    })?;
    if len > max {
        return Err(PluginFailure::protocol(ProtocolViolation::FrameTooLarge {
            frame_type: frame.frame_type.as_byte(),
            len,
            max,
        }));
    }
    if !frame.frame_type.is_valid_stream_id(frame.stream_id) {
        return Err(PluginFailure::protocol(
            ProtocolViolation::InvalidStreamId {
                frame_type: frame.frame_type.as_byte(),
                stream_id: frame.stream_id,
            },
        ));
    }
    validate_payload(frame.frame_type, &frame.payload).map_err(PluginFailure::protocol)?;

    let mut buf = Vec::with_capacity(HEADER_LEN + frame.payload.len());
    buf.put_u32_le(len);
    buf.put_u8(frame.frame_type.as_byte());
    buf.put_u8(frame.flags);
    buf.put_u16_le(0);
    buf.put_u32_le(frame.stream_id);
    buf.put_slice(&frame.payload);
    Ok(buf)
}

pub(super) fn validate_payload(
    frame_type: FrameType,
    payload: &[u8],
) -> Result<(), ProtocolViolation> {
    match frame_type {
        FrameType::Hello => {
            let json = payload
                .strip_prefix(HELLO_MAGIC)
                .ok_or(ProtocolViolation::BadHelloMagic)?;
            let val: serde_json::Value =
                serde_json::from_slice(json).map_err(|_| ProtocolViolation::MalformedPayload)?;
            if !val.is_object() {
                return Err(ProtocolViolation::MalformedPayload);
            }
            Ok(())
        }
        FrameType::Req | FrameType::Resp | FrameType::Err => {
            let _val: serde_json::Value =
                serde_json::from_slice(payload).map_err(|_| ProtocolViolation::MalformedPayload)?;
            Ok(())
        }
        FrameType::Data => Ok(()),
        FrameType::Window => decode_window_payload(payload).map(|_| ()),
        FrameType::Cancel => {
            if payload.is_empty() {
                Ok(())
            } else {
                Err(ProtocolViolation::InvalidPayloadLength {
                    frame_type: FrameType::Cancel.as_byte(),
                    expected: 0,
                    actual: payload.len(),
                })
            }
        }
        FrameType::Ping | FrameType::Pong => decode_nonce_payload(frame_type, payload).map(|_| ()),
        FrameType::GoAway => {
            if payload.is_empty() {
                return Ok(());
            }
            let _parsed: GoAwayPayload =
                serde_json::from_slice(payload).map_err(|_| ProtocolViolation::MalformedPayload)?;
            Ok(())
        }
        FrameType::CredentialsUpdated => {
            CredentialsUpdate::decode(payload).map_err(|_| ProtocolViolation::MalformedPayload)?;
            Ok(())
        }
    }
}

pub(super) fn decode_window_payload(payload: &[u8]) -> Result<u32, ProtocolViolation> {
    let bytes: [u8; 4] =
        payload
            .try_into()
            .map_err(|_| ProtocolViolation::InvalidPayloadLength {
                frame_type: FrameType::Window.as_byte(),
                expected: 4,
                actual: payload.len(),
            })?;
    let inc = u32::from_le_bytes(bytes);
    if inc == 0 {
        return Err(ProtocolViolation::ZeroWindowIncrement);
    }
    Ok(inc)
}

pub(super) fn decode_nonce_payload(
    frame_type: FrameType,
    payload: &[u8],
) -> Result<u64, ProtocolViolation> {
    let bytes: [u8; 8] =
        payload
            .try_into()
            .map_err(|_| ProtocolViolation::InvalidPayloadLength {
                frame_type: frame_type.as_byte(),
                expected: 8,
                actual: payload.len(),
            })?;
    Ok(u64::from_le_bytes(bytes))
}
