//! Deterministic `timbre-provider-v1` fixture plugin used for E2E tests.
//!
//! Exercises `sdk::init()` stdout redirection, unary JSON operations, streaming
//! byte/timed delivery with flow-control credits, credential rotation notices,
//! and fault-injection hooks (`slow`, `stall`, `crash`, `crash_mid`).

#![forbid(unsafe_code)]

use serde_json::{Value, json};
use std::io::{self, Write};
use std::process::ExitCode;
use std::thread;
use std::time::Duration;
use timbre_provider_sdk::{
    AuthKind, Capability, DataWriter, Delivery, MAX_DATA_FRAME, PROTOCOL_VERSION, PluginError,
    PluginHello, ProviderHandler, Request, RequestCtx, ResponseOutcome,
};

const FIXTURE_TRACK_SIZE: u64 = 655_360;
const DEFAULT_TIMED_BYTES: u64 = 65_536;
const DEFAULT_CRASH_OFFSET: u64 = 32_768;

fn pattern_byte(pos: u64) -> u8 {
    let mixed = (pos ^ (pos >> 8) ^ (pos >> 16))
        .wrapping_mul(31)
        .wrapping_add(17);
    let [low, ..] = mixed.to_le_bytes();
    low
}

fn fill_pattern(buf: &mut [u8], start_offset: u64) {
    for (idx, slot) in buf.iter_mut().enumerate() {
        let delta = u64::try_from(idx).unwrap_or(0);
        *slot = pattern_byte(start_offset.wrapping_add(delta));
    }
}

fn strip_prefix(raw: &str) -> &str {
    raw.strip_prefix("fixture~").unwrap_or(raw)
}

fn param_str<'a>(params: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter()
        .find_map(|k| params.get(*k).and_then(Value::as_str))
}

fn param_u64(params: &Value, key: &str) -> Option<u64> {
    params.get(key).and_then(Value::as_u64)
}

fn track_item(native: &str, title: &str, dur_ms: u64, num: u32, delivery: &str) -> Value {
    let (art_key, fmt) = match delivery {
        "timed" => ("cover_al1", "mp3_128"),
        "client_drm" => ("cover_drm1", "fixture_cdm"),
        _ => ("cover_al1", "ogg_vorbis_320"),
    };
    json!({
        "id": format!("fixture~{native}"), "native": native, "kind": "track",
        "title": title, "artists": [{"id": "fixture~ar1", "name": "Fixture Artist"}],
        "album_ref": "fixture~al1", "album_name": "Fixture Album",
        "duration_ms": dur_ms, "isrc": format!("USFXT260000{num}"),
        "art_key": art_key, "delivery": delivery, "scope": "public",
        "track_number": num, "disc_number": 1, "year": 2026,
        "playable_formats": [fmt]
    })
}

fn lookup_item(raw: &str) -> Option<Value> {
    match strip_prefix(raw) {
        "t1" => Some(track_item("t1", "Fixture Track One", 180_000, 1, "bytes")),
        "t2" => Some(track_item("t2", "Fixture Timed Track", 210_000, 2, "timed")),
        "drm1" => Some(track_item(
            "drm1",
            "Fixture DRM Track",
            240_000,
            3,
            "client_drm",
        )),
        "al1" => Some(json!({
            "id": "fixture~al1", "native": "al1", "kind": "album", "title": "Fixture Album",
            "artists": [{"id": "fixture~ar1", "name": "Fixture Artist"}], "duration_ms": 630_000,
            "isrc": Value::Null, "art_key": "cover_al1", "delivery": "bytes", "scope": "public", "year": 2026
        })),
        "pl1" => Some(json!({
            "id": "fixture~pl1", "native": "pl1", "kind": "playlist", "title": "Fixture Playlist",
            "artists": [], "art_key": "cover_pl1", "delivery": "bytes", "scope": "account"
        })),
        _ => None,
    }
}

fn catalog_items(keys: &[&str]) -> Vec<Value> {
    keys.iter().filter_map(|k| lookup_item(k)).collect()
}

fn stream_pattern(
    mut writer: DataWriter,
    start_pos: u64,
    total_len: u64,
    crash_at: Option<u64>,
) -> Result<(), PluginError> {
    let chunk_cap = usize::try_from(MAX_DATA_FRAME).unwrap_or(16_384);
    let mut buf = vec![0_u8; chunk_cap];
    let mut pos = start_pos;
    let mut remaining = total_len;
    while remaining > 0 {
        if writer.is_cancelled() {
            return Err(PluginError::cancelled());
        }
        let mut step = usize::try_from(remaining)
            .unwrap_or(chunk_cap)
            .min(chunk_cap);
        if let Some(limit) = crash_at {
            if pos >= limit {
                writer.flush_pipe();
                std::process::exit(43);
            }
            step = step.min(usize::try_from(limit - pos).unwrap_or(step));
        }
        let Some(slice) = buf.get_mut(..step) else {
            return Err(PluginError::internal("buffer slice out of bounds"));
        };
        fill_pattern(slice, pos);
        writer.write_chunk(slice)?;
        let step_u64 = u64::try_from(step).unwrap_or(0);
        pos = pos.saturating_add(step_u64);
        remaining = remaining.saturating_sub(step_u64);
        if let Some(limit) = crash_at
            && pos >= limit
        {
            writer.flush_pipe();
            std::process::exit(43);
        }
    }
    writer.finish()
}

struct FixtureProvider;

impl FixtureProvider {
    fn handle_search(ctx: &RequestCtx, params: &Value) -> Result<ResponseOutcome, PluginError> {
        let empty = || json!({"items": [], "total": 0, "has_more": false, "degraded": null});
        match param_str(params, &["query"]).unwrap_or_default() {
            "crash" => std::process::exit(42),
            "stall" => {
                thread::sleep(Duration::from_secs(60));
                return Ok(ResponseOutcome::json(empty()));
            }
            "slow" => {
                for _ in 0..1_500 {
                    if ctx.is_cancelled() {
                        return Err(PluginError::cancelled());
                    }
                    thread::sleep(Duration::from_millis(20));
                }
            }
            "empty" => return Ok(ResponseOutcome::json(empty())),
            _ => {}
        }
        let catalog = catalog_items(&["t1", "t2", "drm1", "al1"]);
        let total = catalog.len();
        let offset = param_u64(params, "offset")
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(0);
        let limit = param_u64(params, "limit")
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(total);
        let items: Vec<Value> = catalog.into_iter().skip(offset).take(limit).collect();
        let has_more = offset.saturating_add(items.len()) < total;
        Ok(ResponseOutcome::json(json!({
            "items": items, "total": total, "has_more": has_more, "degraded": null
        })))
    }

    fn handle_fetch(params: &Value) -> Result<ResponseOutcome, PluginError> {
        let Some(refs) = params.get("refs").and_then(Value::as_array) else {
            return Err(PluginError::invalid_request("missing refs array"));
        };
        let items: Vec<Value> = refs
            .iter()
            .filter_map(|e| {
                e.as_str()
                    .or_else(|| param_str(e, &["id", "native"]))
                    .and_then(lookup_item)
            })
            .collect();
        Ok(ResponseOutcome::json(json!({ "items": items })))
    }

    fn handle_collection_items(params: &Value) -> Result<ResponseOutcome, PluginError> {
        let raw = param_str(params, &["collection", "id", "native"])
            .ok_or_else(|| PluginError::invalid_request("missing collection id"))?;
        if strip_prefix(raw) != "pl1" {
            return Err(PluginError::not_found(format!("unknown collection {raw}")));
        }
        Ok(ResponseOutcome::json(json!({
            "items": catalog_items(&["t1", "t2", "drm1"]), "total": 3, "has_more": false
        })))
    }

    fn handle_locate(params: &Value) -> Result<ResponseOutcome, PluginError> {
        let raw = param_str(params, &["native", "id"])
            .ok_or_else(|| PluginError::invalid_request("missing track native id"))?;
        match strip_prefix(raw) {
            "t1" | "crash_mid" => Ok(ResponseOutcome::json(json!({
                "proxied": {"size": FIXTURE_TRACK_SIZE, "format": "ogg_vorbis_320", "mime": "audio/ogg", "container": "ogg", "codec": "vorbis"}
            }))),
            "drm1" => Ok(ResponseOutcome::json(json!({
                "client_drm": {"scheme": "fixture_cdm", "storefront": "us", "catalog_id": "fixture-drm-1"}
            }))),
            "t2" => Ok(ResponseOutcome::json(json!({
                "timed": {"mime": "audio/mpeg", "container": "mp3", "codec": "mp3", "duration_ms": 210_000, "seekable": true}
            }))),
            other => Err(PluginError::not_found(format!("unknown track {other}"))),
        }
    }

    fn handle_read(params: &Value) -> Result<ResponseOutcome, PluginError> {
        let raw = param_str(params, &["native", "id"])
            .ok_or_else(|| PluginError::invalid_request("missing track native id"))?;
        let native = strip_prefix(raw);
        if native != "t1" && native != "crash_mid" {
            return Err(PluginError::not_found(format!(
                "unsupported read: {native}"
            )));
        }
        let offset = param_u64(params, "offset").unwrap_or(0);
        if offset > FIXTURE_TRACK_SIZE {
            return Err(PluginError::invalid_request("offset exceeds track size"));
        }
        let avail = FIXTURE_TRACK_SIZE - offset;
        let total_len = param_u64(params, "len").unwrap_or(avail).min(avail);
        let crash_at = param_u64(params, "crash_at_offset")
            .or_else(|| (native == "crash_mid").then_some(DEFAULT_CRASH_OFFSET));
        Ok(ResponseOutcome::stream(None, move |writer| {
            stream_pattern(writer, offset, total_len, crash_at)
        }))
    }

    fn handle_timed(params: &Value) -> Result<ResponseOutcome, PluginError> {
        let native = strip_prefix(param_str(params, &["native", "id"]).unwrap_or("t2"));
        if native != "t2" && native != "t1" {
            return Err(PluginError::not_found(format!(
                "unsupported timed: {native}"
            )));
        }
        let actual_start_ms = (param_u64(params, "offset_ms").unwrap_or(0) / 1_000) * 1_000;
        let total_len = param_u64(params, "len").unwrap_or(DEFAULT_TIMED_BYTES);
        let initial = json!({
            "container": "mp3", "codec": "mp3", "actual_start_ms": actual_start_ms
        });
        Ok(ResponseOutcome::stream(Some(initial), move |writer| {
            stream_pattern(writer, actual_start_ms, total_len, None)
        }))
    }

    fn handle_begin_link(params: &Value) -> ResponseOutcome {
        match param_str(params, &["method"]).unwrap_or("oauth_pkce") {
            "device_code" => ResponseOutcome::json(json!({
                "kind": "device_code", "verification_url": "https://fixture.invalid/device",
                "user_code": "FIXT-1234", "expires_in_secs": 300, "poll_token": "fixture-poll-1"
            })),
            "token" => ResponseOutcome::json(json!({
                "kind": "token_prompt", "instructions": "Paste a fixture token"
            })),
            _ => ResponseOutcome::json(json!({
                "kind": "oauth_url",
                "url": "https://fixture.invalid/oauth?state=fixture-state-1",
                "state": "fixture-state-1"
            })),
        }
    }

    fn handle_complete_link(params: &Value) -> Result<ResponseOutcome, PluginError> {
        let secret = param_str(params, &["secret"])
            .filter(|s| !s.is_empty())
            .ok_or_else(|| PluginError::invalid_request("missing link secret"))?;
        Ok(ResponseOutcome::json(json!({
            "account_id": "fixture-acct-1", "display": "Fixture User",
            "generation": 1, "credential": format!("cred:{secret}")
        })))
    }

    fn handle_refresh(ctx: &RequestCtx, req: &Request) -> Result<ResponseOutcome, PluginError> {
        let account = req
            .account
            .as_ref()
            .map(|a| a.id.clone())
            .or_else(|| param_str(&req.params, &["account"]).map(str::to_owned))
            .unwrap_or_else(|| "fixture-acct-1".to_owned());
        let prev_gen = req
            .account
            .as_ref()
            .map(|a| a.version)
            .or_else(|| param_u64(&req.params, "generation"))
            .unwrap_or(1);
        let next_gen = prev_gen.saturating_add(1);
        let accepted = ctx.emit_credentials_updated(
            account.clone(),
            next_gen,
            format!("refreshed-cred-gen-{next_gen}"),
        )?;
        Ok(ResponseOutcome::json(json!({
            "account": account, "generation": next_gen, "refreshed": true, "accepted": accepted
        })))
    }
    fn handle_env_has(params: &Value) -> Result<ResponseOutcome, PluginError> {
        let name = param_str(params, &["name"])
            .filter(|k| !k.is_empty())
            .ok_or_else(|| PluginError::invalid_request("missing env name"))?;
        Ok(ResponseOutcome::json(
            json!({ "present": std::env::var_os(name).is_some() }),
        ))
    }
    fn handle_art_url(params: &Value) -> Result<ResponseOutcome, PluginError> {
        let art_key = param_str(params, &["art_key"])
            .filter(|k| !k.is_empty())
            .ok_or_else(|| PluginError::invalid_request("missing art_key"))?;
        let base = std::env::var("TIMBRE_FIXTURE_ART_BASE")
            .unwrap_or_else(|_| "https://cdn.fixture.invalid".to_owned());
        let trimmed = base.trim_end_matches('/');
        Ok(ResponseOutcome::json(json!({
            "url": format!("{trimmed}/{art_key}.png"),
            "expires_at_ms": 4_102_444_800_000_u64
        })))
    }
}

impl ProviderHandler for FixtureProvider {
    fn hello(&self) -> PluginHello {
        PluginHello {
            protocol: PROTOCOL_VERSION,
            provider_id: "fixture".to_owned(),
            display_name: "Fixture Provider".to_owned(),
            plugin_version: "0.1.0".to_owned(),
            auth_kind: AuthKind::OAuthPkce,
            deliveries: vec![Delivery::Bytes, Delivery::Timed, Delivery::ClientDrm],
            capabilities: vec![
                Capability::Search,
                Capability::Fetch,
                Capability::Collections,
                Capability::Locate,
                Capability::Read,
                Capability::Timed,
            ],
            fetch_hosts: vec!["cdn.fixture.invalid".to_owned()],
        }
    }

    fn handle_request(
        &self,
        ctx: &RequestCtx,
        req: Request,
    ) -> Result<ResponseOutcome, PluginError> {
        match req.op.as_str() {
            "search" => Self::handle_search(ctx, &req.params),
            "fetch" => Self::handle_fetch(&req.params),
            "collections" => Ok(ResponseOutcome::json(json!({
                "items": catalog_items(&["pl1"]), "total": 1, "has_more": false
            }))),
            "collection_items" => Self::handle_collection_items(&req.params),
            "locate" => Self::handle_locate(&req.params),
            "read" => Self::handle_read(&req.params),
            "timed" => Self::handle_timed(&req.params),
            "account.begin_link" => Ok(Self::handle_begin_link(&req.params)),
            "account.complete_link" => Self::handle_complete_link(&req.params),
            "account.refresh" => Self::handle_refresh(ctx, &req),
            "art.url" => Self::handle_art_url(&req.params),
            "env.has" => Self::handle_env_has(&req.params),
            other => Err(PluginError::invalid_request(format!("unknown op {other}"))),
        }
    }
}

fn main() -> ExitCode {
    let pipes = match timbre_provider_sdk::init() {
        Ok(pipes) => pipes,
        Err(err) => {
            let _ = writeln!(io::stderr(), "provider-fixture init failed: {err}");
            return ExitCode::FAILURE;
        }
    };

    #[expect(
        clippy::print_stdout,
        reason = "intentional post-init stdout write verifying claim_ipc redirects stdout to stderr"
    )]
    {
        println!("rogue stdout test");
    }

    if let Err(err) = timbre_provider_sdk::run(pipes, FixtureProvider) {
        let _ = writeln!(io::stderr(), "provider-fixture runtime failed: {err}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
