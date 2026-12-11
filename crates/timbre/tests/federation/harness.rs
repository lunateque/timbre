//! Full-stack harness with real `provider-fixture` child process, local art
//! HTTP server, `TokioRuntime`, SQLite, and all Timbre modules.

#![expect(
    clippy::unwrap_used,
    reason = "integration fixture setup failures must fail the test loudly"
)]

#[path = "../../src/modules.rs"]
pub(crate) mod modules;

use std::fmt::Write as _;
use std::fs;
use std::io::{Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use timbre_edge_api::serde_json::{self, Value};
use timbre_edge_config::Config;
use timbre_edge_crypto::sha256;
use timbre_edge_fetch::FetchPolicy;
use timbre_edge_runtime::TokioRuntime;
use timbre_edge_sqlite::SharedDatabase;
use timbre_kernel::http::{Body, Method, Request, Response};
use timbre_kernel::route::RouteMatch;
use timbre_kernel::signals::DeviceIssued;
use timbre_kernel::{Ctx, Fallible, Kernel, LogFilter, Logger, Port, Resources, Runtime};
use timbre_providers::ArtFetchPolicyOverride;

struct CapturedSecret(Mutex<Option<String>>);
impl Port for CapturedSecret {}

#[expect(
    clippy::unnecessary_wraps,
    reason = "signature is Handler<DeviceIssued>"
)]
fn capture_secret(ctx: &Ctx, sig: &DeviceIssued) -> Fallible {
    if let Some(slot) = ctx.ports().get::<CapturedSecret>() {
        *slot.0.lock().unwrap() = Some(sig.secret.expose().clone());
    }
    Ok(())
}

pub(crate) fn build_fixture() -> (PathBuf, String) {
    static BUILT: OnceLock<(PathBuf, String)> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let root = manifest_dir.parent().and_then(|p| p.parent()).unwrap();
            let manifest = root.join("plugin-sdk").join("Cargo.toml");
            let status = Command::new(env!("CARGO"))
                .args([
                    "build",
                    "--manifest-path",
                    manifest.to_str().unwrap(),
                    "--bin",
                    "provider-fixture",
                    "--locked",
                ])
                .status()
                .unwrap();
            assert!(status.success(), "provider-fixture build failed");
            let bin = root.join(format!(
                "plugin-sdk/target/debug/provider-fixture{}",
                std::env::consts::EXE_SUFFIX
            ));
            let bytes = fs::read(&bin).unwrap();
            let digest = sha256(&bytes);
            (bin, hex_encode(digest.as_bytes()))
        })
        .clone()
}

pub(crate) fn fixture_pattern_byte(pos: u64) -> u8 {
    let mixed = (pos ^ (pos >> 8) ^ (pos >> 16))
        .wrapping_mul(31)
        .wrapping_add(17);
    let [low, ..] = mixed.to_le_bytes();
    low
}

fn spawn_art_server() -> (u16, Arc<AtomicUsize>, Arc<AtomicBool>) {
    let png = include_bytes!("../../../edge/tags/tests/fixtures/cover.png").to_vec();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    listener.set_nonblocking(true).unwrap();
    let hits = Arc::new(AtomicUsize::new(0));
    let stop = Arc::new(AtomicBool::new(false));
    let hits_t = Arc::clone(&hits);
    let stop_t = Arc::clone(&stop);
    std::thread::spawn(move || {
        while !stop_t.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    let mut buf = [0_u8; 2048];
                    let mut filled = 0usize;
                    while let Some(dst) = buf.get_mut(filled..) {
                        if dst.is_empty() {
                            break;
                        }
                        let Ok(n) = stream.read(dst) else {
                            break;
                        };
                        if n == 0 {
                            break;
                        }
                        filled += n;
                        if buf
                            .get(..filled)
                            .is_some_and(|head| head.windows(4).any(|w| w == b"\r\n\r\n"))
                        {
                            break;
                        }
                    }
                    hits_t.fetch_add(1, Ordering::SeqCst);
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: image/png\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        png.len()
                    );
                    let _ = stream.write_all(header.as_bytes());
                    let _ = stream.write_all(&png);
                    let _ = stream.flush();
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });
    (port, hits, stop)
}

pub(crate) struct FedStack {
    pub(crate) kernel: Arc<Kernel>,
    runtime: Arc<TokioRuntime>,
    pub(crate) alice_key: String,
    pub(crate) bob_key: String,
    pub(crate) local_track_id: String,
    pub(crate) art_hits: Arc<AtomicUsize>,
    art_stop: Arc<AtomicBool>,
    dir: PathBuf,
}

impl Drop for FedStack {
    fn drop(&mut self) {
        self.art_stop.store(true, Ordering::Relaxed);
        self.runtime.trigger_shutdown();
        let _ = self.kernel.wait_jobs(Duration::from_secs(5));
        let _ = fs::remove_dir_all(&self.dir);
    }
}

async fn bootstrap_users(kernel: &Arc<Kernel>, captured: &Arc<CapturedSecret>) -> (String, String) {
    let cli_ctx = Ctx::root(kernel).for_cli();
    let (scan_cmd, _) = kernel.find_command(&["scan".into()]).unwrap();
    scan_cmd(cli_ctx.clone(), Vec::new()).await.unwrap();
    let (add_user, _) = kernel.find_command(&["user".into(), "add".into()]).unwrap();
    add_user(cli_ctx.clone(), vec!["alice".into(), "--admin".into()])
        .await
        .unwrap();
    add_user(cli_ctx.clone(), vec!["bob".into()]).await.unwrap();
    let (grant, _) = kernel
        .find_command(&["user".into(), "grant".into()])
        .unwrap();
    grant(cli_ctx.clone(), vec!["bob".into(), "api.listen".into()])
        .await
        .unwrap();
    let (issue, _) = kernel
        .find_command(&["device".into(), "issue".into()])
        .unwrap();
    issue(cli_ctx.clone(), vec!["alice".into(), "desktop".into()])
        .await
        .unwrap();
    let alice_key = captured.0.lock().unwrap().take().unwrap();
    issue(cli_ctx, vec!["bob".into(), "phone".into()])
        .await
        .unwrap();
    let bob_key = captured.0.lock().unwrap().take().unwrap();
    (alice_key, bob_key)
}

impl FedStack {
    pub(crate) async fn with(tag: &str, extra_toml: &str, extra_tracks: &[&str]) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nonce = hex_encode(&timbre_edge_crypto::random_bytes::<8>().unwrap());
        let dir = std::env::temp_dir().join(format!(
            "timbre-fed-e2e-{tag}-{}-{n}-{nonce}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let music = dir.join("music");
        let data = dir.join("data");
        let album_dir = music.join("Alpha");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&album_dir).unwrap();
        let tone = include_bytes!("../../../edge/tags/tests/fixtures/tone.flac");
        for name in std::iter::once(&"tone").chain(extra_tracks) {
            fs::write(album_dir.join(format!("{name}.flac")), tone).unwrap();
        }

        let (bin, sha_hex) = build_fixture();
        let (art_port, art_hits, art_stop) = spawn_art_server();
        let art_base = format!("http://127.0.0.1:{art_port}");

        let cfg = dir.join("timbre.toml");
        fs::write(
            &cfg,
            format!(
                "[server]\ndata_dir = {:?}\n\n[library]\nroots = [{:?}]\nscan_on_start = false\nwatch = false\n\n[providers.plugins.fixture]\nbinary = {:?}\nsha256 = {:?}\nrequires_account = true\n\n[providers.plugins.fixture.env]\nTIMBRE_FIXTURE_ART_BASE = {:?}\n\n{}\n",
                data.display().to_string(),
                music.display().to_string(),
                bin.display().to_string(),
                sha_hex,
                art_base,
                extra_toml,
            ),
        )
        .unwrap();

        let fetch_override = ArtFetchPolicyOverride(FetchPolicy {
            allow_http: true,
            fetch_hosts: vec!["127.0.0.1".to_owned()],
            max_redirects: 2,
            max_bytes: 2 * 1024 * 1024,
            timeout: Duration::from_secs(5),
            idle_timeout: Duration::from_secs(5),
            allowed_ports: vec![art_port],
            allow_loopback_for_tests: true,
            ..FetchPolicy::default()
        });

        let resources = Resources::new()
            .with(Arc::new(Config::load(Some(&cfg)).unwrap()))
            .unwrap()
            .with(Arc::new(SharedDatabase::new(
                data.join("timbre.db"),
                |_, _| Ok(()),
            )))
            .unwrap()
            .with(Arc::new(fetch_override))
            .unwrap();

        let captured = Arc::new(CapturedSecret(Mutex::new(None)));
        let mut reg = modules::registry().unwrap();
        reg.provide(Arc::clone(&captured)).unwrap();
        reg.on::<DeviceIssued>(capture_secret);
        let runtime = TokioRuntime::current();
        let kernel = reg.finish_with_resources(
            Logger::stdout(LogFilter::parse("warn").unwrap_or_default()),
            Arc::clone(&runtime) as Arc<dyn Runtime>,
            resources,
        );
        kernel.check_config().unwrap();

        let (alice_key, bob_key) = bootstrap_users(&kernel, &captured).await;
        let root_ctx = Ctx::root(&kernel);
        kernel.start_jobs(&root_ctx);

        let mut stack = Self {
            kernel,
            runtime,
            alice_key,
            bob_key,
            local_track_id: String::new(),
            art_hits,
            art_stop,
            dir,
        };
        stack.wait_fixture_ready().await;
        stack
    }

    async fn wait_fixture_ready(&mut self) {
        for _ in 0..100 {
            let (st, body) = self
                .json(
                    Method::Get,
                    "/api/v1/providers",
                    &[],
                    &[("x-timbre-key", &self.alice_key)],
                    &[],
                )
                .await;
            if st == 200
                && body.pointer("/providers/0/health").and_then(|v| v.as_str()) == Some("ready")
            {
                break;
            }
            let _ = Ctx::root(&self.kernel)
                .blocking(|| std::thread::sleep(Duration::from_millis(50)))
                .await;
        }
        let (st, search) = self
            .json(
                Method::Get,
                "/api/v1/search",
                &[("q", "tone")],
                &[("x-timbre-key", &self.alice_key)],
                &[],
            )
            .await;
        assert_eq!(st, 200);
        search
            .pointer("/tracks/items/0/id")
            .unwrap()
            .as_str()
            .unwrap()
            .clone_into(&mut self.local_track_id);
    }

    pub(crate) async fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> Response {
        let matched = match self.kernel.find_route(method, path) {
            RouteMatch::Found(m) => Some(m),
            _ => None,
        }
        .unwrap();
        let req = Request {
            method,
            path: path.to_owned(),
            param: matched.param().map(str::to_owned),
            params: matched.params().to_vec(),
            query: query
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            headers: headers
                .iter()
                .map(|(k, v)| (k.to_ascii_lowercase(), v.as_bytes().to_vec()))
                .collect(),
            peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4533),
            client: IpAddr::V4(Ipv4Addr::LOCALHOST),
            from_trusted_proxy: false,
            body: if body.is_empty() {
                Body::Empty
            } else {
                Body::Bytes(body.to_vec())
            },
        };
        match self
            .kernel
            .guarded(Ctx::root(&self.kernel), &matched, &req)
            .await
        {
            Ok(auth) => auth.run(req).await.unwrap(),
            Err(denied) => denied,
        }
    }

    pub(crate) async fn json(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> (u16, Value) {
        let resp = self.send(method, path, query, headers, body).await;
        let bytes = resp.body.as_bytes().unwrap_or(&[]);
        (resp.status, serde_json::from_slice(bytes).unwrap())
    }

    pub(crate) async fn drain(body: Body) -> Vec<u8> {
        match body {
            Body::Empty => Vec::new(),
            Body::Bytes(v) => v,
            Body::Stream(mut stream) => {
                let mut out = Vec::new();
                while let Some(chunk) =
                    std::future::poll_fn(|cx| stream.as_mut().poll_chunk(cx)).await
                {
                    out.extend_from_slice(&chunk.unwrap());
                }
                out
            }
        }
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(out, "{b:02x}");
    }
    out
}
