//! Capability-driven operation checks (`search`, `fetch`, `collections`,
//! `locate`) and locator URL/host/expiry validation.

use crate::args::{CheckResult, CheckStatus, CliOptions};
use crate::checks::check_ping_pong;
use crate::checks_discovery::Seen;
use crate::session::{PluginSession, RpcOutcome};
use serde_json::{Value, json};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use timbre_provider_sdk::{FLAG_END, Frame, FrameType, PluginHello};

const MAX_SANE_EXPIRY_SECS: u64 = 24 * 3600;

pub(crate) fn pass(id: &'static str, detail: impl Into<String>) -> CheckResult {
    CheckResult {
        id,
        status: CheckStatus::Pass,
        detail: detail.into(),
    }
}

pub(crate) fn fail(id: &'static str, detail: impl Into<String>) -> CheckResult {
    CheckResult {
        id,
        status: CheckStatus::Fail,
        detail: detail.into(),
    }
}

pub(crate) fn skip(id: &'static str, detail: impl Into<String>) -> CheckResult {
    CheckResult {
        id,
        status: CheckStatus::Skip,
        detail: detail.into(),
    }
}

pub(crate) fn check_search(
    session: &mut PluginSession,
    opts: &CliOptions,
    tracks: &mut Vec<String>,
    collections: &mut Vec<String>,
    seen: &mut Seen,
) -> CheckResult {
    let query = opts.fixtures.queries.first().map_or("test", String::as_str);
    let params = json!({ "query": query, "limit": 5, "offset": 0 });
    match session.rpc("search", opts.account.as_ref(), &params, opts.timeout) {
        Ok(RpcOutcome::Resp(val, _)) => {
            let Some(items) = val.get("items").and_then(Value::as_array) else {
                return fail("ops.search", "search response missing `items` array");
            };
            seen.absorb(items);
            for item in items {
                let kind = item.get("kind").and_then(Value::as_str).unwrap_or("");
                let id = item
                    .get("native")
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_str);
                if let Some(id_str) = id {
                    if kind == "track" && !tracks.iter().any(|t| t == id_str) {
                        tracks.push(id_str.to_owned());
                    } else if kind == "playlist" && !collections.iter().any(|c| c == id_str) {
                        collections.push(id_str.to_owned());
                    }
                }
            }
            pass("ops.search", format!("returned {} item(s)", items.len()))
        }
        Ok(RpcOutcome::Err(val, _)) => fail("ops.search", format!("search failed: {val}")),
        Err(err) => fail("ops.search", err),
    }
}

pub(crate) fn check_fetch(
    session: &mut PluginSession,
    opts: &CliOptions,
    tracks: &[String],
) -> CheckResult {
    let sample: Vec<&str> = tracks.iter().take(3).map(String::as_str).collect();
    match session.rpc(
        "fetch",
        opts.account.as_ref(),
        &json!({ "refs": sample }),
        opts.timeout,
    ) {
        Ok(RpcOutcome::Resp(val, _)) => {
            let Some(items) = val.get("items").and_then(Value::as_array) else {
                return fail("ops.fetch", "fetch response missing `items` array");
            };
            pass("ops.fetch", format!("fetched {} item(s)", items.len()))
        }
        Ok(RpcOutcome::Err(val, _)) => fail("ops.fetch", format!("fetch failed: {val}")),
        Err(err) => fail("ops.fetch", err),
    }
}

pub(crate) fn check_collections(
    session: &mut PluginSession,
    opts: &CliOptions,
    collections: &mut Vec<String>,
) -> CheckResult {
    match session.rpc(
        "collections",
        opts.account.as_ref(),
        &json!({ "limit": 5, "offset": 0 }),
        opts.timeout,
    ) {
        Ok(RpcOutcome::Resp(val, _)) => {
            let Some(items) = val.get("items").and_then(Value::as_array) else {
                return fail("ops.collections", "collections response missing `items`");
            };
            for item in items {
                if let Some(id) = item
                    .get("native")
                    .or_else(|| item.get("id"))
                    .and_then(Value::as_str)
                    && !collections.iter().any(|c| c == id)
                {
                    collections.push(id.to_owned());
                }
            }
            pass(
                "ops.collections",
                format!("returned {} collection(s)", items.len()),
            )
        }
        Ok(RpcOutcome::Err(val, _))
            if opts.account.is_none()
                && matches!(val.get("status").and_then(Value::as_u64), Some(401 | 403)) =>
        {
            skip(
                "ops.collections",
                "requires linked account (--account-file)",
            )
        }
        Ok(RpcOutcome::Err(val, _)) => {
            fail("ops.collections", format!("collections failed: {val}"))
        }
        Err(err) => fail("ops.collections", err),
    }
}

pub(crate) fn check_locate(
    session: &mut PluginSession,
    opts: &CliOptions,
    hello: &PluginHello,
    tracks: &[String],
    proxied_out: &mut Option<String>,
) -> CheckResult {
    let mut validated = 0_usize;
    for track_id in tracks.iter().take(7) {
        let params = json!({ "id": track_id, "native": track_id, "accept": [] });
        match session.rpc("locate", opts.account.as_ref(), &params, opts.timeout) {
            Ok(RpcOutcome::Resp(val, _)) => {
                if let Err(err) = validate_locate_value(&val, hello, opts.mock_network) {
                    return fail("ops.locate", format!("track `{track_id}`: {err}"));
                }
                if val.get("proxied").is_some() && proxied_out.is_none() {
                    *proxied_out = Some(track_id.clone());
                }
                validated += 1;
            }
            Ok(RpcOutcome::Err(val, _)) => {
                let code = val.get("code").and_then(Value::as_str).unwrap_or("");
                if matches!(
                    code,
                    "unavailable.drm"
                        | "unavailable.preview_only"
                        | "unavailable.geo"
                        | "unavailable.removed"
                ) {
                    validated += 1;
                } else {
                    return fail("ops.locate", format!("track `{track_id}` failed: {val}"));
                }
            }
            Err(err) => return fail("ops.locate", err),
        }
    }
    pass(
        "ops.locate",
        format!("validated {validated} track locator(s)"),
    )
}

fn validate_locate_value(
    val: &Value,
    hello: &PluginHello,
    mock_network: bool,
) -> Result<(), String> {
    let variants = ["proxied", "timed", "http", "hls", "client_drm"];
    let count = variants.iter().filter(|k| val.get(**k).is_some()).count();
    if count != 1 {
        return Err(format!(
            "locate must contain exactly one variant, found {count}"
        ));
    }
    if let Some(http) = val.get("http") {
        let url = http
            .get("url")
            .and_then(Value::as_str)
            .ok_or_else(|| "http locator missing `url`".to_owned())?;
        validate_locator_url(url, &hello.fetch_hosts, mock_network)?;
        validate_expiry(http.get("expires_at_ms").and_then(Value::as_u64))?;
    } else if let Some(hls) = val.get("hls") {
        let url = hls
            .get("manifest_url")
            .and_then(Value::as_str)
            .ok_or_else(|| "hls locator missing `manifest_url`".to_owned())?;
        validate_locator_url(url, &hello.fetch_hosts, mock_network)?;
        validate_expiry(hls.get("expires_at_ms").and_then(Value::as_u64))?;
    }
    Ok(())
}

fn validate_locator_url(
    url: &str,
    fetch_hosts: &[String],
    mock_network: bool,
) -> Result<(), String> {
    let rest = if let Some(r) = url.strip_prefix("https://") {
        r
    } else if mock_network && let Some(r) = url.strip_prefix("http://") {
        r
    } else {
        return Err("locator URL must use https:// (or pass --mock-network)".to_owned());
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.split(':').next().unwrap_or("");
    if host.is_empty() {
        return Err("locator URL has empty host".to_owned());
    }
    if mock_network && matches!(host, "127.0.0.1" | "localhost") {
        return Ok(());
    }
    if !host_matches_list(host, fetch_hosts) {
        return Err(format!(
            "locator host `{host}` is not covered by plugin HELLO fetch_hosts"
        ));
    }
    Ok(())
}

fn validate_expiry(expires_at_ms: Option<u64>) -> Result<(), String> {
    let Some(exp_ms) = expires_at_ms else {
        return Ok(());
    };
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0);
    if exp_ms <= now_ms {
        return Err("locator expires_at_ms is already in the past".to_owned());
    }
    if exp_ms.saturating_sub(now_ms) > MAX_SANE_EXPIRY_SECS.saturating_mul(1_000) {
        return Err("locator expires_at_ms exceeds 24 hours".to_owned());
    }
    Ok(())
}

pub(crate) fn is_valid_host_pattern(pattern: &str) -> bool {
    let norm = pattern.trim().trim_end_matches('.').to_ascii_lowercase();
    if norm.is_empty() || norm == "*" || norm == "*." {
        return false;
    }
    let body = if let Some(suffix) = norm.strip_prefix("*.") {
        if suffix.is_empty() || suffix.contains('*') || !suffix.contains('.') {
            return false;
        }
        suffix
    } else {
        if norm.contains('*') {
            return false;
        }
        norm.as_str()
    };
    body.split('.').all(|l| {
        !l.is_empty()
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    })
}

fn host_matches_list(host: &str, allowlist: &[String]) -> bool {
    let norm = host.trim().trim_end_matches('.').to_ascii_lowercase();
    for entry in allowlist {
        let pat = entry.trim().trim_end_matches('.').to_ascii_lowercase();
        if let Some(suffix) = pat.strip_prefix("*.") {
            if let Some(prefix) = norm.strip_suffix(suffix)
                && prefix.ends_with('.')
                && prefix.len() > 1
            {
                return true;
            }
        } else if norm == pat {
            return true;
        }
    }
    false
}

pub(crate) fn check_cancel_race(session: &mut PluginSession, opts: &CliOptions) -> CheckResult {
    let Some(slow_query) = opts.fixtures.slow_query.as_deref() else {
        return skip("stream.cancel_race", "no fixtures.slow_query configured");
    };
    let sid = session.alloc_stream_id();
    if let Err(err) = session.send_req(
        sid,
        "search",
        opts.account.as_ref(),
        &json!({ "query": slow_query, "limit": 1, "offset": 0 }),
        opts.timeout,
    ) {
        return fail("stream.cancel_race", err);
    }
    if let Err(err) = session.send(&Frame::cancel(sid)) {
        return fail("stream.cancel_race", err);
    }
    let mut terminals = 0_usize;
    let deadline = Instant::now() + Duration::from_millis(1_000);
    while Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(Instant::now());
        match session.recv(rem.min(Duration::from_millis(150))) {
            Ok(f) if f.header.stream_id == sid => {
                if matches!(f.header.frame_type, FrameType::Err | FrameType::Resp)
                    || (f.header.flags & FLAG_END) != 0
                {
                    terminals += 1;
                }
            }
            Ok(_) | Err(_) => break,
        }
    }
    if terminals > 1 {
        return fail(
            "stream.cancel_race",
            format!("received {terminals} terminal frames after CANCEL"),
        );
    }
    match check_ping_pong(session, opts.timeout).status {
        CheckStatus::Pass => pass("stream.cancel_race", "clean cancel with responsive ping"),
        _ => fail("stream.cancel_race", "plugin hung after CANCEL"),
    }
}
