//! Supervisor fault-isolation tests: `PING`/`PONG` timeout kill + restart,
//! `WindowExceeded` kill + restart, 5-crash circuit breaker -> `Failed`, and
//! exponential backoff bounds.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use timbre_edge_plugin::failures::FAILED;
use timbre_edge_plugin::frame::{Frame, FrameType, MAX_DATA_FRAME, read_frame, write_frame};
use timbre_edge_plugin::protocol::{PluginCapability, PluginHello, WireAuthKind, WireDelivery};
use timbre_edge_plugin::supervisor::{
    ChildHandle, PluginConfig, PluginLauncher, PluginSupervisor, SpawnedPlugin, backoff_for_attempt,
};
use timbre_kernel::providers::ProviderHealth;
use timbre_kernel::testing::Shared;
use timbre_kernel::{BoxFuture, Ctx, Fallible, Format, LogFilter, Logger, Registry, ThreadRuntime};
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
        provider_id: "beta".to_owned(),
        display_name: "Fixture Beta".to_owned(),
        plugin_version: "0.1.0".to_owned(),
        auth_kind: WireAuthKind::None,
        deliveries: vec![WireDelivery::Bytes],
        capabilities: vec![PluginCapability::Search, PluginCapability::Read],
        fetch_hosts: vec![],
        account_optional: false,
        config_fields: Vec::new(),
        auth_hints: Vec::new(),
    }
}

struct MockChild {
    task: tokio::task::JoinHandle<()>,
    killed: Arc<AtomicUsize>,
}

impl ChildHandle for MockChild {
    fn kill_and_wait(self: Box<Self>) -> BoxFuture<()> {
        Box::pin(async move {
            self.killed.fetch_add(1, Ordering::SeqCst);
            self.task.abort();
            let _ = self.task.await;
        })
    }
}

type IndexedBehavior =
    Arc<dyn Fn(usize, DuplexStream, DuplexStream) -> BoxFuture<()> + Send + Sync>;

struct SequenceLauncher {
    spawns: Arc<AtomicUsize>,
    killed: Arc<AtomicUsize>,
    behavior: IndexedBehavior,
}

impl PluginLauncher for SequenceLauncher {
    fn spawn(&self, _config: &PluginConfig) -> BoxFuture<Fallible<SpawnedPlugin>> {
        let index = self.spawns.fetch_add(1, Ordering::SeqCst);
        let killed = Arc::clone(&self.killed);
        let behavior = Arc::clone(&self.behavior);
        Box::pin(async move {
            let (host_w, plugin_r) = tokio::io::duplex(256 * 1024);
            let (plugin_w, host_r) = tokio::io::duplex(256 * 1024);
            let task = tokio::spawn(async move {
                behavior(index, plugin_r, plugin_w).await;
            });
            Ok(SpawnedPlugin {
                stdin: Box::new(host_w),
                stdout: Box::new(host_r),
                stderr: None,
                child: Box::new(MockChild { task, killed }),
            })
        })
    }
}

async fn wait_health(
    rx: &mut tokio::sync::watch::Receiver<ProviderHealth>,
    target: ProviderHealth,
    limit: Duration,
) -> bool {
    tokio::time::timeout(limit, async {
        while *rx.borrow() != target {
            if rx.changed().await.is_err() {
                return false;
            }
        }
        true
    })
    .await
    .unwrap_or(false)
}

#[tokio::test]
async fn ping_timeout_kills_hung_plugin_and_restarts_healthy_replacement() {
    let (ctx, sink, kernel) = test_ctx();
    let spawns = Arc::new(AtomicUsize::new(0));
    let killed = Arc::new(AtomicUsize::new(0));

    let launcher = Arc::new(SequenceLauncher {
        spawns: Arc::clone(&spawns),
        killed: Arc::clone(&killed),
        behavior: Arc::new(|idx, mut rx, mut tx| {
            Box::pin(async move {
                let _ = read_frame(&mut rx).await.unwrap().unwrap();
                write_frame(&mut tx, &Frame::hello_plugin(&mock_hello()).unwrap())
                    .await
                    .unwrap();
                if idx == 0 {
                    // Hang forever without answering PING.
                    std::future::pending::<()>().await;
                }
                while let Ok(Some(frame)) = read_frame(&mut rx).await {
                    match frame.frame_type {
                        FrameType::Ping => {
                            let n = frame.ping_nonce().unwrap();
                            write_frame(&mut tx, &Frame::pong(n)).await.unwrap();
                        }
                        FrameType::Req => {
                            let resp = Frame::resp(
                                frame.stream_id,
                                &serde_json::json!({ "generation": idx }),
                                true,
                            )
                            .unwrap();
                            write_frame(&mut tx, &resp).await.unwrap();
                        }
                        FrameType::GoAway => break,
                        _ => {}
                    }
                }
            })
        }),
    });

    let mut cfg = PluginConfig::new("mock-beta", "0".repeat(64));
    cfg.ping_interval = Duration::from_millis(40);
    cfg.pong_timeout = Duration::from_millis(100);
    cfg.backoff_base = Duration::from_millis(20);
    cfg.backoff_max = Duration::from_millis(80);

    let client = PluginSupervisor::start_with_launcher(ctx, cfg, launcher)
        .await
        .unwrap();
    let mut health_rx = client.subscribe_health();

    assert!(
        wait_health(
            &mut health_rx,
            ProviderHealth::Degraded,
            Duration::from_secs(2)
        )
        .await
    );
    assert!(
        wait_health(
            &mut health_rx,
            ProviderHealth::Ready,
            Duration::from_secs(2)
        )
        .await
    );

    assert!(killed.load(Ordering::SeqCst) >= 1);
    assert_eq!(spawns.load(Ordering::SeqCst), 2);
    let reply = client
        .call(
            "ping_check",
            None,
            serde_json::json!({}),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    assert_eq!(reply, serde_json::json!({ "generation": 1 }));

    client.shutdown().await;
    assert!(kernel.flush_log());
    assert_ne!(sink.lines_for("plugin.ping_timeout").len(), 0);
}

#[tokio::test]
async fn window_exceeded_protocol_violation_kills_and_restarts_plugin() {
    let (ctx, sink, kernel) = test_ctx();
    let spawns = Arc::new(AtomicUsize::new(0));
    let killed = Arc::new(AtomicUsize::new(0));

    let launcher = Arc::new(SequenceLauncher {
        spawns: Arc::clone(&spawns),
        killed: Arc::clone(&killed),
        behavior: Arc::new(|idx, mut rx, mut tx| {
            Box::pin(async move {
                let _ = read_frame(&mut rx).await.unwrap().unwrap();
                write_frame(&mut tx, &Frame::hello_plugin(&mock_hello()).unwrap())
                    .await
                    .unwrap();
                while let Ok(Some(frame)) = read_frame(&mut rx).await {
                    match frame.frame_type {
                        FrameType::Req if idx == 0 => {
                            let meta = Frame::resp(
                                frame.stream_id,
                                &serde_json::json!({ "bad": true }),
                                false,
                            )
                            .unwrap();
                            write_frame(&mut tx, &meta).await.unwrap();
                            // Blast 17 * 16 KiB = 272 KiB (> 256 KiB credit window).
                            for _ in 0..17 {
                                if write_frame(
                                    &mut tx,
                                    &Frame::data(
                                        frame.stream_id,
                                        vec![0x55; MAX_DATA_FRAME as usize],
                                        false,
                                    ),
                                )
                                .await
                                .is_err()
                                {
                                    break;
                                }
                            }
                            std::future::pending::<()>().await;
                        }
                        FrameType::Req => {
                            let resp = Frame::resp(
                                frame.stream_id,
                                &serde_json::json!({ "recovered": true }),
                                true,
                            )
                            .unwrap();
                            write_frame(&mut tx, &resp).await.unwrap();
                        }
                        FrameType::GoAway => break,
                        _ => {}
                    }
                }
            })
        }),
    });

    let mut cfg = PluginConfig::new("mock-beta", "0".repeat(64));
    cfg.ping_interval = Duration::from_secs(5);
    cfg.backoff_base = Duration::from_millis(20);
    cfg.backoff_max = Duration::from_millis(80);

    let client = PluginSupervisor::start_with_launcher(ctx, cfg, launcher)
        .await
        .unwrap();
    let mut health_rx = client.subscribe_health();

    // Hold stream open without draining so 272 KiB overflows the 256 KiB window.
    let (_meta, _stream) = client
        .call_stream("read", None, serde_json::json!({}), Duration::from_secs(2))
        .await
        .unwrap();

    assert!(
        wait_health(
            &mut health_rx,
            ProviderHealth::Degraded,
            Duration::from_secs(2)
        )
        .await
    );
    assert!(
        wait_health(
            &mut health_rx,
            ProviderHealth::Ready,
            Duration::from_secs(2)
        )
        .await
    );

    assert!(killed.load(Ordering::SeqCst) >= 1);
    assert_eq!(spawns.load(Ordering::SeqCst), 2);
    let reply = client
        .call("check", None, serde_json::json!({}), Duration::from_secs(2))
        .await
        .unwrap();
    assert_eq!(reply, serde_json::json!({ "recovered": true }));

    client.shutdown().await;
    assert!(kernel.flush_log());
    assert_ne!(sink.lines_for("plugin.protocol_violation").len(), 0);
}

#[tokio::test]
async fn five_crashes_in_window_transitions_to_failed_and_stops_restarting() {
    let (ctx, sink, kernel) = test_ctx();
    let spawns = Arc::new(AtomicUsize::new(0));
    let killed = Arc::new(AtomicUsize::new(0));

    let launcher = Arc::new(SequenceLauncher {
        spawns: Arc::clone(&spawns),
        killed: Arc::clone(&killed),
        behavior: Arc::new(|_idx, mut rx, mut tx| {
            Box::pin(async move {
                let _ = read_frame(&mut rx).await.unwrap().unwrap();
                write_frame(&mut tx, &Frame::hello_plugin(&mock_hello()).unwrap())
                    .await
                    .unwrap();
                // Immediately exit (EOF on stdout) to simulate a crash loop.
                tokio::time::sleep(Duration::from_millis(5)).await;
                drop(tx);
            })
        }),
    });

    let mut cfg = PluginConfig::new("mock-crasher", "0".repeat(64));
    cfg.ping_interval = Duration::from_secs(5);
    cfg.backoff_base = Duration::from_millis(10);
    cfg.backoff_max = Duration::from_millis(40);
    cfg.crash_window = Duration::from_secs(60);
    cfg.max_crashes_in_window = 5;

    let client = PluginSupervisor::start_with_launcher(ctx, cfg, launcher)
        .await
        .unwrap();
    let mut health_rx = client.subscribe_health();

    assert!(
        wait_health(
            &mut health_rx,
            ProviderHealth::Failed,
            Duration::from_secs(3)
        )
        .await
    );
    assert_eq!(client.health(), ProviderHealth::Failed);
    // 5 crashes = initial spawn + 4 restarts.
    assert_eq!(spawns.load(Ordering::SeqCst), 5);

    let err = client
        .call(
            "search",
            None,
            serde_json::json!({}),
            Duration::from_secs(1),
        )
        .await
        .unwrap_err();
    assert_eq!(err.code(), FAILED);
    assert_eq!(err.status(), 503);

    client.shutdown().await;
    assert!(kernel.flush_log());
    assert_ne!(sink.lines_for("plugin.failed").len(), 0);
}

#[test]
fn exponential_backoff_matches_one_to_sixty_second_schedule() {
    let base = Duration::from_secs(1);
    let max = Duration::from_secs(60);
    let expected = [1, 2, 4, 8, 16, 32, 60, 60, 60];
    for (attempt, secs) in expected.into_iter().enumerate() {
        assert_eq!(
            backoff_for_attempt(base, max, u32::try_from(attempt).unwrap()),
            Duration::from_secs(secs)
        );
    }
    assert_eq!(backoff_for_attempt(base, max, u32::MAX), max);
}
