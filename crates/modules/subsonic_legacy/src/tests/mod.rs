//! Unit and module tests for `timbre-subsonic_legacy`.

mod device_cap;
mod fakes;
mod keyfile;
mod provider;
mod routes;
mod xml;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use timbre_edge_config::Config;
use timbre_edge_sqlite::SharedDatabase;
use timbre_kernel::activity::Activity;
use timbre_kernel::catalog::Catalog;
use timbre_kernel::directory::Directory;
use timbre_kernel::http::{Body, Method, Request, Response};
use timbre_kernel::testing::{Shared, fixed};
use timbre_kernel::{
    Ctx, Fallible, Format, Kernel, LogFilter, Logger, Registry, Resources, RouteMatch,
    ThreadRuntime, block_on,
};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(1);

pub(super) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub(super) fn new(label: &str) -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "timbre-subsonic-legacy-{label}-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create test temp dir");
        Self { path }
    }

    pub(super) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub(super) struct Harness {
    pub(super) dir: TempDir,
    pub(super) kernel: Arc<Kernel>,
    pub(super) logs: Shared,
}

impl Harness {
    pub(super) fn ctx(&self) -> Ctx {
        Ctx::root(&self.kernel)
    }

    pub(super) fn key_path(&self) -> PathBuf {
        self.dir.path().join("subsonic_legacy.key")
    }
}

fn prepare_test_dir(_ctx: &Ctx, path: &Path) -> Fallible {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            crate::failures::LegacyFailure::KeyIo {
                reason: error.to_string(),
            }
            .boxed()
        })?;
    }
    Ok(())
}

pub(super) fn build_harness(
    label: &str,
    extra_toml: &str,
    directory: Option<Arc<dyn Directory>>,
    catalog: Option<Arc<dyn Catalog>>,
    activity: Option<Arc<dyn Activity>>,
) -> Harness {
    let dir = TempDir::new(label);
    let data_dir = dir.path().display().to_string().replace('\\', "/");
    let config_text = format!("[server]\ndata_dir = \"{data_dir}\"\n{extra_toml}\n");
    let config_path = dir.path().join("timbre.toml");
    std::fs::write(&config_path, config_text).expect("write test config");
    let config = Config::load(Some(&config_path)).expect("load test config");

    let mut registry = Registry::new()
        .module("subsonic_legacy", crate::register)
        .expect("register subsonic_legacy");
    if let Some(port) = directory {
        registry.provide::<dyn Directory>(port).expect("directory");
    }
    if let Some(port) = catalog {
        registry.provide::<dyn Catalog>(port).expect("catalog");
    }
    if let Some(port) = activity {
        registry.provide::<dyn Activity>(port).expect("activity");
    }

    let db_path = dir.path().join("timbre.db");
    let resources = Resources::new()
        .with(Arc::new(config))
        .expect("config resource")
        .with(Arc::new(SharedDatabase::new(db_path, prepare_test_dir)))
        .expect("db resource");

    let logs = Shared::default();
    let logger = Logger::new(
        LogFilter::default(),
        Format::Json,
        Box::new(logs.clone()),
        fixed,
    );
    let kernel = registry.finish_with_resources(logger, Arc::new(ThreadRuntime::new()), resources);
    kernel.check_config().expect("check_config");

    Harness { dir, kernel, logs }
}

pub(super) fn dispatch(
    kernel: &Arc<Kernel>,
    method: Method,
    path: &str,
    query: &[(&str, &str)],
) -> Response {
    let RouteMatch::Found(matched) = kernel.find_route(method, path) else {
        panic!("route {method:?} {path} must exist");
    };
    let request = Request {
        method,
        path: path.to_owned(),
        param: matched.param().map(str::to_owned),
        params: matched.params().to_vec(),
        query: query
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        headers: Vec::new(),
        peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4533),
        client: IpAddr::V4(Ipv4Addr::LOCALHOST),
        from_trusted_proxy: false,
        body: Body::Empty,
    };
    let ctx = Ctx::root(kernel);
    block_on(async {
        match kernel.guarded(ctx, &matched, &request).await {
            Ok(authorized) => authorized.run(request).await.expect("handler ok"),
            Err(denial) => denial,
        }
    })
}

pub(super) fn body_text(response: &Response) -> String {
    let bytes = response.body.as_bytes().expect("in-memory response body");
    String::from_utf8(bytes.to_vec()).expect("utf-8 body")
}
