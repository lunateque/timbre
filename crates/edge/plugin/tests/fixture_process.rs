//! End-to-end OS child-process tests pairing `timbre-edge-plugin` host
//! supervision with the compiled `plugin-sdk` `provider-fixture` executable.

use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};
use timbre_edge_plugin::checksum::{Sha256Pin, hash_file_sync};
use timbre_edge_plugin::failures::{NOT_FOUND, RPC_ERROR, TIMEOUT};
use timbre_edge_plugin::rpc::{CredentialsCallback, PluginAccount};
use timbre_edge_plugin::supervisor::{PluginClient, PluginConfig, PluginSupervisor};
use timbre_kernel::providers::ProviderHealth;
use timbre_kernel::testing::Shared;
use timbre_kernel::{Ctx, Format, LogFilter, Logger, Registry, Secret, ThreadRuntime};

fn fixture_binary() -> Result<PathBuf, String> {
    static BUILT: OnceLock<Result<PathBuf, String>> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let root = manifest_dir
                .parent()
                .and_then(|p| p.parent())
                .and_then(|p| p.parent())
                .ok_or_else(|| "missing workspace root".to_owned())?;
            let exe = format!("provider-fixture{}", std::env::consts::EXE_SUFFIX);
            let bin = root
                .join("plugin-sdk")
                .join("target")
                .join("debug")
                .join(exe);
            let manifest = root.join("plugin-sdk").join("Cargo.toml");
            let manifest_str = manifest
                .to_str()
                .ok_or_else(|| "non-utf8 plugin-sdk manifest path".to_owned())?;
            let status = Command::new(env!("CARGO"))
                .args([
                    "build",
                    "--manifest-path",
                    manifest_str,
                    "--bin",
                    "provider-fixture",
                    "--locked",
                ])
                .status()
                .map_err(|e| format!("spawn cargo build: {e}"))?;
            if !status.success() {
                return Err("building provider-fixture failed".to_owned());
            }
            Ok(bin)
        })
        .clone()
}

fn sha256_hex(path: &std::path::Path) -> Result<String, String> {
    let digest = hash_file_sync(path).map_err(|e| format!("hash fixture binary: {e:?}"))?;
    let mut out = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(out, "{b:02x}");
    }
    if Sha256Pin::parse_hex(&out).is_err() {
        return Err("invalid sha256 hex".to_owned());
    }
    Ok(out)
}

fn test_ctx() -> (Ctx, Shared, Arc<timbre_kernel::Kernel>) {
    let sink = Shared::default();
    let filter = LogFilter::parse("debug").unwrap_or_default();
    let logger = Logger::new(
        filter,
        Format::Json,
        Box::new(sink.clone()),
        timbre_kernel::testing::fixed,
    );
    let kernel = Registry::new().finish(logger, Arc::new(ThreadRuntime::new()));
    let ctx = Ctx::root(&kernel);
    (ctx, sink, kernel)
}

async fn read_all_stream(mut stream: timbre_edge_plugin::DataStream) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    while let Some(chunk) = stream.next_chunk().await {
        let bytes = chunk.map_err(|e| format!("stream chunk: {}", e.code().as_str()))?;
        out.extend_from_slice(&bytes);
    }
    Ok(out)
}

async fn start_fixture(
    hook: Option<CredentialsCallback>,
) -> Result<(PluginClient, Shared, Arc<timbre_kernel::Kernel>), String> {
    let binary = fixture_binary()?;
    let pin = sha256_hex(&binary)?;
    let (ctx, sink, kernel) = test_ctx();
    let mut cfg = PluginConfig::new(binary, pin);
    cfg.expected_provider_id = Some("fixture".to_owned());
    cfg.env
        .push(("TIMBRE_FIXTURE_EXPLICIT".to_owned(), "present".to_owned()));
    cfg.backoff_base = Duration::from_millis(50);
    cfg.backoff_max = Duration::from_millis(200);
    cfg.credentials_hook = hook;
    let client = PluginSupervisor::start(ctx, cfg)
        .await
        .map_err(|e| format!("start fixture: {}", e.code().as_str()))?;
    if client.health() != ProviderHealth::Ready {
        return Err("fixture did not start Ready".to_owned());
    }
    let id = client
        .descriptor()
        .map(|d| d.id.as_str().to_owned())
        .ok_or_else(|| "missing descriptor".to_owned())?;
    if id != "fixture" {
        return Err(format!("unexpected provider id: {id}"));
    }
    Ok((client, sink, kernel))
}

async fn assert_env_isolation_and_error_status(client: &PluginClient) -> Result<(), String> {
    if std::env::var_os("CARGO_MANIFEST_DIR").is_none() {
        return Err("CARGO_MANIFEST_DIR missing in test host".to_owned());
    }
    for (name, expected) in [
        ("CARGO_MANIFEST_DIR", false),
        ("PATH", true),
        ("TIMBRE_FIXTURE_EXPLICIT", true),
    ] {
        let res = client
            .call(
                "env.has",
                None,
                serde_json::json!({ "name": name }),
                Duration::from_secs(3),
            )
            .await
            .map_err(|e| format!("env.has({name}) failed: {}", e.code().as_str()))?;
        let actual = res.get("present").and_then(serde_json::Value::as_bool);
        if actual != Some(expected) {
            return Err(format!(
                "env var {name}: expected {expected}, got {actual:?}"
            ));
        }
    }

    let Err(not_found) = client
        .call(
            "locate",
            None,
            serde_json::json!({ "native": "does-not-exist" }),
            Duration::from_secs(3),
        )
        .await
    else {
        return Err("expected locate to fail with not_found".to_owned());
    };
    if not_found.code() != NOT_FOUND || not_found.status() != 404 {
        return Err(format!(
            "expected 404 NOT_FOUND, got {} / {}",
            not_found.code().as_str(),
            not_found.status()
        ));
    }
    let Err(bad_op) = client
        .call(
            "no_such_op",
            None,
            serde_json::json!({}),
            Duration::from_secs(3),
        )
        .await
    else {
        return Err("expected unknown op to fail with 400".to_owned());
    };
    if bad_op.code() != RPC_ERROR || bad_op.status() != 400 {
        return Err(format!(
            "expected 400 RPC_ERROR, got {} / {}",
            bad_op.code().as_str(),
            bad_op.status()
        ));
    }
    Ok(())
}

#[tokio::test]
async fn real_fixture_binary_passes_rpc_window_timed_and_cancel() {
    let (client, sink, kernel) = start_fixture(None).await.unwrap();

    // 1. Unary search RPC succeeds even though fixture prints rogue stdout on boot.
    let search = client
        .call(
            "search",
            None,
            serde_json::json!({ "query": "nocturne" }),
            Duration::from_secs(3),
        )
        .await
        .unwrap();
    assert!(search.get("items").and_then(|v| v.as_array()).is_some());

    // 1b. Child env is isolated and PluginError HTTP status propagates cleanly.
    assert_env_isolation_and_error_status(&client)
        .await
        .unwrap();

    // 2. Streaming Bytes read > 256 KiB exercises WINDOW credit replenishment over real stdio.
    let read_len: usize = 320 * 1024;
    let (_meta, stream) = client
        .call_stream(
            "read",
            None,
            serde_json::json!({
                "native": "t1",
                "format": "ogg_vorbis_320",
                "offset": 4096,
                "len": read_len
            }),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    let data = read_all_stream(stream).await.unwrap();
    assert_eq!(data.len(), read_len);

    // 3. Timed seek returns actual_start_ms snapped to segment boundary + stream bytes.
    let (timed_meta, timed_stream) = client
        .call_stream(
            "timed",
            None,
            serde_json::json!({ "native": "t2", "offset_ms": 12_345 }),
            Duration::from_secs(5),
        )
        .await
        .unwrap();
    assert_eq!(
        timed_meta
            .get("actual_start_ms")
            .and_then(serde_json::Value::as_u64),
        Some(12_000)
    );
    let timed_bytes = read_all_stream(timed_stream).await.unwrap();
    assert_ne!(timed_bytes.len(), 0);

    // 4. Deadline expiry sends CANCEL to `"slow"` query without blocking subsequent RPCs.
    let err = client
        .call(
            "search",
            None,
            serde_json::json!({ "query": "slow" }),
            Duration::from_millis(80),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), TIMEOUT);

    client.shutdown().await;
    assert!(kernel.flush_log());
    assert_ne!(
        sink.lines_for("plugin.stderr").len(),
        0,
        "rogue stdout must be routed into stderr and logged as plugin.stderr"
    );
}

#[tokio::test]
async fn real_fixture_binary_rotates_credentials_and_recovers_from_crash() {
    let rotated = Arc::new(Mutex::new(Vec::<(String, u64)>::new()));
    let rotated_cb = Arc::clone(&rotated);
    let accept_next = Arc::new(AtomicBool::new(true));
    let accept_cb = Arc::clone(&accept_next);
    let hook: CredentialsCallback = Arc::new(move |update| {
        let rotated_cb = Arc::clone(&rotated_cb);
        let accept_cb = Arc::clone(&accept_cb);
        Box::pin(async move {
            rotated_cb
                .lock()
                .unwrap()
                .push((update.account, update.generation));
            Ok(accept_cb.load(Ordering::SeqCst))
        })
    });
    let (client, _sink, _kernel) = start_fixture(Some(hook)).await.unwrap();

    // 1. Plugin-initiated CREDENTIALS_UPDATED receives host CAS accepted=true and accepted=false.
    let account = PluginAccount {
        account: "acct-alice".to_owned(),
        generation: 7,
        credential: Secret::new("tok-old".to_owned()),
    };
    let refresh = client
        .call(
            "account.refresh",
            Some(account.clone()),
            serde_json::json!({}),
            Duration::from_secs(3),
        )
        .await
        .unwrap();
    assert_eq!(refresh["refreshed"].as_bool(), Some(true));
    assert_eq!(refresh["accepted"].as_bool(), Some(true));
    assert_eq!(refresh["generation"].as_u64(), Some(8));

    accept_next.store(false, Ordering::SeqCst);
    let stale_refresh = client
        .call(
            "account.refresh",
            Some(account),
            serde_json::json!({}),
            Duration::from_secs(3),
        )
        .await
        .unwrap();
    assert_eq!(stale_refresh["accepted"].as_bool(), Some(false));
    assert!(
        rotated
            .lock()
            .unwrap()
            .iter()
            .any(|(acc, generation)| acc == "acct-alice" && *generation == 8)
    );

    // 2. Intentional crash recovers cleanly within 2 seconds.
    let mut health_rx = client.subscribe_health();
    let crashed_at = Instant::now();
    let _ = client
        .call(
            "search",
            None,
            serde_json::json!({ "query": "crash" }),
            Duration::from_secs(2),
        )
        .await;
    let recovered = tokio::time::timeout(Duration::from_secs(2), async {
        while *health_rx.borrow() != ProviderHealth::Degraded {
            if health_rx.changed().await.is_err() {
                return false;
            }
        }
        while *health_rx.borrow() != ProviderHealth::Ready {
            if health_rx.changed().await.is_err() {
                return false;
            }
        }
        true
    })
    .await
    .unwrap_or(false);
    assert!(recovered, "fixture plugin must recover after crash");
    assert!(crashed_at.elapsed() < Duration::from_secs(2));

    let post_crash = client
        .call(
            "search",
            None,
            serde_json::json!({ "query": "after-crash" }),
            Duration::from_secs(3),
        )
        .await
        .unwrap();
    assert!(post_crash.get("items").is_some());

    client.shutdown().await;
}
