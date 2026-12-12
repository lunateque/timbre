//! Full stack on the tokio runtime with every module, a loopback-only radio
//! fetch policy and two users: `alice` (admin) and `bob` (listener).

#[path = "../../src/modules.rs"]
pub(crate) mod modules;

use std::fs;
use std::future::{Future, poll_fn};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::pin::{Pin, pin};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::Poll;
use std::time::{Duration, Instant};
use timbre_edge_api::serde_json::{self, Value};
use timbre_edge_config::Config;
use timbre_edge_fetch::FetchPolicy;
use timbre_edge_runtime::TokioRuntime;
use timbre_edge_sqlite::SharedDatabase;
use timbre_kernel::http::{Body, Chunks, Method, Request, Response};
use timbre_kernel::route::RouteMatch;
use timbre_kernel::signals::DeviceIssued;
use timbre_kernel::{Ctx, Fallible, Kernel, LogFilter, Logger, Port, Resources, Runtime};
use timbre_radio::RadioFetchPolicyOverride;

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

pub(crate) struct Stack {
    pub(crate) kernel: Arc<Kernel>,
    runtime: Arc<TokioRuntime>,
    pub(crate) alice: String,
    pub(crate) bob: String,
    dir: PathBuf,
}

impl Drop for Stack {
    fn drop(&mut self) {
        self.runtime.trigger_shutdown();
        let _ = self.kernel.wait_jobs(Duration::from_secs(5));
        let _ = fs::remove_dir_all(&self.dir);
    }
}

async fn run_command(kernel: &Arc<Kernel>, words: &[&str], args: &[&str]) {
    let words: Vec<String> = words.iter().map(|w| (*w).to_owned()).collect();
    let (command, _) = kernel.find_command(&words).unwrap();
    let args = args.iter().map(|a| (*a).to_owned()).collect();
    command(Ctx::root(kernel).for_cli(), args).await.unwrap();
}

impl Stack {
    pub(crate) async fn new(tag: &str, upstream_port: u16, radio_toml: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("timbre-radio-e2e-{tag}-{}-{n}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let data = dir.join("data");
        fs::create_dir_all(&data).unwrap();
        let cfg = dir.join("timbre.toml");
        fs::write(
            &cfg,
            format!(
                "[server]\ndata_dir = {:?}\n\n[radio]\n{radio_toml}\n",
                data.display().to_string()
            ),
        )
        .unwrap();

        let policy = RadioFetchPolicyOverride(FetchPolicy {
            allow_http: true,
            any_public_host: true,
            // A loopback connect on a loaded Windows host can wait seconds
            // on SYN retransmits; these tests are not about upstream latency.
            timeout: Duration::from_secs(30),
            idle_timeout: Duration::from_secs(30),
            allowed_ports: vec![upstream_port],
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
            .with(Arc::new(policy))
            .unwrap();

        let captured = Arc::new(CapturedSecret(Mutex::new(None)));
        let mut registry = modules::registry().unwrap();
        registry.provide(Arc::clone(&captured)).unwrap();
        registry.on::<DeviceIssued>(capture_secret);
        let runtime = TokioRuntime::current();
        let kernel = registry.finish_with_resources(
            Logger::stdout(LogFilter::parse("warn").unwrap_or_default()),
            Arc::clone(&runtime) as Arc<dyn Runtime>,
            resources,
        );
        kernel.check_config().unwrap();

        run_command(&kernel, &["user", "add"], &["alice", "--admin"]).await;
        run_command(&kernel, &["user", "add"], &["bob"]).await;
        run_command(&kernel, &["user", "grant"], &["bob", "api.listen"]).await;
        run_command(&kernel, &["user", "grant"], &["bob", "subsonic.listen"]).await;
        run_command(&kernel, &["device", "issue"], &["alice", "desktop"]).await;
        let alice = captured.0.lock().unwrap().take().unwrap();
        run_command(&kernel, &["device", "issue"], &["bob", "phone"]).await;
        let bob = captured.0.lock().unwrap().take().unwrap();
        kernel.start_jobs(&Ctx::root(&kernel));

        Self {
            kernel,
            runtime,
            alice,
            bob,
            dir,
        }
    }

    pub(crate) async fn send(
        &self,
        method: Method,
        path: &str,
        query: &[(&str, &str)],
        key: &str,
        body: &[u8],
    ) -> Response {
        let RouteMatch::Found(matched) = self.kernel.find_route(method, path) else {
            panic!("no route for {path}");
        };
        let mut headers = Vec::new();
        if !key.is_empty() {
            headers.push(("x-timbre-key".to_owned(), key.as_bytes().to_vec()));
        }
        if !body.is_empty() {
            headers.push(("content-type".to_owned(), b"application/json".to_vec()));
        }
        let req = Request {
            method,
            path: path.to_owned(),
            param: matched.param().map(str::to_owned),
            params: matched.params().to_vec(),
            query: query
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            headers,
            peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 40000),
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
            Ok(authorized) => authorized.run(req).await.unwrap(),
            Err(denied) => denied,
        }
    }

    pub(crate) async fn json(
        &self,
        method: Method,
        path: &str,
        key: &str,
        body: Option<Value>,
    ) -> (u16, Value) {
        let bytes = body.map_or_else(Vec::new, |b| serde_json::to_vec(&b).unwrap());
        let resp = self.send(method, path, &[], key, &bytes).await;
        let value = resp
            .body
            .as_bytes()
            .filter(|b| !b.is_empty())
            .map_or(Value::Null, |b| serde_json::from_slice(b).unwrap());
        (resp.status, value)
    }

    /// An OpenSubsonic call authenticated with `apiKey`.
    pub(crate) async fn rest(&self, method: &str, key: &str, params: &[(&str, &str)]) -> Response {
        let mut query = vec![("apiKey", key)];
        query.extend_from_slice(params);
        query.push(("f", "json"));
        self.send(Method::Get, &format!("/rest/{method}"), &query, "", &[])
            .await
    }

    /// Wait on a blocking thread so the tokio workers keep running.
    pub(crate) async fn sleep(&self, duration: Duration) {
        let _ = Ctx::root(&self.kernel)
            .blocking(move || std::thread::sleep(duration))
            .await;
    }

    /// Poll `check` every 20 ms until it holds or `limit` passes.
    pub(crate) async fn eventually(&self, limit: Duration, check: impl Fn() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < limit {
            if check() {
                return true;
            }
            self.sleep(Duration::from_millis(20)).await;
        }
        check()
    }

    /// `future`, or `None` once `limit` passed.
    pub(crate) async fn within<T>(
        &self,
        limit: Duration,
        future: impl Future<Output = T>,
    ) -> Option<T> {
        // The timer sleeps in slices so a finished wait does not keep a
        // blocking thread, and with it the runtime's shutdown, busy.
        let done = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&done);
        let mut timer = Ctx::root(&self.kernel).blocking(move || {
            let start = Instant::now();
            while start.elapsed() < limit && !flag.load(Ordering::Acquire) {
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        let mut future = pin!(future);
        let outcome = poll_fn(|cx| {
            if let Poll::Ready(value) = future.as_mut().poll(cx) {
                return Poll::Ready(Some(value));
            }
            timer.as_mut().poll(cx).map(|_| None)
        })
        .await;
        done.store(true, Ordering::Release);
        outcome
    }
}

/// Read from a streaming body until at least `want` bytes arrived.
pub(crate) async fn read_at_least(
    body: &mut Pin<Box<dyn Chunks + Send + Sync>>,
    want: usize,
) -> Vec<u8> {
    let mut out = Vec::new();
    while out.len() < want {
        match poll_fn(|cx| body.as_mut().poll_chunk(cx)).await {
            Some(Ok(chunk)) => out.extend_from_slice(&chunk),
            Some(Err(err)) => panic!("stream failed: {err:?}"),
            None => break,
        }
    }
    out
}
