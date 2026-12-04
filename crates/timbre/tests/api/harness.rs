//! Shared full-stack harness for `crates/timbre/tests/api`.

#![expect(
    clippy::unwrap_used,
    reason = "integration fixture setup failures must fail the test"
)]

#[path = "../../src/modules.rs"]
pub(crate) mod modules;

use std::fmt::Write as _;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use timbre_edge_api::serde_json::{self, Value};
use timbre_edge_config::Config;
use timbre_edge_sqlite::SharedDatabase;
use timbre_kernel::http::{Body, Method, Request, Response};
use timbre_kernel::route::RouteMatch;
use timbre_kernel::signals::{AccessDenied, DeviceIssued};
use timbre_kernel::{
    Ctx, Fallible, Kernel, LogFilter, Logger, Port, Resources, ThreadRuntime, block_on,
};

struct CapturedSecret(std::sync::Mutex<Option<String>>);
impl Port for CapturedSecret {}

struct CapturedDenials(std::sync::Mutex<Vec<(IpAddr, String, String)>>);
impl Port for CapturedDenials {}

#[expect(
    clippy::unnecessary_wraps,
    reason = "signature is Handler<AccessDenied>"
)]
fn capture_denial(ctx: &Ctx, sig: &AccessDenied) -> Fallible {
    if let Some(slot) = ctx.ports().get::<CapturedDenials>() {
        slot.0.lock().unwrap().push((
            sig.client,
            sig.user.as_str().to_owned(),
            sig.permission.as_str().to_owned(),
        ));
    }
    Ok(())
}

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

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(crate) struct ApiStack {
    pub(crate) kernel: Arc<Kernel>,
    pub(crate) alice_key: Option<String>,
    pub(crate) bob_key: Option<String>,
    denials: Arc<CapturedDenials>,
    // Declared last so `kernel` closes SQLite handles before temp cleanup on Windows.
    _dir: TempDir,
}

impl ApiStack {
    pub(crate) fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let nonce = hex_encode(&timbre_edge_crypto::random_bytes::<8>().unwrap());
        let dir = std::env::temp_dir().join(format!(
            "timbre-api-e2e-{tag}-{}-{n}-{nonce}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        let music = dir.join("music");
        let data = dir.join("data");
        let album_dir = music.join("Alpha");
        fs::create_dir_all(&data).unwrap();
        fs::create_dir_all(&album_dir).unwrap();

        // Audio fixture with Cyrillic yo in its filename + Enhanced LRC with untagged leading text.
        fs::write(
            album_dir.join("Ёлка.flac"),
            include_bytes!("../../../edge/tags/tests/fixtures/tone.flac"),
        )
        .unwrap();
        fs::write(
            album_dir.join("cover.png"),
            include_bytes!("../../../edge/tags/tests/fixtures/cover.png"),
        )
        .unwrap();
        fs::write(
            album_dir.join("Ёлка.lrc"),
            b"[00:00.50] Lead <00:00.80>word\n",
        )
        .unwrap();

        let cfg = dir.join("timbre.toml");
        fs::write(
            &cfg,
            format!(
                "[server]\ndata_dir = '{}'\n[library]\nroots = ['{}']\nscan_on_start = false\nwatch = false\n",
                data.display(),
                music.display()
            ),
        )
        .unwrap();

        let resources = Resources::new()
            .with(Arc::new(Config::load(Some(&cfg)).unwrap()))
            .unwrap()
            .with(Arc::new(SharedDatabase::new(
                data.join("timbre.db"),
                |_, _| Ok(()),
            )))
            .unwrap();

        let captured = Arc::new(CapturedSecret(std::sync::Mutex::new(None)));
        let denials = Arc::new(CapturedDenials(std::sync::Mutex::new(Vec::new())));
        let mut reg = modules::registry().unwrap();
        reg.provide(Arc::clone(&captured)).unwrap();
        reg.provide(Arc::clone(&denials)).unwrap();
        reg.on::<DeviceIssued>(capture_secret);
        reg.on::<AccessDenied>(capture_denial);
        let kernel = reg.finish_with_resources(
            Logger::stdout(LogFilter::default()),
            Arc::new(ThreadRuntime::new()),
            resources,
        );
        kernel.check_config().unwrap();
        let ctx = Ctx::root(&kernel).for_cli();

        if let Some((scan_cmd, _)) = kernel.find_command(&["scan".into()]) {
            block_on(scan_cmd(ctx.clone(), Vec::new())).unwrap();
        }
        let mut alice_key = None;
        let mut bob_key = None;
        if let Some((add_user, _)) = kernel.find_command(&["user".into(), "add".into()]) {
            block_on(add_user(
                ctx.clone(),
                vec!["alice".into(), "--admin".into()],
            ))
            .unwrap();
            block_on(add_user(ctx.clone(), vec!["bob".into()])).unwrap();
        }
        if let Some((grant, _)) = kernel.find_command(&["user".into(), "grant".into()])
            && matches!(
                kernel.find_route(Method::Get, "/api/v1/capabilities"),
                RouteMatch::Found(_)
            )
        {
            let _ = block_on(grant(ctx.clone(), vec!["bob".into(), "api.listen".into()]));
        }
        if let Some((issue, _)) = kernel.find_command(&["device".into(), "issue".into()]) {
            block_on(issue(ctx.clone(), vec!["alice".into(), "desktop".into()])).unwrap();
            alice_key = captured.0.lock().unwrap().take();
            block_on(issue(ctx, vec!["bob".into(), "phone".into()])).unwrap();
            bob_key = captured.0.lock().unwrap().take();
        }

        Self {
            kernel,
            alice_key,
            bob_key,
            denials,
            _dir: TempDir(dir),
        }
    }

    pub(crate) fn access_denials(&self) -> Vec<(IpAddr, String, String)> {
        self.denials.0.lock().unwrap().clone()
    }

    pub(crate) fn has_route(&self, method: Method, path: &str) -> bool {
        matches!(self.kernel.find_route(method, path), RouteMatch::Found(_))
    }

    pub(crate) fn send(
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
        match block_on(self.kernel.guarded(Ctx::root(&self.kernel), &matched, &req)) {
            Ok(auth) => block_on(auth.run(req)).unwrap(),
            Err(denied) => denied,
        }
    }

    pub(crate) fn json(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        headers: &[(&str, &str)],
        body: &[u8],
    ) -> (u16, Value) {
        let resp = self.send(method, path, query, headers, body);
        let bytes = resp.body.as_bytes().unwrap_or(&[]);
        (resp.status, serde_json::from_slice(bytes).unwrap())
    }
}

pub(crate) fn drain(body: Body) -> Vec<u8> {
    match body {
        Body::Empty => Vec::new(),
        Body::Bytes(v) => v,
        Body::Stream(mut stream) => {
            let mut out = Vec::new();
            while let Some(chunk) =
                block_on(std::future::poll_fn(|cx| stream.as_mut().poll_chunk(cx)))
            {
                out.extend_from_slice(&chunk.unwrap());
            }
            out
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
