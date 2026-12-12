//! Supervisor operational tests: `CANCEL` on timeout and dropped streams with
//! late-data grace, plugin-initiated `CREDENTIALS_UPDATED`, and SHA-256 binary
//! checksum pinning.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use timbre_edge_plugin::checksum::{encode_hex, hash_file_sync, verify_binary_sha256};
use timbre_edge_plugin::failures::{CHECKSUM_MISMATCH, TIMEOUT};
use timbre_edge_plugin::frame::{Frame, FrameType, read_frame, write_frame};
use timbre_edge_plugin::protocol::{
    CredentialsUpdate, PluginCapability, PluginHello, WireAuthKind, WireDelivery,
};
use timbre_edge_plugin::rpc::ReqEnvelope;
use timbre_edge_plugin::supervisor::{
    ChildHandle, PluginConfig, PluginLauncher, PluginSupervisor, SpawnedPlugin, sanitized_base_env,
};
use timbre_kernel::providers::ProviderHealth;
use timbre_kernel::testing::Shared;
use timbre_kernel::{
    BoxFuture, Ctx, Fallible, Format, LogFilter, Logger, Registry, Secret, ThreadRuntime,
};
use tokio::io::DuplexStream;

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

fn mock_hello() -> PluginHello {
    PluginHello {
        protocol: 1,
        provider_id: "gamma".to_owned(),
        display_name: "Fixture Gamma".to_owned(),
        plugin_version: "1.0.0".to_owned(),
        auth_kind: WireAuthKind::OauthPkce,
        deliveries: vec![WireDelivery::Bytes],
        capabilities: vec![PluginCapability::Search, PluginCapability::Read],
        fetch_hosts: vec![],
        account_optional: false,
        config_fields: Vec::new(),
        auth_hints: Vec::new(),
    }
}

struct MockChild(tokio::task::JoinHandle<()>);

impl ChildHandle for MockChild {
    fn kill_and_wait(self: Box<Self>) -> BoxFuture<()> {
        Box::pin(async move {
            self.0.abort();
            let _ = self.0.await;
        })
    }
}

struct CancelAndCredLauncher {
    saw_cancels: Arc<AtomicUsize>,
    cred_ack: Arc<AtomicUsize>,
}

impl PluginLauncher for CancelAndCredLauncher {
    fn spawn(&self, _config: &PluginConfig) -> BoxFuture<Fallible<SpawnedPlugin>> {
        let saw_cancels = Arc::clone(&self.saw_cancels);
        let cred_ack = Arc::clone(&self.cred_ack);
        Box::pin(async move {
            let (host_w, plugin_r) = tokio::io::duplex(65_536);
            let (plugin_w, host_r) = tokio::io::duplex(65_536);
            let task = tokio::spawn(run_cancel_and_cred_mock(
                plugin_r,
                plugin_w,
                saw_cancels,
                cred_ack,
            ));
            Ok(SpawnedPlugin {
                stdin: Box::new(host_w),
                stdout: Box::new(host_r),
                stderr: None,
                child: Box::new(MockChild(task)),
            })
        })
    }
}

async fn run_cancel_and_cred_mock(
    mut rx: DuplexStream,
    mut tx: DuplexStream,
    saw_cancels: Arc<AtomicUsize>,
    cred_ack: Arc<AtomicUsize>,
) {
    if read_frame(&mut rx).await.ok().flatten().is_none() {
        return;
    }
    let Ok(hello) = Frame::hello_plugin(&mock_hello()) else {
        return;
    };
    if write_frame(&mut tx, &hello).await.is_err() {
        return;
    }

    let upd = CredentialsUpdate {
        account: "alice".to_owned(),
        generation: 7,
        credential: Secret::new("fresh-oauth-secret-999".to_owned()),
    };
    if let Ok(cred_frame) = Frame::credentials_updated(2, &upd) {
        let _ = write_frame(&mut tx, &cred_frame).await;
    }

    while let Ok(Some(frame)) = read_frame(&mut rx).await {
        match frame.frame_type {
            FrameType::Resp if frame.stream_id == 2 => {
                if serde_json::from_slice::<serde_json::Value>(&frame.payload).ok()
                    == Some(serde_json::json!({ "accepted": true }))
                {
                    cred_ack.fetch_add(1, Ordering::SeqCst);
                }
            }
            FrameType::Req => {
                let Ok(req) = ReqEnvelope::decode(&frame.payload) else {
                    continue;
                };
                if req.op == "stream_cancel"
                    && let Ok(meta) =
                        Frame::resp(frame.stream_id, &serde_json::json!({ "ok": true }), false)
                {
                    let _ = write_frame(&mut tx, &meta).await;
                } else if req.op == "echo"
                    && let Ok(resp) =
                        Frame::resp(frame.stream_id, &serde_json::json!({ "alive": true }), true)
                {
                    let _ = write_frame(&mut tx, &resp).await;
                }
            }
            FrameType::Cancel => {
                saw_cancels.fetch_add(1, Ordering::SeqCst);
                let _ = write_frame(
                    &mut tx,
                    &Frame::data(frame.stream_id, b"late-bytes".to_vec(), true),
                )
                .await;
            }
            FrameType::GoAway => break,
            _ => {}
        }
    }
}

#[tokio::test]
async fn cancel_on_timeout_and_drop_tolerates_late_data_and_handles_credentials_updated() {
    let (ctx, sink, kernel) = test_ctx();
    let saw_cancels = Arc::new(AtomicUsize::new(0));
    let cred_ack = Arc::new(AtomicUsize::new(0));
    let cred_calls = Arc::new(AtomicUsize::new(0));
    let cred_calls_hook = Arc::clone(&cred_calls);

    let launcher = Arc::new(CancelAndCredLauncher {
        saw_cancels: Arc::clone(&saw_cancels),
        cred_ack: Arc::clone(&cred_ack),
    });

    let mut cfg = PluginConfig::new("mock-gamma", "0".repeat(64));
    cfg.expected_provider_id = Some("gamma".to_owned());
    cfg.credentials_hook = Some(Arc::new(move |upd: CredentialsUpdate| {
        let cred_calls_hook = Arc::clone(&cred_calls_hook);
        Box::pin(async move {
            assert_eq!(upd.account, "alice");
            assert_eq!(upd.generation, 7);
            assert_eq!(upd.credential.expose(), "fresh-oauth-secret-999");
            cred_calls_hook.fetch_add(1, Ordering::SeqCst);
            Ok(true)
        })
    }));

    let client = PluginSupervisor::start_with_launcher(ctx, cfg, launcher)
        .await
        .unwrap();

    // 1. Timeout sends CANCEL.
    let err = client
        .call(
            "hang",
            None,
            serde_json::json!({}),
            Duration::from_millis(60),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), TIMEOUT);
    assert_eq!(err.status(), 504);

    // 2. Dropping an active DataStream sends CANCEL; late DATA is silently dropped.
    let (_, stream) = client
        .call_stream(
            "stream_cancel",
            None,
            serde_json::json!({}),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    drop(stream);

    // 3. Connection remains healthy after late DATA and completes echo + CREDENTIALS_UPDATED.
    let alive = client
        .call("echo", None, serde_json::json!({}), Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(alive, serde_json::json!({ "alive": true }));
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(saw_cancels.load(Ordering::SeqCst), 2);
    assert_eq!(cred_calls.load(Ordering::SeqCst), 1);
    assert_eq!(cred_ack.load(Ordering::SeqCst), 1);

    client.shutdown().await;
    assert!(kernel.flush_log());
    assert!(!sink.text().contains("fresh-oauth-secret-999"));
    assert_ne!(sink.lines_for("plugin.credentials_updated").len(), 0);
}

#[tokio::test]
async fn sha256_pinning_verifies_matching_file_and_rejects_mismatch_before_spawn() {
    let dir = std::env::temp_dir();
    let file_path = dir.join(format!(
        "timbre-plugin-sha256-test-{}.bin",
        std::process::id()
    ));
    std::fs::write(&file_path, b"deterministic-plugin-binary-bytes").unwrap();

    let actual_bytes = hash_file_sync(&file_path).unwrap();
    let actual_hex = encode_hex(&actual_bytes);
    verify_binary_sha256(&file_path, &actual_hex).await.unwrap();
    verify_binary_sha256(&file_path, &format!("sha256:{}", actual_hex.to_uppercase()))
        .await
        .unwrap();

    let bad_hex = if let Some(rest) = actual_hex.strip_prefix('0') {
        format!("f{rest}")
    } else if let Some(rest) = actual_hex.get(1..) {
        format!("0{rest}")
    } else {
        "0".repeat(64)
    };
    let (ctx, sink, kernel) = test_ctx();
    let cfg = PluginConfig::new(&file_path, bad_hex);
    let err = PluginSupervisor::start(ctx, cfg).await.err().unwrap();
    let _ = std::fs::remove_file(&file_path);

    assert_eq!(err.code(), CHECKSUM_MISMATCH);
    assert_eq!(err.status(), 500);
    assert!(kernel.flush_log());
    assert_ne!(sink.lines_for("plugin.checksum_mismatch").len(), 0);
    assert_ne!(sink.lines_for("plugin.failed").len(), 0);
}

struct GoAwayLauncher {
    spawns: Arc<AtomicUsize>,
    goaway_generations: usize,
}

impl PluginLauncher for GoAwayLauncher {
    fn spawn(&self, _config: &PluginConfig) -> BoxFuture<Fallible<SpawnedPlugin>> {
        let generation = self.spawns.fetch_add(1, Ordering::SeqCst);
        let goaway_generations = self.goaway_generations;
        Box::pin(async move {
            let (host_w, mut plugin_r) = tokio::io::duplex(65_536);
            let (mut plugin_w, host_r) = tokio::io::duplex(65_536);
            let task = tokio::spawn(async move {
                if read_frame(&mut plugin_r).await.ok().flatten().is_none() {
                    return;
                }
                let Ok(hello) = Frame::hello_plugin(&mock_hello()) else {
                    return;
                };
                if write_frame(&mut plugin_w, &hello).await.is_err() {
                    return;
                }
                if generation < goaway_generations {
                    if let Ok(ga) = Frame::goaway(Some("graceful_recycle")) {
                        let _ = write_frame(&mut plugin_w, &ga).await;
                    }
                    return;
                }
                while let Ok(Some(frame)) = read_frame(&mut plugin_r).await {
                    if frame.frame_type == FrameType::Req
                        && let Ok(resp) = Frame::resp(
                            frame.stream_id,
                            &serde_json::json!({ "generation": generation }),
                            true,
                        )
                    {
                        let _ = write_frame(&mut plugin_w, &resp).await;
                    } else if frame.frame_type == FrameType::GoAway {
                        break;
                    }
                }
            });
            Ok(SpawnedPlugin {
                stdin: Box::new(host_w),
                stdout: Box::new(host_r),
                stderr: None,
                child: Box::new(MockChild(task)),
            })
        })
    }
}

#[tokio::test]
async fn repeated_plugin_goaway_restarts_cleanly_without_tripping_circuit_breaker() {
    let (ctx, sink, kernel) = test_ctx();
    let spawns = Arc::new(AtomicUsize::new(0));
    let launcher = Arc::new(GoAwayLauncher {
        spawns: Arc::clone(&spawns),
        goaway_generations: 5,
    });

    let mut cfg = PluginConfig::new("mock-goaway", "0".repeat(64));
    cfg.expected_provider_id = Some("gamma".to_owned());
    cfg.ping_interval = Duration::from_secs(5);
    cfg.max_crashes_in_window = 2;

    let client = PluginSupervisor::start_with_launcher(ctx, cfg, launcher)
        .await
        .unwrap();

    // Wait until all 5 graceful GOAWAY cycles complete and generation 5 is Ready.
    let settled = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            assert_ne!(
                client.health(),
                ProviderHealth::Failed,
                "GOAWAY must never trip the crash circuit breaker"
            );
            if spawns.load(Ordering::SeqCst) >= 6 && client.health() == ProviderHealth::Ready {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert!(settled.is_ok(), "timed out waiting for GOAWAY respawns");

    let reply = client
        .call("probe", None, serde_json::json!({}), Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(reply, serde_json::json!({ "generation": 5 }));
    assert_eq!(client.health(), ProviderHealth::Ready);

    client.shutdown().await;
    assert!(kernel.flush_log());
    assert_eq!(sink.lines_for("plugin.failed").len(), 0);
    assert!(sink.lines_for("plugin.goaway_received").len() >= 5);
}

#[test]
fn sanitized_base_env_strips_non_allowlisted_host_variables() {
    assert!(
        std::env::var("CARGO_MANIFEST_DIR").is_ok(),
        "test runner sets CARGO_MANIFEST_DIR"
    );
    let base = sanitized_base_env();
    assert!(
        !base
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("CARGO_MANIFEST_DIR")),
        "sanitized env must not inherit CARGO_MANIFEST_DIR"
    );
    assert!(
        !base
            .iter()
            .any(|(k, _)| k.to_ascii_uppercase().starts_with("TIMBRE_")),
        "sanitized env must never inherit TIMBRE_* secrets"
    );
}
