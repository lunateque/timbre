//! Shared fake auth/directory/media ports and dispatch harness for `subsonic`.

#![expect(
    clippy::unwrap_used,
    reason = "test fixture setup failures must fail the test"
)]

mod fakes;

use fakes::{FakeActivity, FakeCatalog};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use timbre_edge_config::Config;
use timbre_edge_subsonic::serde_json::Value;
use timbre_kernel::activity::Activity;
use timbre_kernel::catalog::Catalog;
use timbre_kernel::credential::{
    Credential, CredentialKind, CredentialProvider, RejectReason, Throttle, Verdict,
};
use timbre_kernel::directory::{Directory, DirectoryDevice, DirectoryUser};
use timbre_kernel::http::{Body, Method, Request, Response};
use timbre_kernel::identity::{Identity, Permission, UserName};
use timbre_kernel::media::{
    Asset, ClientCapabilities, Media, PlaybackDecision, TargetCodec, TranscodeReason,
    TranscodeRequest, Transcoded,
};
use timbre_kernel::page::{Page, PageRequest};
use timbre_kernel::route::RouteMatch;
use timbre_kernel::testing::Shared;
use timbre_kernel::{
    BoxFuture, Ctx, Fallible, Format, Kernel, LogFilter, Logger, Port, Registry, Resources,
    ThreadRuntime, block_on,
};

struct FakeAuth;
impl CredentialProvider for FakeAuth {
    fn check(&self, _ctx: Ctx, credential: Credential) -> BoxFuture<Verdict> {
        let out = match credential {
            Credential::ApiKey(secret) => match secret.expose().as_str() {
                "alice_key" => Verdict::Recognized(Identity {
                    user: UserName::normalize("alice").unwrap(),
                    permissions: vec![timbre_edge_subsonic::LISTEN],
                }),
                "admin_key" => Verdict::Recognized(Identity {
                    user: UserName::normalize("admin").unwrap(),
                    permissions: vec![timbre_edge_subsonic::LISTEN, Permission::new("test.admin")],
                }),
                "nolisten_key" => Verdict::Recognized(Identity {
                    user: UserName::normalize("bob").unwrap(),
                    permissions: Vec::new(),
                }),
                _ => Verdict::Rejected(RejectReason::Invalid, None),
            },
            _ => Verdict::Rejected(RejectReason::Invalid, None),
        };
        Box::pin(async move { out })
    }
}

struct DenyThrottle;
impl Throttle for DenyThrottle {
    fn reserve(&self, _: &Ctx, _: IpAddr, _: Option<&UserName>) -> Option<[bool; 2]> {
        None
    }
    fn finish(
        &self,
        _: &Ctx,
        _: IpAddr,
        _: Option<&UserName>,
        _: [bool; 2],
        _: Option<RejectReason>,
    ) {
    }
}

struct FakeDirectory;
impl Port for FakeDirectory {}
impl Directory for FakeDirectory {
    fn users(&self, _: &Ctx, _: PageRequest<'_>) -> Fallible<Page<DirectoryUser>> {
        Ok(Page {
            items: vec![dir_user("admin", true), dir_user("alice", false)],
            next: None,
        })
    }
    fn user(&self, _: &Ctx, name: &UserName) -> Fallible<Option<DirectoryUser>> {
        match name.as_str() {
            "admin" => Ok(Some(dir_user("admin", true))),
            "alice" => Ok(Some(dir_user("alice", false))),
            _ => Ok(None),
        }
    }
    fn devices(
        &self,
        _: &Ctx,
        _: &UserName,
        _: PageRequest<'_>,
    ) -> Fallible<Page<DirectoryDevice>> {
        Ok(Page {
            items: Vec::new(),
            next: None,
        })
    }
    fn owner_of_device(&self, _: &Ctx, _: &str) -> Fallible<Option<UserName>> {
        Ok(None)
    }
}

fn dir_user(name: &str, admin: bool) -> DirectoryUser {
    DirectoryUser {
        name: UserName::normalize(name).unwrap(),
        admin,
        permissions: vec![timbre_edge_subsonic::LISTEN],
        created: UNIX_EPOCH,
    }
}

struct FakeMedia(Mutex<Vec<TranscodeRequest>>);
impl Port for FakeMedia {}
impl Media for FakeMedia {
    fn open(&self, _: &Ctx, _: &str) -> BoxFuture<Fallible<Box<dyn Asset>>> {
        unreachable!()
    }
    fn transcode(&self, _: &Ctx, req: TranscodeRequest) -> BoxFuture<Fallible<Transcoded>> {
        self.0.lock().unwrap().push(req);
        Box::pin(async {
            Ok(Transcoded {
                mime: "audio/ogg",
                content_length: Some(128),
                body: None,
            })
        })
    }
    fn decide(
        &self,
        _: &Ctx,
        _: &str,
        _: ClientCapabilities,
    ) -> BoxFuture<Fallible<PlaybackDecision>> {
        Box::pin(async {
            Ok(PlaybackDecision::Transcode {
                codec: TargetCodec::Opus,
                container: "ogg",
                bitrate_kbps: 128,
                sample_rate: 48_000,
                channels: 2,
                reason: TranscodeReason::UnsupportedContainer,
            })
        })
    }
}

pub(crate) fn build_kernel(toml: &str, throttled: bool) -> Arc<Kernel> {
    let dir = std::env::temp_dir().join(format!(
        "timbre-subsonic-beh-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = dir.join("timbre.toml");
    std::fs::write(&cfg, toml).unwrap();
    let resources = Resources::new()
        .with(Arc::new(Config::load(Some(&cfg)).unwrap()))
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);

    let reg = Registry::new()
        .module("subsonic", timbre_subsonic::register)
        .unwrap()
        .module("test", |r| {
            r.credential_provider(CredentialKind::ApiKey, Arc::new(FakeAuth))?;
            r.provide::<dyn Directory>(Arc::new(FakeDirectory))?;
            r.provide::<dyn Activity>(Arc::new(FakeActivity))?;
            r.provide::<dyn Catalog>(Arc::new(FakeCatalog))?;
            r.provide::<dyn Media>(Arc::new(FakeMedia(Mutex::new(Vec::new()))))?;
            if throttled {
                r.throttle(Arc::new(DenyThrottle))?;
            }
            Ok(())
        })
        .unwrap();
    let kernel = reg.finish_with_resources(
        Logger::new(
            LogFilter::default(),
            Format::Json,
            Box::new(Shared::default()),
            SystemTime::now,
        ),
        Arc::new(ThreadRuntime::new()),
        resources,
    );
    kernel.check_config().unwrap();
    kernel
}

pub(crate) fn dispatch_raw(
    kernel: &Arc<Kernel>,
    method: Method,
    path: &str,
    query: &[(&str, &str)],
    body: Vec<u8>,
) -> Response {
    let req = Request {
        method,
        path: path.to_owned(),
        param: None,
        query: query
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect(),
        headers: Vec::new(),
        peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4533),
        client: IpAddr::V4(Ipv4Addr::LOCALHOST),
        body: if body.is_empty() {
            Body::Empty
        } else {
            Body::Bytes(body)
        },
    };
    let matched = match kernel.find_route(method, path) {
        RouteMatch::Found(matched) => Some(matched),
        _ => None,
    }
    .unwrap();
    match block_on(kernel.guarded(Ctx::root(kernel), &matched, &req)) {
        Ok(auth) => block_on(auth.run(req)).unwrap(),
        Err(denied) => denied,
    }
}

pub(crate) fn dispatch(
    kernel: &Arc<Kernel>,
    method: Method,
    path: &str,
    query: &[(&str, &str)],
    body: Vec<u8>,
) -> (u16, Value) {
    let resp = dispatch_raw(kernel, method, path, query, body);
    let bytes = resp.body.as_bytes().unwrap_or(&[]);
    let json: Value = timbre_edge_subsonic::serde_json::from_slice(bytes).unwrap();
    (resp.status, json)
}
