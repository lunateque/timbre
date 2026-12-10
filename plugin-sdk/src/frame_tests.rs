use super::*;
use std::io::{self, Cursor};

#[test]
fn golden_hello_frame_layout_matches_wire_spec() {
    let json = br#"{"protocol":1,"max_data_frame":16384,"initial_window":262144}"#;
    let frame = Frame::hello(json).unwrap();
    let encoded = frame.encode_to_vec().unwrap();

    // Exact 12-byte LE header: len = 4 + 61 = 65 (0x41), type = 0x01, flags = 0, reserved = 0, stream = 0.
    let expected_len = u32::try_from(4 + json.len()).unwrap();
    let mut expected = Vec::new();
    expected.extend_from_slice(&expected_len.to_le_bytes());
    expected.extend_from_slice(&[0x01, 0x00, 0x00, 0x00]);
    expected.extend_from_slice(&0_u32.to_le_bytes());
    expected.extend_from_slice(b"TPV1");
    expected.extend_from_slice(json);

    assert_eq!(encoded, expected);

    let mut cursor = Cursor::new(encoded);
    let decoded = read_frame(&mut cursor).unwrap().unwrap();
    assert_eq!(decoded, frame);
    assert_eq!(decoded.strip_hello_magic().unwrap(), json);
    assert!(read_frame(&mut cursor).unwrap().is_none());
}

#[test]
fn golden_control_and_data_frames_exact_bytes() {
    // Ping nonce 0x0102_0304_0506_0708 on stream 0.
    let ping = Frame::ping(0x0102_0304_0506_0708);
    assert_eq!(
        ping.encode_to_vec().unwrap(),
        [
            0x08, 0x00, 0x00, 0x00, // len = 8
            0x08, // Ping
            0x00, // flags
            0x00, 0x00, // reserved
            0x00, 0x00, 0x00, 0x00, // stream = 0
            0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, // nonce LE
        ]
    );
    assert_eq!(ping.decode_nonce().unwrap(), 0x0102_0304_0506_0708);

    // Window credit 65536 (0x0001_0000) on stream 3.
    let window = Frame::window(3, 65_536).unwrap();
    assert_eq!(
        window.encode_to_vec().unwrap(),
        [
            0x04, 0x00, 0x00, 0x00, // len = 4
            0x06, // Window
            0x00, // flags
            0x00, 0x00, // reserved
            0x03, 0x00, 0x00, 0x00, // stream = 3
            0x00, 0x00, 0x01, 0x00, // increment = 65536 LE
        ]
    );
    assert_eq!(window.decode_window().unwrap(), 65_536);

    // Cancel on stream 5.
    let cancel = Frame::cancel(5);
    assert_eq!(
        cancel.encode_to_vec().unwrap(),
        [
            0x00, 0x00, 0x00, 0x00, // len = 0
            0x07, // Cancel
            0x00, // flags
            0x00, 0x00, // reserved
            0x05, 0x00, 0x00, 0x00, // stream = 5
        ]
    );

    // Terminal Data frame on stream 7 with payload b"abc".
    let data = Frame::data(7, FLAG_END, b"abc".to_vec()).unwrap();
    assert_eq!(
        data.encode_to_vec().unwrap(),
        [
            0x03, 0x00, 0x00, 0x00, // len = 3
            0x05, // Data
            0x01, // FLAG_END
            0x00, 0x00, // reserved
            0x07, 0x00, 0x00, 0x00, // stream = 7
            b'a', b'b', b'c',
        ]
    );
    assert!(data.header.is_end());
}

#[test]
fn all_frame_type_discriminants_roundtrip() {
    let expected = [
        (0x01, FrameType::Hello),
        (0x02, FrameType::Req),
        (0x03, FrameType::Resp),
        (0x04, FrameType::Err),
        (0x05, FrameType::Data),
        (0x06, FrameType::Window),
        (0x07, FrameType::Cancel),
        (0x08, FrameType::Ping),
        (0x09, FrameType::Pong),
        (0x0A, FrameType::GoAway),
        (0x0B, FrameType::CredentialsUpdated),
    ];
    for (byte, kind) in expected {
        assert_eq!(FrameType::from_byte(byte).unwrap(), kind);
        assert_eq!(kind.as_byte(), byte);
    }
    assert!(matches!(
        FrameType::from_byte(0x00),
        Err(FrameError::UnknownFrameType(0x00))
    ));
    assert!(matches!(
        FrameType::from_byte(0x0C),
        Err(FrameError::UnknownFrameType(0x0C))
    ));
}

#[test]
fn header_rejects_invalid_flags_nonzero_reserved_and_oversize() {
    // Unknown flag bit 0x02.
    let bad_flags = [0, 0, 0, 0, 0x02, 0x02, 0, 0, 1, 0, 0, 0];
    assert!(matches!(
        FrameHeader::decode(bad_flags),
        Err(FrameError::InvalidFlags(0x02))
    ));

    // Non-zero reserved field.
    let bad_reserved = [0, 0, 0, 0, 0x02, 0x00, 0x01, 0x00, 1, 0, 0, 0];
    assert!(matches!(
        FrameHeader::decode(bad_reserved),
        Err(FrameError::NonZeroReserved(1))
    ));

    // Data frame over 16 KiB limit (16385).
    let mut big_data = [0_u8; 12];
    big_data[0..4].copy_from_slice(&(MAX_DATA_FRAME + 1).to_le_bytes());
    big_data[4] = FrameType::Data.as_byte();
    assert!(matches!(
        FrameHeader::decode(big_data),
        Err(FrameError::PayloadTooLarge {
            frame_type: FrameType::Data,
            len: 16_385,
            max: 16_384,
        })
    ));

    // Control frame over 1 MiB limit.
    let mut big_ctrl = [0_u8; 12];
    big_ctrl[0..4].copy_from_slice(&(MAX_CONTROL_FRAME + 1).to_le_bytes());
    big_ctrl[4] = FrameType::Resp.as_byte();
    assert!(matches!(
        FrameHeader::decode(big_ctrl),
        Err(FrameError::PayloadTooLarge {
            frame_type: FrameType::Resp,
            len: 1_048_577,
            max: 1_048_576,
        })
    ));
}

#[test]
fn window_zero_and_truncated_stream_are_rejected() {
    assert!(matches!(
        Frame::window(1, 0),
        Err(FrameError::InvalidPayload(_))
    ));

    let raw_zero_window = Frame::new(FrameType::Window, 0, 1, vec![0, 0, 0, 0]).unwrap();
    assert!(matches!(
        raw_zero_window.decode_window(),
        Err(FrameError::InvalidPayload(_))
    ));

    let mut truncated_header = Cursor::new(vec![1_u8, 2, 3]);
    assert!(matches!(
        read_frame(&mut truncated_header),
        Err(FrameError::Io(e)) if e.kind() == io::ErrorKind::UnexpectedEof
    ));

    let bad_magic = Frame::new(FrameType::Hello, 0, 0, b"NOPE{}".to_vec()).unwrap();
    assert!(matches!(
        bad_magic.strip_hello_magic(),
        Err(FrameError::InvalidHelloMagic)
    ));
}
