//! Supervisor & transport tests covering `HELLO`, unary `REQ`/`RESP`/`ERR`,
//! and streaming `DATA` + 64 KiB `WINDOW` refills.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use timbre_edge_plugin::credit::WINDOW_REFILL_THRESHOLD;
use timbre_edge_plugin::failures::RPC_ERROR;
use timbre_edge_plugin::frame::{Frame, FrameType, MAX_DATA_FRAME, read_frame, write_frame};
use timbre_edge_plugin::protocol::{
    HostHello, PluginCapability, PluginHello, WireAuthKind, WireDelivery,
};
use timbre_edge_plugin::rpc::{ErrEnvelope, PluginAccount, ReqEnvelope};
use timbre_edge_plugin::supervisor::{
    ChildHandle, PluginConfig, PluginLauncher, PluginSupervisor, SpawnedPlugin,
};
use timbre_kernel::http::Chunks as _;
use timbre_kernel::providers::{ProviderAuthKind, ProviderHealth};
use timbre_kernel::testing::Shared;
use timbre_kernel::{
    BoxFuture, Ctx, Fallible, Format, LogFilter, Logger, Registry, Secret, ThreadRuntime,
};
use tokio::io::DuplexStream;

fn test_ctx() -> Ctx {
    let sink = Shared::default();
    let filter = LogFilter::parse("debug").unwrap_or_default();
    let logger = Logger::new(
        filter,
        Format::Json,
        Box::new(sink),
        timbre_kernel::testing::fixed,
    );
    let kernel = Registry::new().finish(logger, Arc::new(ThreadRuntime::new()));
    Ctx::root(&kernel)
}

fn mock_hello() -> PluginHello {
    PluginHello {
        protocol: 1,
        provider_id: "alpha".to_owned(),
        display_name: "Fixture Alpha".to_owned(),
        plugin_version: "0.9.0".to_owned(),
        auth_kind: WireAuthKind::OauthPkce,
        deliveries: vec![
            WireDelivery::Bytes,
            WireDelivery::Timed,
            WireDelivery::ClientDrm,
        ],
        capabilities: vec![
            PluginCapability::Search,
            PluginCapability::Read,
            PluginCapability::Timed,
        ],
        fetch_hosts: vec!["cdn.fixture.invalid".to_owned()],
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

struct RpcMockLauncher {
    killed: Arc<AtomicUsize>,
    saw_window: Arc<AtomicUsize>,
}

impl PluginLauncher for RpcMockLauncher {
    fn spawn(&self, _config: &PluginConfig) -> BoxFuture<Fallible<SpawnedPlugin>> {
        let killed = Arc::clone(&self.killed);
        let saw_window = Arc::clone(&self.saw_window);
        Box::pin(async move {
            let (host_w, plugin_r) = tokio::io::duplex(256 * 1024);
            let (plugin_w, host_r) = tokio::io::duplex(256 * 1024);
            let task = tokio::spawn(run_rpc_mock(plugin_r, plugin_w, saw_window));
            Ok(SpawnedPlugin {
                stdin: Box::new(host_w),
                stdout: Box::new(host_r),
                stderr: None,
                child: Box::new(MockChild { task, killed }),
            })
        })
    }
}

async fn run_rpc_mock(mut rx: DuplexStream, mut tx: DuplexStream, saw_window: Arc<AtomicUsize>) {
    let Ok(Some(host_frame)) = read_frame(&mut rx).await else {
        return;
    };
    if host_frame.frame_type != FrameType::Hello
        || HostHello::decode(&host_frame.payload).ok() != Some(HostHello::default())
    {
        return;
    }
    let Ok(hello_frame) = Frame::hello_plugin(&mock_hello()) else {
        return;
    };
    if write_frame(&mut tx, &hello_frame).await.is_err() {
        return;
    }

    while let Ok(Some(frame)) = read_frame(&mut rx).await {
        match frame.frame_type {
            FrameType::Req => {
                handle_mock_req(&mut rx, &mut tx, &frame, &saw_window).await;
            }
            FrameType::Ping => {
                if let Ok(n) = frame.ping_nonce() {
                    let _ = write_frame(&mut tx, &Frame::pong(n)).await;
                }
            }
            FrameType::GoAway => break,
            _ => {}
        }
    }
}

async fn handle_mock_req(
    rx: &mut DuplexStream,
    tx: &mut DuplexStream,
    frame: &Frame,
    saw_window: &AtomicUsize,
) {
    let Ok(req) = ReqEnvelope::decode(&frame.payload) else {
        return;
    };
    match req.op.as_str() {
        "search" => {
            if let Ok(resp) = Frame::resp(
                frame.stream_id,
                &serde_json::json!({
                    "hits": 2,
                    "has_secret": req.account.as_ref().is_some_and(|a| a.credential.expose() == "tok-123"),
                }),
                true,
            ) {
                let _ = write_frame(tx, &resp).await;
            }
        }
        "fail_op" => {
            let env = ErrEnvelope {
                code: "geo_blocked".to_owned(),
                message: "not in region".to_owned(),
                status: 403,
                retryable: false,
            };
            if let Ok(payload) = env.encode() {
                let _ = write_frame(tx, &Frame::err(frame.stream_id, payload)).await;
            }
        }
        "read_320k" => send_320k_stream(rx, tx, frame.stream_id, saw_window).await,
        "pure_data" => {
            let _ = write_frame(tx, &Frame::data(frame.stream_id, b"abc".to_vec(), false)).await;
            let _ = write_frame(tx, &Frame::data(frame.stream_id, b"def".to_vec(), true)).await;
        }
        _ => {}
    }
}

async fn send_320k_stream(
    rx: &mut DuplexStream,
    tx: &mut DuplexStream,
    stream_id: u32,
    saw_window: &AtomicUsize,
) {
    let Ok(meta) = Frame::resp(
        stream_id,
        &serde_json::json!({ "mime": "audio/ogg" }),
        false,
    ) else {
        return;
    };
    if write_frame(tx, &meta).await.is_err() {
        return;
    }
    let chunk_len = usize::try_from(MAX_DATA_FRAME).unwrap_or(16_384);
    for i in 0..16u8 {
        if write_frame(tx, &Frame::data(stream_id, vec![i; chunk_len], false))
            .await
            .is_err()
        {
            return;
        }
    }
    if let Ok(Some(win)) = read_frame(rx).await
        && win.frame_type == FrameType::Window
        && win
            .window_increment()
            .is_ok_and(|inc| inc >= WINDOW_REFILL_THRESHOLD)
    {
        saw_window.fetch_add(1, Ordering::SeqCst);
        for i in 16..20u8 {
            let _ = write_frame(tx, &Frame::data(stream_id, vec![i; chunk_len], i == 19)).await;
        }
    }
}

#[tokio::test]
async fn hello_unary_rpc_err_and_streaming_with_window_refill() {
    let ctx = test_ctx();
    let killed = Arc::new(AtomicUsize::new(0));
    let saw_window = Arc::new(AtomicUsize::new(0));

    let launcher = Arc::new(RpcMockLauncher {
        killed: Arc::clone(&killed),
        saw_window: Arc::clone(&saw_window),
    });
    let mut cfg = PluginConfig::new("mock-plugin", "0".repeat(64));
    cfg.expected_provider_id = Some("alpha".to_owned());

    let client = PluginSupervisor::start_with_launcher(ctx, cfg, launcher)
        .await
        .unwrap();
    assert_eq!(client.health(), ProviderHealth::Ready);
    let desc = client.descriptor().unwrap();
    assert_eq!(desc.id.as_str(), "alpha");
    assert_eq!(desc.auth_kind, ProviderAuthKind::OAuthPkce);
    assert!(desc.supports_search);

    let acct = PluginAccount {
        account: "alice".to_owned(),
        generation: 1,
        credential: Secret::new("tok-123".to_owned()),
    };
    let res = client
        .call(
            "search",
            Some(acct),
            serde_json::json!({ "q": "test" }),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    assert_eq!(res, serde_json::json!({ "hits": 2, "has_secret": true }));

    let rpc_err = client
        .call(
            "fail_op",
            None,
            serde_json::json!({}),
            Duration::from_secs(2),
        )
        .await
        .unwrap_err();
    assert_eq!(rpc_err.code(), RPC_ERROR);
    assert_eq!(rpc_err.status(), 403);

    // Streaming with RESP metadata + 320 KiB DATA requiring WINDOW refill.
    let (meta, mut stream) = client
        .call_stream(
            "read_320k",
            None,
            serde_json::json!({}),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    assert_eq!(meta, serde_json::json!({ "mime": "audio/ogg" }));
    let mut total = 0usize;
    while let Some(chunk) = stream.next_chunk().await {
        total += chunk.unwrap().len();
    }
    assert_eq!(total, 20 * MAX_DATA_FRAME as usize);
    assert!(saw_window.load(Ordering::SeqCst) >= 1);

    // Pure DATA stream without preceding RESP, read via kernel Chunks trait.
    let (pure_meta, mut pure_stream) = client
        .call_stream(
            "pure_data",
            None,
            serde_json::json!({}),
            Duration::from_secs(2),
        )
        .await
        .unwrap();
    assert_eq!(pure_meta, serde_json::Value::Null);
    let mut combined = Vec::new();
    while let Some(chunk) =
        std::future::poll_fn(|cx| std::pin::Pin::new(&mut pure_stream).poll_chunk(cx)).await
    {
        combined.extend_from_slice(&chunk.unwrap());
    }
    assert_eq!(combined, b"abcdef");

    client.shutdown().await;
    assert_eq!(killed.load(Ordering::SeqCst), 1);
}
