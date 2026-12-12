//! Core wire-protocol, security, flow-control, cancel-race, and lifecycle
//! conformance checks for `timbre-provider-v1` plugins.

use crate::args::{CheckResult, CheckStatus, CliOptions};
use crate::checks_discovery::{self, Seen};
use crate::checks_ops::{
    check_cancel_race, check_collections, check_fetch, check_locate, check_search, fail,
    is_valid_host_pattern, pass, skip,
};
use crate::session::{PluginSession, RpcOutcome};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::time::{Duration, Instant};
use timbre_provider_sdk::{
    AccountContext, Capability, FLAG_END, Frame, FrameType, PROTOCOL_VERSION, PluginHello,
};

const CANARY_SECRET: &str = "timbre-canary-secret-9f4c2a8b";

pub(crate) fn run_suite(opts: &CliOptions) -> Vec<CheckResult> {
    let mut results = Vec::new();
    results.push(check_future_protocol_rejected(opts));

    let mut session = match PluginSession::launch(opts) {
        Ok(s) => s,
        Err(err) => {
            results.push(fail("handshake.hello_valid", err));
            return results;
        }
    };

    let hello = match check_hello(&mut session, opts.timeout) {
        Ok(h) => {
            results.push(pass(
                "handshake.hello_valid",
                format!(
                    "provider={} version={} caps={}",
                    h.provider_id,
                    h.plugin_version,
                    h.capabilities.len()
                ),
            ));
            h
        }
        Err(err) => {
            results.push(fail("handshake.hello_valid", err));
            return results;
        }
    };

    results.extend(crate::checks_setup::run(&hello));
    results.push(check_ping_pong(&mut session, opts.timeout));
    results.push(check_unknown_op(&mut session, opts.timeout));
    results.push(check_concurrent_interleaved(&mut session, opts.timeout));
    results.push(check_secret_canary(&mut session, opts.timeout));

    let mut discovered_tracks = opts.fixtures.track_ids.clone();
    let mut discovered_collections = opts.fixtures.collection_ids.clone();
    let mut seen = Seen::default();
    if hello.capabilities.contains(&Capability::Search) {
        results.push(check_search(
            &mut session,
            opts,
            &mut discovered_tracks,
            &mut discovered_collections,
            &mut seen,
        ));
    } else {
        results.push(skip("ops.search", "capability not declared"));
    }

    if hello.capabilities.contains(&Capability::Fetch) && !discovered_tracks.is_empty() {
        results.push(check_fetch(&mut session, opts, &discovered_tracks));
    } else {
        results.push(skip("ops.fetch", "capability not declared or no track ids"));
    }

    if hello.capabilities.contains(&Capability::Collections) {
        results.push(check_collections(
            &mut session,
            opts,
            &mut discovered_collections,
        ));
    } else {
        results.push(skip("ops.collections", "capability not declared"));
    }

    seen.tracks.extend(discovered_tracks.iter().cloned());
    seen.tracks.dedup();
    checks_discovery::run(&mut session, opts, &hello, &seen, &mut results);

    let mut proxied_track: Option<String> = None;
    if hello.capabilities.contains(&Capability::Locate) && !discovered_tracks.is_empty() {
        results.push(check_locate(
            &mut session,
            opts,
            &hello,
            &discovered_tracks,
            &mut proxied_track,
        ));
    } else {
        results.push(skip(
            "ops.locate",
            "capability not declared or no track ids",
        ));
    }

    if hello.capabilities.contains(&Capability::Read)
        && let Some(track_id) = proxied_track.as_deref()
    {
        results.push(check_read_window_and_stale_window(
            &mut session,
            opts,
            track_id,
        ));
    } else {
        results.push(skip(
            "stream.read_window_backpressure",
            "no proxied track or read capability",
        ));
    }

    results.push(check_cancel_race(&mut session, opts));
    results.push(match session.close_stdin_and_wait(Duration::from_secs(5)) {
        Ok(()) => pass("lifecycle.stdin_eof_exit", "exited cleanly on stdin EOF"),
        Err(err) => fail("lifecycle.stdin_eof_exit", err),
    });

    results
}

fn check_future_protocol_rejected(opts: &CliOptions) -> CheckResult {
    let Ok(mut session) = PluginSession::launch(opts) else {
        return fail(
            "handshake.future_version_rejected",
            "failed to spawn plugin",
        );
    };
    match session.handshake(999, opts.timeout) {
        Ok(h) if h.protocol == 999 => fail(
            "handshake.future_version_rejected",
            "plugin illegally accepted unknown protocol version 999",
        ),
        Err(_) => pass(
            "handshake.future_version_rejected",
            "rejected unknown protocol version 999 immediately",
        ),
        Ok(_) => {
            let _ = session.send(&Frame::ping(1));
            match session.recv(Duration::from_millis(500)) {
                Ok(f) if f.header.frame_type == FrameType::Pong => fail(
                    "handshake.future_version_rejected",
                    "plugin remained alive after HostHello(999)",
                ),
                _ => pass(
                    "handshake.future_version_rejected",
                    "terminated cleanly after unknown protocol version 999",
                ),
            }
        }
    }
}

fn check_hello(session: &mut PluginSession, timeout: Duration) -> Result<PluginHello, String> {
    let hello = session.handshake(PROTOCOL_VERSION, timeout)?;
    if hello.protocol != PROTOCOL_VERSION {
        return Err(format!(
            "expected protocol {PROTOCOL_VERSION}, got {}",
            hello.protocol
        ));
    }
    if hello.provider_id.is_empty() || hello.display_name.is_empty() {
        return Err("HELLO provider_id and display_name must be non-empty".to_owned());
    }
    for host in &hello.fetch_hosts {
        if !is_valid_host_pattern(host) {
            return Err(format!(
                "invalid or overly broad fetch_hosts pattern `{host}`"
            ));
        }
    }
    Ok(hello)
}

pub(crate) fn check_ping_pong(session: &mut PluginSession, timeout: Duration) -> CheckResult {
    let nonce: u64 = 0x5449_4D42_5245_0001;
    if let Err(err) = session.send(&Frame::ping(nonce)) {
        return fail("control.ping_pong", err);
    }
    match session.recv(timeout) {
        Ok(frame)
            if frame.header.frame_type == FrameType::Pong
                && frame.header.stream_id == 0
                && frame.payload == nonce.to_le_bytes() =>
        {
            pass("control.ping_pong", "matched PONG nonce")
        }
        Ok(frame) => fail(
            "control.ping_pong",
            format!(
                "unexpected reply {:?} on stream {}",
                frame.header.frame_type, frame.header.stream_id
            ),
        ),
        Err(err) => fail("control.ping_pong", err),
    }
}

fn check_unknown_op(session: &mut PluginSession, timeout: Duration) -> CheckResult {
    match session.rpc("__conformance_unknown_op__", None, &json!({}), timeout) {
        Ok(RpcOutcome::Err(val, _)) => {
            let status = val.get("status").and_then(Value::as_u64).unwrap_or(0);
            if (400..=599).contains(&status) {
                pass(
                    "rpc.unknown_op_error",
                    format!("returned ERR status {status}"),
                )
            } else {
                fail(
                    "rpc.unknown_op_error",
                    format!("ERR status {status} outside 400..=599"),
                )
            }
        }
        Ok(RpcOutcome::Resp(_, _)) => fail(
            "rpc.unknown_op_error",
            "unknown op returned RESP instead of ERR",
        ),
        Err(err) => fail("rpc.unknown_op_error", err),
    }
}

fn check_concurrent_interleaved(session: &mut PluginSession, timeout: Duration) -> CheckResult {
    let s1 = session.alloc_stream_id();
    let s2 = session.alloc_stream_id();
    if let Err(err) = session.send_req(s1, "__conformance_a__", None, &json!({}), timeout) {
        return fail("rpc.concurrent_interleaved", err);
    }
    if let Err(err) = session.send_req(s2, "__conformance_b__", None, &json!({}), timeout) {
        return fail("rpc.concurrent_interleaved", err);
    }
    let mut seen = BTreeMap::new();
    let deadline = Instant::now() + timeout;
    while seen.len() < 2 {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return fail(
                "rpc.concurrent_interleaved",
                "timed out waiting for interleaved RPC replies",
            );
        }
        match session.recv(rem) {
            Ok(frame) if frame.header.stream_id == s1 || frame.header.stream_id == s2 => {
                seen.insert(frame.header.stream_id, frame.header.frame_type);
            }
            Ok(_) => {}
            Err(err) => return fail("rpc.concurrent_interleaved", err),
        }
    }
    pass(
        "rpc.concurrent_interleaved",
        format!("received both replies for streams {s1} and {s2}"),
    )
}

fn check_secret_canary(session: &mut PluginSession, timeout: Duration) -> CheckResult {
    let canary_acct = AccountContext {
        id: "conformance-canary".to_owned(),
        version: 1,
        credential: CANARY_SECRET.to_owned(),
    };
    let outcome = session.rpc(
        "__conformance_canary_probe__",
        Some(&canary_acct),
        &json!({}),
        timeout,
    );
    let raw_reply = match outcome {
        Ok(RpcOutcome::Resp(_, raw) | RpcOutcome::Err(_, raw)) => raw,
        Err(err) => return fail("rpc.secret_canary_no_echo", err),
    };
    let stderr = session.stderr_text();
    if raw_reply.contains(CANARY_SECRET) || stderr.contains(CANARY_SECRET) {
        return fail(
            "rpc.secret_canary_no_echo",
            "canary credential leaked into RPC reply or stderr",
        );
    }
    pass(
        "rpc.secret_canary_no_echo",
        "no canary secret leaked in response or stderr",
    )
}

fn check_read_window_and_stale_window(
    session: &mut PluginSession,
    opts: &CliOptions,
    track_id: &str,
) -> CheckResult {
    let sid = session.alloc_stream_id();
    let total_len: u64 = 327_680;
    if let Err(err) = session.send_req(
        sid,
        "read",
        opts.account.as_ref(),
        &json!({ "id": track_id, "native": track_id, "offset": 0, "len": total_len }),
        opts.timeout,
    ) {
        return fail("stream.read_window_backpressure", err);
    }

    let mut received: u64 = 0;
    let mut granted: u64 = 262_144;
    let deadline = Instant::now() + opts.timeout;
    loop {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return fail(
                "stream.read_window_backpressure",
                "timed out draining read stream",
            );
        }
        let frame = match session.recv(rem) {
            Ok(f) => f,
            Err(err) => return fail("stream.read_window_backpressure", err),
        };
        if frame.header.stream_id != sid {
            continue;
        }
        if frame.header.frame_type == FrameType::Data {
            received = received.saturating_add(u64::try_from(frame.payload.len()).unwrap_or(0));
            if received > granted {
                return fail(
                    "stream.read_window_backpressure",
                    format!("plugin overran credit window ({received} > {granted})"),
                );
            }
            if received >= 131_072 && granted < total_len {
                let inc: u32 = 131_072;
                granted = granted.saturating_add(u64::from(inc));
                let win = match Frame::window(sid, inc) {
                    Ok(f) => f,
                    Err(e) => return fail("stream.read_window_backpressure", e.to_string()),
                };
                if let Err(err) = session.send(&win) {
                    return fail("stream.read_window_backpressure", err);
                }
            }
            if (frame.header.flags & FLAG_END) != 0 {
                break;
            }
        } else if frame.header.frame_type == FrameType::Err {
            return fail(
                "stream.read_window_backpressure",
                format!(
                    "read returned ERR: {}",
                    String::from_utf8_lossy(&frame.payload)
                ),
            );
        }
    }

    if let Ok(stale) = Frame::window(sid, 1024) {
        let _ = session.send(&stale);
    }
    match check_ping_pong(session, opts.timeout).status {
        CheckStatus::Pass => pass(
            "stream.read_window_backpressure",
            format!("received {received} bytes within window credits and tolerated stale WINDOW"),
        ),
        _ => fail(
            "stream.read_window_backpressure",
            "plugin failed health check after stale WINDOW",
        ),
    }
}
