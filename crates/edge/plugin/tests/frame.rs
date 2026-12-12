//! Golden byte-level wire tests and fail-fast rejection tests for
//! `timbre-provider-v1` framing.

use timbre_edge_plugin::failures::PROTOCOL_ERROR;
use timbre_edge_plugin::frame::{
    FLAG_END, Frame, HEADER_LEN, MAX_CONTROL_FRAME, MAX_DATA_FRAME, decode_frame, decode_header,
    encode_frame, read_frame, write_frame,
};
use timbre_edge_plugin::protocol::{
    CredentialsUpdate, HostHello, PluginCapability, PluginHello, WireAuthKind, WireDelivery,
};
use timbre_edge_plugin::rpc::{ErrEnvelope, PluginAccount, ReqEnvelope};
use timbre_kernel::Secret;
use timbre_kernel::entity::Delivery;
use timbre_kernel::providers::ProviderAuthKind;

fn make_header(len: u32, ty: u8, flags: u8, reserved: u16, stream_id: u32) -> [u8; HEADER_LEN] {
    let mut hdr = [0u8; HEADER_LEN];
    hdr[0..4].copy_from_slice(&len.to_le_bytes());
    hdr[4] = ty;
    hdr[5] = flags;
    hdr[6..8].copy_from_slice(&reserved.to_le_bytes());
    hdr[8..12].copy_from_slice(&stream_id.to_le_bytes());
    hdr
}

#[test]
fn golden_host_hello_frame_matches_exact_wire_bytes() {
    let frame = Frame::hello_host(&HostHello::default()).unwrap();
    let wire = encode_frame(&frame).unwrap();

    let expected_payload = br#"TPV1{"protocol":1,"max_data_frame":16384,"initial_window":262144}"#;
    let mut expected = Vec::new();
    expected.extend_from_slice(&u32::try_from(expected_payload.len()).unwrap().to_le_bytes());
    expected.push(0x01); // FrameType::Hello
    expected.push(0x00); // flags
    expected.extend_from_slice(&0u16.to_le_bytes()); // reserved
    expected.extend_from_slice(&0u32.to_le_bytes()); // stream_id = 0
    expected.extend_from_slice(expected_payload);

    assert_eq!(wire, expected);

    let header: [u8; 12] = wire[..12].try_into().unwrap();
    let decoded = decode_frame(header, wire[12..].to_vec()).unwrap();
    assert_eq!(decoded, frame);
    let parsed = HostHello::decode(&decoded.payload).unwrap();
    assert_eq!(parsed, HostHello::default());
}

#[test]
fn golden_plugin_hello_decodes_into_kernel_provider_descriptor() {
    let payload = br#"TPV1{"protocol":1,"provider_id":"alpha","display_name":"Fixture Alpha","plugin_version":"1.2.3","auth_kind":"oauth_pkce","deliveries":["bytes","timed"],"capabilities":["search","fetch","collections","locate"],"fetch_hosts":["cdn.fixture.invalid"]}"#;
    let hdr = make_header(u32::try_from(payload.len()).unwrap(), 0x01, 0x00, 0, 0);
    let frame = decode_frame(hdr, payload.to_vec()).unwrap();
    let hello = PluginHello::decode(&frame.payload).unwrap();
    let desc = hello.to_descriptor().unwrap();

    assert_eq!(desc.id.as_str(), "alpha");
    assert_eq!(desc.display_name, "Fixture Alpha");
    assert_eq!(desc.version, "1.2.3");
    assert_eq!(desc.auth_kind, ProviderAuthKind::OAuthPkce);
    assert_eq!(desc.deliveries, vec![Delivery::Bytes, Delivery::Timed]);
    assert!(desc.supports_search);
    assert!(desc.supports_collections);
    assert_eq!(hello.fetch_hosts, vec!["cdn.fixture.invalid"]);
}

#[test]
fn golden_all_control_and_data_frames_round_trip() {
    let ping = Frame::ping(0x0102_0304_0506_0708);
    let ping_wire = encode_frame(&ping).unwrap();
    assert_eq!(
        ping_wire,
        vec![
            0x08, 0x00, 0x00, 0x00, // len = 8
            0x08, // Ping
            0x00, // flags
            0x00, 0x00, // reserved
            0x00, 0x00, 0x00, 0x00, // stream_id = 0
            0x08, 0x07, 0x06, 0x05, 0x04, 0x03, 0x02, 0x01, // nonce LE
        ]
    );
    assert_eq!(ping.ping_nonce().unwrap(), 0x0102_0304_0506_0708);

    let reply_frame = Frame::pong(0x0102_0304_0506_0708);
    let reply_wire = encode_frame(&reply_frame).unwrap();
    assert_eq!(reply_wire[4], 0x09);

    let window = Frame::window(5, 65_536);
    let window_wire = encode_frame(&window).unwrap();
    assert_eq!(
        window_wire,
        vec![
            0x04, 0x00, 0x00, 0x00, // len = 4
            0x06, // Window
            0x00, // flags
            0x00, 0x00, // reserved
            0x05, 0x00, 0x00, 0x00, // stream_id = 5
            0x00, 0x00, 0x01, 0x00, // 65_536 LE
        ]
    );
    assert_eq!(window.window_increment().unwrap(), 65_536);

    let cancel = Frame::cancel(7);
    let cancel_wire = encode_frame(&cancel).unwrap();
    assert_eq!(cancel_wire, vec![0, 0, 0, 0, 0x07, 0, 0, 0, 7, 0, 0, 0]);

    let goaway_empty = Frame::goaway(None).unwrap();
    assert_eq!(goaway_empty.goaway_reason().unwrap(), None);
    let goaway_reason = Frame::goaway(Some("draining")).unwrap();
    assert_eq!(
        goaway_reason.goaway_reason().unwrap().as_deref(),
        Some("draining")
    );

    let data = Frame::data(9, vec![0xAB; MAX_DATA_FRAME as usize], true);
    let data_wire = encode_frame(&data).unwrap();
    assert_eq!(data_wire.len(), HEADER_LEN + MAX_DATA_FRAME as usize);
    assert_eq!(data_wire[4], 0x05);
    assert_eq!(data_wire[5], FLAG_END);

    let cred = CredentialsUpdate {
        account: "alice".to_owned(),
        generation: 42,
        credential: Secret::new("top-secret-oauth-refresh".to_owned()),
    };
    let cred_debug = format!("{cred:?}");
    assert!(!cred_debug.contains("top-secret-oauth-refresh"));
    assert!(cred_debug.contains("***"));
    let cred_frame = Frame::credentials_updated(2, &cred).unwrap();
    let cred_wire = encode_frame(&cred_frame).unwrap();
    let hdr: [u8; 12] = cred_wire[..12].try_into().unwrap();
    let decoded = decode_frame(hdr, cred_wire[12..].to_vec()).unwrap();
    let parsed = CredentialsUpdate::decode(&decoded.payload).unwrap();
    assert_eq!(parsed.account, "alice");
    assert_eq!(parsed.generation, 42);
    assert_eq!(parsed.credential.expose(), "top-secret-oauth-refresh");
}

#[test]
fn fail_fast_rejects_malformed_headers_and_payloads() {
    // Non-zero reserved field.
    let err = decode_header(make_header(0, 0x07, 0, 1, 1)).unwrap_err();
    assert_eq!(err.code(), PROTOCOL_ERROR);

    // Unknown frame types.
    for bad_ty in [0x00, 0x0C, 0xFF] {
        let err = decode_header(make_header(0, bad_ty, 0, 0, 0)).unwrap_err();
        assert_eq!(err.code(), PROTOCOL_ERROR);
    }

    // Invalid flag bits (only FLAG_END = 0x01 is legal).
    for bad_flag in [0x02, 0x03, 0x80, 0xFF] {
        let err = decode_header(make_header(0, 0x05, bad_flag, 0, 1)).unwrap_err();
        assert_eq!(err.code(), PROTOCOL_ERROR);
    }

    // Oversize DATA (> 16 KiB) rejected on header alone before payload allocation.
    let err = decode_header(make_header(MAX_DATA_FRAME + 1, 0x05, 0, 0, 1)).unwrap_err();
    assert_eq!(err.code(), PROTOCOL_ERROR);

    // Oversize control frame (> 1 MiB) rejected on header alone.
    let err = decode_header(make_header(MAX_CONTROL_FRAME + 1, 0x02, 0, 0, 1)).unwrap_err();
    assert_eq!(err.code(), PROTOCOL_ERROR);

    // Stream ID parity violations.
    assert_eq!(
        decode_header(make_header(8, 0x08, 0, 0, 1))
            .unwrap_err()
            .code(),
        PROTOCOL_ERROR
    );
    assert_eq!(
        decode_header(make_header(0, 0x05, 0, 0, 0))
            .unwrap_err()
            .code(),
        PROTOCOL_ERROR
    );
    assert_eq!(
        decode_header(make_header(0, 0x05, 0, 0, 2))
            .unwrap_err()
            .code(),
        PROTOCOL_ERROR
    );
    assert_eq!(
        decode_header(make_header(10, 0x0B, 0, 0, 1))
            .unwrap_err()
            .code(),
        PROTOCOL_ERROR
    );
    assert_eq!(
        decode_header(make_header(10, 0x0B, 0, 0, 0))
            .unwrap_err()
            .code(),
        PROTOCOL_ERROR
    );

    // Bad TPV1 magic on HELLO.
    let bad_hello = br#"TPV2{"protocol":1}"#;
    let err = decode_frame(
        make_header(u32::try_from(bad_hello.len()).unwrap(), 0x01, 0, 0, 0),
        bad_hello.to_vec(),
    )
    .unwrap_err();
    assert_eq!(err.code(), PROTOCOL_ERROR);

    // Zero WINDOW increment and wrong WINDOW size.
    let err = decode_frame(make_header(4, 0x06, 0, 0, 1), 0u32.to_le_bytes().to_vec()).unwrap_err();
    assert_eq!(err.code(), PROTOCOL_ERROR);
    let err = decode_frame(make_header(3, 0x06, 0, 0, 1), vec![1, 2, 3]).unwrap_err();
    assert_eq!(err.code(), PROTOCOL_ERROR);

    // Non-empty CANCEL payload.
    let err = decode_frame(make_header(1, 0x07, 0, 0, 1), vec![0x00]).unwrap_err();
    assert_eq!(err.code(), PROTOCOL_ERROR);

    // Wrong PING / PONG length.
    let err = decode_frame(make_header(7, 0x08, 0, 0, 0), vec![0; 7]).unwrap_err();
    assert_eq!(err.code(), PROTOCOL_ERROR);

    // Reserved ProviderId in PluginHello.
    let bad_provider = PluginHello {
        protocol: 1,
        provider_id: "local".to_owned(),
        display_name: "Local".to_owned(),
        plugin_version: "1.0.0".to_owned(),
        auth_kind: WireAuthKind::None,
        deliveries: vec![WireDelivery::Bytes],
        capabilities: vec![PluginCapability::Search],
        fetch_hosts: vec![],
        account_optional: false,
        config_fields: Vec::new(),
        auth_hints: Vec::new(),
    };
    assert_eq!(bad_provider.encode().unwrap_err().code(), PROTOCOL_ERROR);
}

#[test]
fn req_envelope_and_err_envelope_preserve_wire_format_and_redact_secrets() {
    let req = ReqEnvelope {
        op: "search".to_owned(),
        deadline_ms: 4_500,
        account: Some(PluginAccount {
            account: "bob".to_owned(),
            generation: 3,
            credential: Secret::new("secret-cookie-value".to_owned()),
        }),
        params: serde_json::json!({ "q": "boards of canada", "limit": 20 }),
    };
    assert!(!format!("{req:?}").contains("secret-cookie-value"));
    let encoded = req.encode().unwrap();
    let decoded = ReqEnvelope::decode(&encoded).unwrap();
    assert_eq!(decoded.op, "search");
    assert_eq!(decoded.deadline_ms, 4_500);
    assert_eq!(
        decoded.account.as_ref().unwrap().credential.expose(),
        "secret-cookie-value"
    );

    let err_env = ErrEnvelope {
        code: "not_found".to_owned(),
        message: "track deleted".to_owned(),
        status: 404,
        retryable: false,
    };
    let encoded_err = err_env.encode().unwrap();
    let decoded_err = ErrEnvelope::decode(&encoded_err).unwrap();
    assert_eq!(decoded_err, err_env);
}

#[tokio::test]
async fn async_read_and_write_frame_handle_eof_and_truncation() {
    let (mut tx, mut rx) = tokio::io::duplex(4_096);
    let f1 = Frame::ping(99);
    let f2 = Frame::data(1, b"hello world".to_vec(), true);
    write_frame(&mut tx, &f1).await.unwrap();
    write_frame(&mut tx, &f2).await.unwrap();
    drop(tx);

    assert_eq!(read_frame(&mut rx).await.unwrap(), Some(f1));
    assert_eq!(read_frame(&mut rx).await.unwrap(), Some(f2));
    assert_eq!(read_frame(&mut rx).await.unwrap(), None);

    // Truncated header before EOF produces IoError, not clean None.
    let (mut tx2, mut rx2) = tokio::io::duplex(64);
    tokio::io::AsyncWriteExt::write_all(&mut tx2, &[1, 2, 3, 4, 5])
        .await
        .unwrap();
    drop(tx2);
    let err = read_frame(&mut rx2).await.unwrap_err();
    assert_eq!(err.code(), timbre_edge_plugin::failures::IO_ERROR);
}

#[cfg(feature = "fuzzing")]
#[test]
fn fuzzing_decode_raw_frame_round_trips_valid_wire_bytes() {
    let orig = Frame::window(11, 131_072);
    let bytes = timbre_edge_plugin::fuzzing::encode_frame(&orig).unwrap();
    let parsed = timbre_edge_plugin::fuzzing::decode_raw_frame(&bytes).unwrap();
    assert_eq!(parsed, orig);
    assert_eq!(
        timbre_edge_plugin::fuzzing::encode_frame(&parsed).unwrap(),
        bytes
    );
    assert!(timbre_edge_plugin::fuzzing::decode_raw_frame(&[0; 11]).is_err());
}
