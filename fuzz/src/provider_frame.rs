//! Contract fuzz target for the `timbre-provider-v1` 12-byte frame codec and
//! control payload parsers.

use timbre_edge_plugin::fuzzing::{
    FrameType, HEADER_LEN, MAX_CONTROL_FRAME, MAX_DATA_FRAME, decode_raw_frame, encode_frame,
    parse_err_envelope, parse_host_hello, parse_plugin_hello,
};

/// Exercise the shipped `timbre-provider-v1` frame decoder and assert wire
/// round-trip and length-cap invariants.
///
/// # Panics
/// Panics if a successfully decoded frame fails to re-encode identically or
/// violates documented payload-length or header-flag caps.
pub fn provider_frame(data: &[u8]) {
    if let Ok(frame) = decode_raw_frame(data) {
        let max = if frame.frame_type == FrameType::Data {
            MAX_DATA_FRAME as usize
        } else {
            MAX_CONTROL_FRAME as usize
        };
        assert!(
            frame.payload.len() <= max,
            "decoded frame payload {} exceeded cap {max}",
            frame.payload.len()
        );
        assert!(
            frame.flags & !0x01 == 0,
            "decoded frame kept reserved flag bits: {:#04x}",
            frame.flags
        );

        let reencoded = encode_frame(&frame).expect("decoded frame must re-encode");
        assert_eq!(
            reencoded.len(),
            HEADER_LEN + frame.payload.len(),
            "encoded byte length must match header + payload"
        );
        assert_eq!(
            reencoded.as_slice(),
            data,
            "valid wire frame must round-trip byte-for-byte"
        );

        match frame.frame_type {
            FrameType::Hello => {
                let _ = parse_host_hello(&frame.payload);
                let _ = parse_plugin_hello(&frame.payload);
            }
            FrameType::Err => {
                let _ = parse_err_envelope(&frame.payload);
            }
            _ => {}
        }
    }
}
