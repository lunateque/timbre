//! End-to-end tests for `RemoteArtwork` (`pa~<32-hex>`): user-scoped cache
//! miss authorization, plugin `art.url` resolution, SSRF-policy HTTP fetch,
//! JPEG decode/re-encode + `?size=` resize, and shared disk cache hit serving.

use crate::ArtFetchPolicyOverride;
use crate::tests::{TempDir, build_fixture};
use std::io::{Read as _, Write as _};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;
use timbre_edge_config::Config;
use timbre_edge_fetch::FetchPolicy;
use timbre_edge_image::{Limits, decode};
use timbre_edge_runtime::TokioRuntime;
use timbre_edge_sqlite::SharedDatabase;
use timbre_kernel::artwork::ImageBody;
use timbre_kernel::credential::{
    Credential, CredentialKind, CredentialProvider, RejectReason, Verdict,
};
use timbre_kernel::entity::{ArtId, ProviderId};
use timbre_kernel::guard::{Denial, Extraction, Guard};
use timbre_kernel::http::{Body, Method, Request, Response};
use timbre_kernel::identity::{Identity, Permission, UserName};
use timbre_kernel::providers::SearchQuery as Q;
use timbre_kernel::providers::{LinkCompletion, Providers, RemoteArtwork};
use timbre_kernel::route::RouteMatch;
use timbre_kernel::testing::Shared;
use timbre_kernel::{
    BoxFuture, Ctx, Fallible, Format, LogFilter, Logger, Registry, Resources, Runtime, Secret,
};

const TEST_PERM: Permission = Permission::new("providers.test_art");

struct BearerUsers;

impl CredentialProvider for BearerUsers {
    fn check(&self, _ctx: Ctx, credential: Credential) -> BoxFuture<Verdict> {
        Box::pin(async move {
            let Credential::Bearer(tok) = credential else {
                return Verdict::Rejected(RejectReason::Invalid, None);
            };
            let Some(user) = UserName::parse_canonical(tok.expose()) else {
                return Verdict::Rejected(RejectReason::Invalid, None);
            };
            Verdict::Recognized(Identity {
                user,
                permissions: vec![TEST_PERM],
                device: None,
            })
        })
    }
}

fn extract_bearer(req: &Request) -> Extraction {
    let Some(raw) = req.header("authorization") else {
        return Extraction::None;
    };
    let Ok(text) = std::str::from_utf8(raw) else {
        return Extraction::None;
    };
    let Some(tok) = text.strip_prefix("Bearer ") else {
        return Extraction::None;
    };
    Extraction::One(Credential::Bearer(Secret::new(tok.to_owned())))
}

fn deny_test(_ctx: &Ctx, _req: &Request, _denial: Denial) -> Response {
    Response::new(401)
}

fn art_route(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let Some(raw) = req.param_named("id") else {
            return Ok(Response::new(400));
        };
        let Ok(ArtId::Remote(hash)) = ArtId::parse(raw) else {
            return Ok(Response::new(400));
        };
        let size = req
            .query
            .iter()
            .find(|(k, _)| k == "size")
            .and_then(|(_, v)| v.parse::<u32>().ok());
        let remote = ctx
            .ports()
            .get::<dyn RemoteArtwork>()
            .expect("RemoteArtwork");
        match remote.image(&ctx, &hash, size).await {
            Ok(img) => {
                let ImageBody::Bytes(bytes) = img.body else {
                    return Ok(Response::new(500));
                };
                Ok(Response::new(200)
                    .with_header("content-type", img.mime.as_bytes())
                    .with_header("etag", img.etag.as_bytes())
                    .with_body(Body::Bytes(bytes)))
            }
            Err(err) => Ok(Response::new(err.status())),
        }
    })
}

async fn call_art(
    kernel: &Arc<timbre_kernel::Kernel>,
    user: &str,
    art_wire: &str,
    size: Option<u32>,
) -> Response {
    let path = format!("/test-art/{art_wire}");
    let query = size.map_or_default(|s| vec![("size".to_owned(), s.to_string())]);
    let req = Request {
        method: Method::Get,
        path: path.clone(),
        param: None,
        params: Vec::new(),
        query,
        headers: vec![(
            "authorization".to_owned(),
            format!("Bearer {user}").into_bytes(),
        )],
        peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1),
        client: IpAddr::V4(Ipv4Addr::LOCALHOST),
        from_trusted_proxy: false,
        body: Body::Empty,
    };
    let RouteMatch::Found(matched) = kernel.find_route(Method::Get, &path) else {
        panic!("route must match");
    };
    let mut req = req;
    req.param = matched.param().map(str::to_owned);
    req.params = matched
        .params()
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let ctx = Ctx::root(kernel);
    let Ok(auth) = kernel.guarded(ctx, &matched, &req).await else {
        panic!("expected authorized");
    };
    auth.run(req).await.expect("handler ok")
}

fn make_png(width: u32, height: u32) -> Vec<u8> {
    let mut raw = Vec::new();
    for y in 0..height {
        raw.push(0);
        for x in 0..width {
            let r = u8::try_from((x * 7) % 256).unwrap_or(0);
            let g = u8::try_from((y * 11) % 256).unwrap_or(0);
            raw.extend_from_slice(&[r, g, 180]);
        }
    }
    let zlib = zlib_stored(&raw);
    let mut png = Vec::from(b"\x89PNG\r\n\x1a\n".as_slice());
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]);
    push_png_chunk(&mut png, *b"IHDR", &ihdr);
    push_png_chunk(&mut png, *b"IDAT", &zlib);
    push_png_chunk(&mut png, *b"IEND", &[]);
    png
}

fn push_png_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    let len = u32::try_from(data.len()).unwrap_or(0);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let mut crc_in = Vec::with_capacity(4 + data.len());
    crc_in.extend_from_slice(&kind);
    crc_in.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_in).to_be_bytes());
}

fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x78, 0x01, 0x01];
    let len = u16::try_from(data.len()).expect("small png payload");
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&(!len).to_le_bytes());
    out.extend_from_slice(data);
    let (mut s1, mut s2) = (1_u32, 0_u32);
    for &b in data {
        s1 = (s1 + u32::from(b)) % 65_521;
        s2 = (s2 + s1) % 65_521;
    }
    out.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());
    out
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffff_u32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn spawn_art_server(png: Vec<u8>) -> (u16, Arc<AtomicUsize>, Arc<AtomicBool>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind art server");
    let port = listener.local_addr().expect("addr").port();
    listener.set_nonblocking(true).expect("nonblocking");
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

fn register_test_auth(reg: &mut Registry) -> Fallible {
    reg.permission(TEST_PERM, "Test remote art")?;
    reg.credential_provider(CredentialKind::Bearer, Arc::new(BearerUsers))?;
    reg.route(
        Method::Get,
        "/test-art/{id}",
        Guard::Requires {
            permission: TEST_PERM,
            extract: extract_bearer,
            deny: deny_test,
            form_credentials: false,
        },
        art_route,
    )
}

async fn assert_art_authorization_and_resize(
    kernel: &Arc<timbre_kernel::Kernel>,
    art_wire: &str,
    hits: &AtomicUsize,
) {
    let limits = Limits {
        max_dimension: 512,
        max_bytes: 1024 * 1024,
    };
    let bob_miss = call_art(kernel, "bob", art_wire, None).await;
    assert_eq!(bob_miss.status, 404);
    assert_eq!(hits.load(Ordering::SeqCst), 0);

    let orig = call_art(kernel, "alice", art_wire, None).await;
    assert_eq!(orig.status, 200);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let dec_orig = decode(orig.body.as_bytes().expect("orig bytes"), limits).expect("valid jpeg");
    assert_eq!(dec_orig.dimensions(), (48, 48));

    let thumb = call_art(kernel, "alice", art_wire, Some(16)).await;
    assert_eq!(thumb.status, 200);
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    let dec_thumb =
        decode(thumb.body.as_bytes().expect("thumb bytes"), limits).expect("valid jpeg");
    assert_eq!(dec_thumb.dimensions(), (16, 16));

    let bob_hit = call_art(kernel, "bob", art_wire, Some(16)).await;
    assert_eq!(bob_hit.status, 200);
    assert_eq!(bob_hit.body.as_bytes(), thumb.body.as_bytes());
    assert_eq!(hits.load(Ordering::SeqCst), 1);
}

#[test]
fn remote_art_enforces_account_on_miss_resizes_and_serves_cached_hits_to_other_users() {
    let (bin, sha256) = build_fixture();
    let (port, hits, stop) = spawn_art_server(make_png(48, 48));

    let dir = TempDir::new("remote-art");
    let db_path = dir.path().join("timbre.db");
    let art_base = format!("http://127.0.0.1:{port}");
    let toml = format!(
        "[server]\ndata_dir = {:?}\n\n[providers.plugins.fixture]\nbinary = {:?}\nsha256 = {:?}\nrequires_account = true\n\n[providers.plugins.fixture.env]\nTIMBRE_FIXTURE_ART_BASE = {:?}\n",
        dir.path().display().to_string(),
        bin.display().to_string(),
        sha256,
        art_base
    );
    let config = Config::parse_str_without_env("test.toml", &toml).expect("parse config");
    let fetch_override = ArtFetchPolicyOverride(FetchPolicy {
        allow_http: true,
        fetch_hosts: vec!["127.0.0.1".to_owned()],
        max_redirects: 2,
        max_bytes: 2 * 1024 * 1024,
        timeout: Duration::from_secs(5),
        idle_timeout: Duration::from_secs(5),
        allowed_ports: vec![port],
        allow_loopback_for_tests: true,
        ..FetchPolicy::default()
    });

    TokioRuntime::block_on(async move {
        let runtime = TokioRuntime::current();
        let reg = Registry::new()
            .module("providers", crate::register)
            .expect("register")
            .module("testauth", register_test_auth)
            .expect("test auth");
        let res = Resources::new()
            .with(Arc::new(config))
            .expect("config")
            .with(Arc::new(SharedDatabase::new(db_path, |_, _| Ok(()))))
            .expect("db")
            .with(Arc::new(fetch_override))
            .expect("fetch override");
        let logger = Logger::new(
            LogFilter::parse("warn").unwrap_or_default(),
            Format::Json,
            Box::new(Shared::default()),
            timbre_kernel::testing::fixed,
        );
        let kernel = reg.finish_with_resources(logger, runtime.clone() as Arc<dyn Runtime>, res);
        kernel.check_config().expect("config check");
        let root_ctx = Ctx::root(&kernel);

        let holder = crate::state(&root_ctx).expect("state");
        let core = holder.core();
        core.supervisor.start_all(&core, &root_ctx).await;

        let providers = root_ctx.ports().get::<dyn Providers>().expect("Providers");
        let alice = UserName::parse_canonical("alice").expect("alice");
        let fixture = ProviderId::parse("fixture").expect("fixture");

        providers
            .complete_link(
                &root_ctx,
                &alice,
                &fixture,
                LinkCompletion {
                    method: "oauth_pkce".to_owned(),
                    secret: Secret::new("tok".to_owned()),
                    state: None,
                },
            )
            .await
            .expect("link alice");
        let search = providers
            .search(&root_ctx, &alice, &fixture, Q::any_kind("q"), 5, 0)
            .await
            .expect("search");
        let art_wire = search.items.items[0]
            .snapshot
            .art_id
            .as_deref()
            .expect("art_id");
        assert_art_authorization_and_resize(&kernel, art_wire, &hits).await;
        core.supervisor.shutdown_all().await;
    })
    .expect("tokio");
    stop.store(true, Ordering::Relaxed);
}
