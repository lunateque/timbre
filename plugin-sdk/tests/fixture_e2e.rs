//! End-to-end integration tests driving the `provider-fixture` binary over OS pipes.

use serde_json::{Value, json};
use std::io::Read;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::time::{Duration, Instant};
use timbre_provider_sdk::{
    AccountContext, AuthKind, CredentialsUpdatedPayload, Delivery, FLAG_END, Frame, FrameType,
    HostHello, MAX_DATA_FRAME, PROTOCOL_VERSION, PluginError, PluginHello, Request, read_frame,
    write_frame,
};

struct FixtureHarness {
    child: Child,
    stdin: ChildStdin,
    stdout: ChildStdout,
    hello: PluginHello,
}

impl FixtureHarness {
    fn spawn(initial_window: u32) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_provider-fixture"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn provider-fixture");

        let mut stdin = child.stdin.take().expect("child stdin");
        let mut stdout = child.stdout.take().expect("child stdout");

        let host_hello = HostHello {
            protocol: PROTOCOL_VERSION,
            max_data_frame: MAX_DATA_FRAME,
            initial_window,
        };
        let hello_bytes = serde_json::to_vec(&host_hello).unwrap();
        write_frame(&mut stdin, &Frame::hello(&hello_bytes).unwrap()).unwrap();

        let plugin_frame = read_frame(&mut stdout).unwrap().expect("plugin HELLO");
        assert_eq!(plugin_frame.header.frame_type, FrameType::Hello);
        assert_eq!(plugin_frame.header.stream_id, 0);
        assert_eq!(plugin_frame.header.flags, 0);
        let json_slice = plugin_frame.strip_hello_magic().unwrap();
        let hello: PluginHello = serde_json::from_slice(json_slice).unwrap();

        Self {
            child,
            stdin,
            stdout,
            hello,
        }
    }

    fn send_req(
        &mut self,
        stream_id: u32,
        op: &str,
        params: Value,
        account: Option<AccountContext>,
    ) {
        let req = Request {
            op: op.to_owned(),
            deadline_ms: 10_000,
            account,
            params,
        };
        let bytes = serde_json::to_vec(&req).unwrap();
        write_frame(&mut self.stdin, &Frame::req(stream_id, bytes).unwrap()).unwrap();
    }

    fn recv_frame(&mut self) -> Option<Frame> {
        read_frame(&mut self.stdout).unwrap()
    }

    fn call_json(&mut self, stream_id: u32, op: &str, params: Value) -> Value {
        self.send_req(stream_id, op, params, None);
        let frame = self.recv_frame().expect("response frame");
        assert_eq!(frame.header.frame_type, FrameType::Resp);
        assert_eq!(frame.header.stream_id, stream_id);
        assert_eq!(frame.header.flags, FLAG_END);
        serde_json::from_slice(&frame.payload).unwrap()
    }
}

fn expected_pattern(pos: u64) -> u8 {
    let mixed = (pos ^ (pos >> 8) ^ (pos >> 16))
        .wrapping_mul(31)
        .wrapping_add(17);
    mixed.to_le_bytes()[0]
}

#[test]
fn stdout_redirection_and_core_ops() {
    let mut fx = FixtureHarness::spawn(262_144);
    assert_eq!(fx.hello.protocol, 1);
    assert_eq!(fx.hello.provider_id, "fixture");
    assert_eq!(fx.hello.display_name, "Fixture Provider");
    assert_eq!(fx.hello.auth_kind, AuthKind::OAuthPkce);
    assert_eq!(
        fx.hello.deliveries,
        vec![Delivery::Bytes, Delivery::Timed, Delivery::ClientDrm]
    );
    assert_eq!(
        fx.hello.capabilities,
        vec!["search", "fetch", "collections", "locate", "read", "timed"]
    );

    // search
    let search = fx.call_json(1, "search", json!({"query": "ambient"}));
    let ids: Vec<&str> = search["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        vec!["fixture~t1", "fixture~t2", "fixture~drm1", "fixture~al1"]
    );

    // fetch
    let fetched = fx.call_json(3, "fetch", json!({"refs": ["fixture~t1", "fixture~drm1"]}));
    let items = fetched["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[0]["art_key"], "cover_al1");
    assert_eq!(items[0]["isrc"], "USFXT2600001");
    assert_eq!(items[0]["duration_ms"], 180_000);
    assert_eq!(items[0]["delivery"], "bytes");
    assert_eq!(items[1]["delivery"], "client_drm");

    // collections & collection_items
    let cols = fx.call_json(5, "collections", json!({}));
    assert_eq!(cols["items"][0]["id"], "fixture~pl1");
    let col_items = fx.call_json(7, "collection_items", json!({"collection": "fixture~pl1"}));
    assert_eq!(col_items["items"].as_array().unwrap().len(), 3);

    // locate proxied + client_drm
    let loc_t1 = fx.call_json(9, "locate", json!({"native": "t1"}));
    assert_eq!(
        loc_t1,
        json!({
            "proxied": {
                "size": 655_360,
                "format": "ogg_vorbis_320",
                "mime": "audio/ogg",
                "container": "ogg",
                "codec": "vorbis"
            }
        })
    );
    let loc_drm = fx.call_json(11, "locate", json!({"native": "drm1"}));
    assert_eq!(
        loc_drm,
        json!({
            "client_drm": {
                "scheme": "apple_musickit",
                "storefront": "us",
                "catalog_id": "1440857781"
            }
        })
    );

    // Graceful GoAway + verify stray println! went strictly to stderr.
    write_frame(
        &mut fx.stdin,
        &Frame::go_away(br#"{"reason":"test_done"}"#.to_vec()).unwrap(),
    )
    .unwrap();
    drop(fx.stdin);
    let status = fx.child.wait().unwrap();
    assert!(status.success(), "expected clean exit, got {status}");

    let mut stderr_text = String::new();
    fx.child
        .stderr
        .take()
        .unwrap()
        .read_to_string(&mut stderr_text)
        .unwrap();
    assert!(
        stderr_text.contains("rogue stdout test"),
        "expected stray println! on stderr, got: {stderr_text:?}"
    );
}

#[test]
fn account_link_and_refresh_emits_credentials_updated() {
    let mut fx = FixtureHarness::spawn(262_144);
    let begin = fx.call_json(1, "account.begin_link", json!({"method": "oauth_pkce"}));
    assert_eq!(begin["kind"], "oauth_url");
    let completed = fx.call_json(
        3,
        "account.complete_link",
        json!({"method": "oauth_pkce", "secret": "auth-code-123"}),
    );
    assert_eq!(completed["account_id"], "fixture-acct-1");

    fx.send_req(
        5,
        "account.refresh",
        json!({}),
        Some(AccountContext {
            id: "fixture-acct-1".to_owned(),
            version: 5,
            credential: "old-cred".to_owned(),
        }),
    );
    let mut got_cred_update = None;
    let mut got_resp = None;
    for _ in 0..2 {
        let frame = fx.recv_frame().expect("refresh frame");
        match frame.header.frame_type {
            FrameType::CredentialsUpdated => {
                assert_eq!(frame.header.stream_id, 2);
                assert_eq!(frame.header.flags, FLAG_END);
                let payload: CredentialsUpdatedPayload =
                    serde_json::from_slice(&frame.payload).unwrap();
                // Host replies on the plugin-initiated even stream; plugin must accept cleanly.
                let ack = Frame::resp(2, FLAG_END, br#"{"accepted":true}"#.to_vec()).unwrap();
                write_frame(&mut fx.stdin, &ack).unwrap();
                got_cred_update = Some(payload);
            }
            FrameType::Resp => {
                assert_eq!(frame.header.stream_id, 5);
                assert_eq!(frame.header.flags, FLAG_END);
                got_resp = Some(serde_json::from_slice::<Value>(&frame.payload).unwrap());
            }
            other => panic!("unexpected frame {other:?}"),
        }
    }
    let cred = got_cred_update.expect("CredentialsUpdated frame");
    assert_eq!(cred.account, "fixture-acct-1");
    assert_eq!(cred.generation, 6);
    assert_eq!(cred.credential, "refreshed-cred-gen-6");
    assert_eq!(got_resp.unwrap()["generation"], 6);

    // Verify connection stays healthy after host ack on even stream 2.
    let ping_after = fx.call_json(7, "collections", json!({}));
    assert_eq!(ping_after["items"][0]["id"], "fixture~pl1");

    drop(fx.stdin);
    assert!(fx.child.wait().unwrap().success());
}

#[test]
fn read_window_flow_control_and_timed_streaming() {
    // Small 32 KiB initial window forces WINDOW credit replenishment during 80 KiB read.
    let mut fx = FixtureHarness::spawn(32_768);
    let offset = 1_000_u64;
    let total_len = 80_000_usize;
    fx.send_req(
        1,
        "read",
        json!({"native": "t1", "offset": offset, "len": total_len}),
        None,
    );

    let mut received = Vec::with_capacity(total_len);
    let mut ended = false;
    while !ended {
        let frame = fx.recv_frame().expect("read data frame");
        assert_eq!(frame.header.frame_type, FrameType::Data);
        assert_eq!(frame.header.stream_id, 1);
        assert!(frame.payload.len() <= usize::try_from(MAX_DATA_FRAME).unwrap());
        let chunk_len = u32::try_from(frame.payload.len()).unwrap();
        received.extend_from_slice(&frame.payload);
        if frame.header.is_end() {
            ended = true;
        } else if chunk_len > 0 {
            // Replenish window credit incrementally.
            write_frame(&mut fx.stdin, &Frame::window(1, chunk_len).unwrap()).unwrap();
        }
    }
    assert_eq!(received.len(), total_len);
    for (idx, &byte) in received.iter().enumerate() {
        assert_eq!(
            byte,
            expected_pattern(offset + idx as u64),
            "mismatch at {idx}"
        );
    }

    // Timed stream: initial Resp (flags = 0) + Data frames.
    fx.send_req(
        3,
        "timed",
        json!({"native": "t2", "offset_ms": 12_345, "len": 40_000}),
        None,
    );
    let meta_frame = fx.recv_frame().expect("timed initial resp");
    assert_eq!(meta_frame.header.frame_type, FrameType::Resp);
    assert_eq!(meta_frame.header.stream_id, 3);
    assert_eq!(meta_frame.header.flags, 0);
    let meta: Value = serde_json::from_slice(&meta_frame.payload).unwrap();
    assert_eq!(
        meta,
        json!({"container": "mp3", "codec": "mp3", "actual_start_ms": 12_000})
    );

    let mut timed_bytes = Vec::new();
    loop {
        let frame = fx.recv_frame().expect("timed data frame");
        assert_eq!(frame.header.frame_type, FrameType::Data);
        assert_eq!(frame.header.stream_id, 3);
        let chunk_len = u32::try_from(frame.payload.len()).unwrap();
        timed_bytes.extend_from_slice(&frame.payload);
        if frame.header.is_end() {
            break;
        }
        if chunk_len > 0 {
            write_frame(&mut fx.stdin, &Frame::window(3, chunk_len).unwrap()).unwrap();
        }
    }
    assert_eq!(timed_bytes.len(), 40_000);
    assert_eq!(timed_bytes[0], expected_pattern(12_000));

    drop(fx.stdin);
    assert!(fx.child.wait().unwrap().success());
}

#[test]
fn cancel_aborts_slow_ping_bypasses_stall_and_stdin_eof_exits_immediately() {
    let mut fx = FixtureHarness::spawn(262_144);

    // 1. CANCEL aborts "slow" quickly.
    fx.send_req(1, "search", json!({"query": "slow"}), None);
    std::thread::sleep(Duration::from_millis(60));
    let cancel_started = Instant::now();
    write_frame(&mut fx.stdin, &Frame::cancel(1)).unwrap();
    let err_frame = fx.recv_frame().expect("cancel err frame");
    assert_eq!(err_frame.header.frame_type, FrameType::Err);
    assert_eq!(err_frame.header.stream_id, 1);
    assert_eq!(err_frame.header.flags, FLAG_END);
    let err: PluginError = serde_json::from_slice(&err_frame.payload).unwrap();
    assert_eq!(err.code, "cancelled");
    assert!(
        cancel_started.elapsed() < Duration::from_secs(2),
        "cancel took too long: {:?}",
        cancel_started.elapsed()
    );

    // 2. PING answered immediately even while "stall" sleeps 60s.
    fx.send_req(3, "search", json!({"query": "stall"}), None);
    let ping_started = Instant::now();
    let nonce = 0xDEAD_BEEF_CAFE_BABE_u64;
    write_frame(&mut fx.stdin, &Frame::ping(nonce)).unwrap();
    let pong = fx.recv_frame().expect("pong frame");
    assert_eq!(pong.header.frame_type, FrameType::Pong);
    assert_eq!(pong.header.stream_id, 0);
    assert_eq!(pong.decode_nonce().unwrap(), nonce);
    assert!(
        ping_started.elapsed() < Duration::from_secs(2),
        "pong took too long: {:?}",
        ping_started.elapsed()
    );

    // 3. Closing stdin immediately terminates the plugin despite the 60s stall worker.
    let eof_started = Instant::now();
    drop(fx.stdin);
    let status = fx.child.wait().unwrap();
    assert!(status.success(), "stdin EOF should exit 0, got {status}");
    assert!(
        eof_started.elapsed() < Duration::from_secs(2),
        "stdin EOF exit took too long: {:?}",
        eof_started.elapsed()
    );
}

#[test]
fn crash_and_crash_mid_fault_injection() {
    // Immediate crash on query == "crash" -> exit code 42.
    let mut fx_crash = FixtureHarness::spawn(262_144);
    fx_crash.send_req(1, "search", json!({"query": "crash"}), None);
    assert!(fx_crash.recv_frame().is_none());
    let status = fx_crash.child.wait().unwrap();
    assert_eq!(status.code(), Some(42));

    // Mid-stream crash on native == "crash_mid" -> partial bytes then exit code 43.
    let mut fx_mid = FixtureHarness::spawn(262_144);
    fx_mid.send_req(
        1,
        "read",
        json!({"native": "crash_mid", "offset": 0, "len": 65_536, "crash_at_offset": 32_768}),
        None,
    );
    let mut got = Vec::new();
    while let Some(frame) = fx_mid.recv_frame() {
        assert_eq!(frame.header.frame_type, FrameType::Data);
        assert!(!frame.header.is_end());
        got.extend_from_slice(&frame.payload);
    }
    assert_eq!(got.len(), 32_768);
    assert_eq!(got[0], expected_pattern(0));
    assert_eq!(got[32_767], expected_pattern(32_767));
    let mid_status = fx_mid.child.wait().unwrap();
    assert_eq!(mid_status.code(), Some(43));
}
