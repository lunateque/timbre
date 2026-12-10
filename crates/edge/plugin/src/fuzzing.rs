//! Delegating entry points for `fuzz/` targets exercising `timbre-provider-v1`
//! framing and control payload parsers.

pub use crate::frame::{
    FLAG_END, Frame, FrameHeader, FrameType, HEADER_LEN, HELLO_MAGIC, MAX_CONTROL_FRAME,
    MAX_DATA_FRAME,
};
pub use crate::protocol::{CredentialsUpdate, GoAwayPayload, HostHello, PluginHello};
pub use crate::rpc::{ErrEnvelope, ReqEnvelope};

use crate::failures::{PluginFailure, ProtocolViolation};
use timbre_kernel::Fallible;

/// Decode and validate a 12-byte frame header.
///
/// # Errors
/// Returns `plugin.protocol_error` on any invalid header field or length cap.
pub fn decode_header(header: [u8; HEADER_LEN]) -> Fallible<FrameHeader> {
    crate::frame::decode_header(header)
}

/// Decode and validate a frame from its 12-byte header and payload buffer.
///
/// # Errors
/// Returns `plugin.protocol_error` on invalid header or payload bytes.
pub fn decode_frame(header: [u8; HEADER_LEN], payload: Vec<u8>) -> Fallible<Frame> {
    crate::frame::decode_frame(header, payload)
}

/// Decode a raw byte slice containing a 12-byte header followed by payload bytes.
///
/// # Errors
/// Returns `plugin.protocol_error` if shorter than 12 bytes or malformed.
pub fn decode_raw_frame(raw: &[u8]) -> Fallible<Frame> {
    let Some((head, body)) = raw.split_at_checked(HEADER_LEN) else {
        return Err(PluginFailure::protocol(
            ProtocolViolation::InvalidPayloadLength {
                frame_type: 0,
                expected: HEADER_LEN,
                actual: raw.len(),
            },
        ));
    };
    let header: [u8; HEADER_LEN] = head
        .try_into()
        .map_err(|_| PluginFailure::protocol(ProtocolViolation::MalformedPayload))?;
    crate::frame::decode_frame(header, body.to_vec())
}

/// Encode a validated [`Frame`] back to wire bytes.
///
/// # Errors
/// Returns `plugin.protocol_error` if the frame violates wire constraints.
pub fn encode_frame(frame: &Frame) -> Fallible<Vec<u8>> {
    crate::frame::encode_frame(frame)
}

/// Parse a `TPV1<json>` host `HELLO` payload.
///
/// # Errors
/// Returns `plugin.protocol_error` on missing magic or invalid fields.
pub fn parse_host_hello(payload: &[u8]) -> Fallible<HostHello> {
    HostHello::decode(payload)
}

/// Parse a `TPV1<json>` plugin `HELLO` payload and validate `ProviderId`.
///
/// # Errors
/// Returns `plugin.protocol_error` on missing magic, invalid JSON, or bad `provider_id`.
pub fn parse_plugin_hello(payload: &[u8]) -> Fallible<PluginHello> {
    PluginHello::decode(payload)
}

/// Parse a plugin `ERR` (`0x04`) JSON payload.
///
/// # Errors
/// Returns `plugin.protocol_error` on malformed JSON.
pub fn parse_err_envelope(payload: &[u8]) -> Fallible<ErrEnvelope> {
    ErrEnvelope::decode(payload)
}
