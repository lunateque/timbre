//! Unit and real `provider-fixture` integration tests for `timbre-providers`.

use crate::failures::VAULT_UNAVAILABLE;
use crate::vault::Vault;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use timbre_edge_config::Config;
use timbre_edge_plugin::checksum::hash_file_sync;
use timbre_edge_runtime::TokioRuntime;
use timbre_edge_sqlite::SharedDatabase;
use timbre_kernel::entity::{ArtId, Delivery, EntityKind, EntityRef, ProviderId};
use timbre_kernel::http::Chunks;
use timbre_kernel::identity::UserName;
use timbre_kernel::media::ByteSpan;
use timbre_kernel::providers::{
    LinkCompletion, LinkStart, Opened, Providers, SearchQuery, StreamHead,
};
use timbre_kernel::signals::ProviderUnlinked;
use timbre_kernel::testing::Shared;
use timbre_kernel::{
    Ctx, Format, LogFilter, Logger, Registry, Resources, Runtime, Secret, ThreadRuntime,
};

pub(crate) struct TempDir(PathBuf);

impl TempDir {
    pub(crate) fn new(label: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "timbre-providers-test-{label}-{}-{n}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create temp dir");
        Self(dir)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub(crate) fn build_fixture() -> (PathBuf, String) {
    static BUILT: OnceLock<(PathBuf, String)> = OnceLock::new();
    BUILT
        .get_or_init(|| {
            let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
            let root = manifest_dir
                .parent()
                .and_then(|p| p.parent())
                .and_then(|p| p.parent())
                .expect("workspace root");
            let manifest = root.join("plugin-sdk").join("Cargo.toml");
            let status = Command::new(env!("CARGO"))
                .args([
                    "build",
                    "--manifest-path",
                    manifest.to_str().expect("utf8 manifest"),
                    "--bin",
                    "provider-fixture",
                    "--locked",
                ])
                .status()
                .expect("spawn cargo build");
            assert!(status.success(), "provider-fixture build failed");
            let bin = root
                .join("plugin-sdk")
                .join("target")
                .join("debug")
                .join(format!("provider-fixture{}", std::env::consts::EXE_SUFFIX));
            let digest = hash_file_sync(&bin).expect("hash fixture");
            let mut hex = String::with_capacity(64);
            for b in digest {
                use std::fmt::Write as _;
                let _ = write!(hex, "{b:02x}");
            }
            (bin, hex)
        })
        .clone()
}

fn fixture_pattern_byte(pos: u64) -> u8 {
    let mixed = (pos ^ (pos >> 8) ^ (pos >> 16))
        .wrapping_mul(31)
        .wrapping_add(17);
    let [low, ..] = mixed.to_le_bytes();
    low
}

async fn drain_chunks(mut body: std::pin::Pin<Box<dyn Chunks + Send + Sync>>) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(chunk) = std::future::poll_fn(|cx| body.as_mut().poll_chunk(cx)).await {
        out.extend_from_slice(&chunk.expect("stream chunk"));
    }
    out
}

#[test]
fn vault_cas_prevents_stale_overwrite_and_unlink_resurrection_and_degrades_on_lost_key() {
    let dir = TempDir::new("vault");
    let db_path = dir.path().join("timbre.db");
    let key_path = dir.path().join("providers.key");

    let reg = Registry::new()
        .module("providers", crate::register)
        .expect("register");
    let res = Resources::new()
        .with(Arc::new(SharedDatabase::new(db_path, |_, _| Ok(()))))
        .expect("db resource");
    let logger = Logger::new(
        LogFilter::parse("warn").unwrap_or_default(),
        Format::Json,
        Box::new(Shared::default()),
        timbre_kernel::testing::fixed,
    );
    let kernel = reg.finish_with_resources(logger, Arc::new(ThreadRuntime::new()), res);
    kernel.check_config().expect("config");
    let ctx = Ctx::root(&kernel);

    let vault = Vault::default();
    let alice = UserName::parse_canonical("alice").expect("alice");
    let fixture = ProviderId::parse("fixture").expect("fixture");

    vault
        .save_link(
            &ctx,
            &key_path,
            &alice,
            &fixture,
            Some("Alice Fixture"),
            &Secret::new("tok-v1".to_owned()),
        )
        .expect("save link");
    let loaded = vault
        .load_credential(&ctx, &key_path, &alice, &fixture)
        .expect("load")
        .expect("present");
    assert_eq!(loaded.generation, 1);
    assert_eq!(loaded.credential.expose(), "tok-v1");

    // Stale generation (<= 1) must be ignored.
    assert!(
        !vault
            .cas_update_credential(
                &ctx,
                &key_path,
                &fixture,
                &loaded.account,
                1,
                &Secret::new("stale".to_owned()),
            )
            .expect("cas stale")
    );
    // Monotonic generation 2 succeeds and decrypts cleanly.
    assert!(
        vault
            .cas_update_credential(
                &ctx,
                &key_path,
                &fixture,
                &loaded.account,
                2,
                &Secret::new("tok-v2".to_owned()),
            )
            .expect("cas v2")
    );
    let updated = vault
        .load_credential(&ctx, &key_path, &alice, &fixture)
        .expect("load v2")
        .expect("present v2");
    assert_eq!(updated.generation, 2);
    assert_eq!(updated.credential.expose(), "tok-v2");

    // Lost keyfile while rows exist degrades without crashing boot or overwriting keyfile.
    std::fs::remove_file(&key_path).expect("remove keyfile");
    vault.clear_key_for_test();
    let summaries = vault
        .load_boot_summaries(&ctx, &key_path)
        .expect("boot degrades cleanly");
    assert!(summaries.is_empty(), "lost key reports no usable accounts");
    assert!(!key_path.exists(), "boot must never overwrite lost keyfile");
    let read_err = vault
        .load_credential(&ctx, &key_path, &alice, &fixture)
        .expect_err("read fails while key missing");
    assert_eq!(read_err.code(), VAULT_UNAVAILABLE);

    // Unlink deletes row; stale CAS update must NOT resurrect unlinked account.
    assert!(Vault::unlink(&ctx, &alice, &fixture).expect("unlink"));
    assert!(
        !vault
            .cas_update_credential(
                &ctx,
                &key_path,
                &fixture,
                &loaded.account,
                3,
                &Secret::new("resurrected".to_owned()),
            )
            .expect("cas after unlink")
    );
}

struct UnlinkCounter(AtomicUsize);

#[expect(
    clippy::unnecessary_wraps,
    reason = "signature is Handler<ProviderUnlinked>"
)]
fn record_unlink(ctx: &Ctx, sig: &ProviderUnlinked) -> timbre_kernel::Fallible {
    if sig.provider.as_str() == "fixture"
        && sig.user.as_str() == "alice"
        && let Some(counter) = ctx.resource::<UnlinkCounter>()
    {
        counter.0.fetch_add(1, Ordering::SeqCst);
    }
    Ok(())
}

async fn verify_fixture_streams_and_unlink(
    ctx: &Ctx,
    providers: &dyn Providers,
    alice: &UserName,
    fixture: &ProviderId,
    unlinked_count: &UnlinkCounter,
) {
    let t1_ref = EntityRef::remote(fixture.clone(), EntityKind::Track, "t1").expect("t1");
    let t2_ref = EntityRef::remote(fixture.clone(), EntityKind::Track, "t2").expect("t2");
    let drm_ref = EntityRef::remote(fixture.clone(), EntityKind::Track, "drm1").expect("drm1");

    let h1 = providers
        .probe_head(ctx, alice, t1_ref.clone(), Vec::new())
        .await
        .expect("head t1");
    assert!(matches!(h1, StreamHead::Bytes(m) if m.size == 655_360));
    let h2 = providers
        .probe_head(ctx, alice, t2_ref.clone(), Vec::new())
        .await
        .expect("head t2");
    assert!(matches!(h2, StreamHead::Timed { seekable: true, .. }));
    let h3 = providers
        .probe_head(ctx, alice, drm_ref.clone(), Vec::new())
        .await
        .expect("head drm");
    assert!(matches!(h3, StreamHead::ClientDrm(t) if t.scheme == "fixture_cdm"));

    let Opened::Bytes(src) = providers
        .open(ctx, alice, t1_ref.clone(), Vec::new(), Duration::ZERO)
        .await
        .expect("open t1")
    else {
        panic!("expected Bytes delivery");
    };
    let span = ByteSpan::new(1000, 1099).expect("span");
    let chunks = src.read(ctx, span).await.expect("read span");
    let bytes = drain_chunks(chunks).await;
    assert_eq!(bytes.len(), 100);
    for (i, &b) in bytes.iter().enumerate() {
        assert_eq!(b, fixture_pattern_byte(1000 + u64::try_from(i).unwrap()));
    }

    let Opened::Timed(timed) = providers
        .open(ctx, alice, t2_ref, Vec::new(), Duration::from_millis(5_400))
        .await
        .expect("open t2")
    else {
        panic!("expected Timed delivery");
    };
    assert_eq!(timed.actual_start, Duration::from_millis(5_000));
    assert_eq!(timed.codec, "mp3");
    assert_eq!(drain_chunks(timed.body).await.len(), 65_536);

    assert!(matches!(
        providers
            .open(ctx, alice, drm_ref, Vec::new(), Duration::ZERO)
            .await
            .expect("open drm"),
        Opened::ClientDrm(_)
    ));

    providers.unlink(ctx, alice, fixture).await.expect("unlink");
    assert_eq!(unlinked_count.0.load(Ordering::SeqCst), 1);
    assert!(!providers.account_view(alice).providers[0].linked);
    assert!(providers.cached_snapshot(alice, &t1_ref).is_none());
}

#[test]
fn real_fixture_link_search_head_stream_and_unlink_signal() {
    let (bin, sha256) = build_fixture();
    let dir = TempDir::new("fixture-e2e");
    let db_path = dir.path().join("timbre.db");
    let toml = format!(
        "[server]\ndata_dir = {:?}\n\n[providers.plugins.fixture]\nbinary = {:?}\nsha256 = {:?}\nrequires_account = true\n",
        dir.path().display().to_string(),
        bin.display().to_string(),
        sha256
    );
    let config = Config::parse_str_without_env("test.toml", &toml).expect("parse config");

    let unlinked_count = Arc::new(UnlinkCounter(AtomicUsize::new(0)));
    let unlinked_seen = Arc::clone(&unlinked_count);

    TokioRuntime::block_on(async move {
        let runtime = TokioRuntime::current();
        let mut reg = Registry::new()
            .module("providers", crate::register)
            .expect("register");
        reg.on::<ProviderUnlinked>(record_unlink);

        let res = Resources::new()
            .with(Arc::new(config))
            .expect("config resource")
            .with(Arc::new(SharedDatabase::new(db_path, |_, _| Ok(()))))
            .expect("db resource")
            .with(unlinked_seen)
            .expect("counter resource");
        let logger = Logger::new(
            LogFilter::parse("warn").unwrap_or_default(),
            Format::Json,
            Box::new(Shared::default()),
            timbre_kernel::testing::fixed,
        );
        let kernel = reg.finish_with_resources(logger, runtime.clone() as Arc<dyn Runtime>, res);
        kernel.check_config().expect("config check");
        let ctx = Ctx::root(&kernel);

        let holder = crate::state(&ctx).expect("state");
        let core = holder.core();
        core.supervisor.start_all(&core, &ctx).await;

        let providers = ctx.ports().get::<dyn Providers>().expect("Providers port");
        let alice = UserName::parse_canonical("alice").expect("alice");
        let fixture = ProviderId::parse("fixture").expect("fixture");

        let view0 = providers.account_view(&alice);
        assert_eq!(view0.providers.len(), 1);
        assert!(!view0.providers[0].linked);
        let unauthed = providers
            .search(&ctx, &alice, &fixture, SearchQuery::any_kind("demo"), 10, 0)
            .await
            .expect_err("requires link");
        assert_eq!(unauthed.status(), 409);
        assert_eq!(unauthed.code().as_str(), "providers.relink_required");

        let start = providers
            .begin_link(&ctx, &alice, &fixture, Some("oauth_pkce"), None)
            .await
            .expect("begin_link");
        assert!(matches!(start, LinkStart::OAuthUrl { .. }));
        let linked = providers
            .complete_link(
                &ctx,
                &alice,
                &fixture,
                LinkCompletion {
                    method: "oauth_pkce".to_owned(),
                    secret: Secret::new("code-123".to_owned()),
                    state: Some("fixture-state-1".to_owned()),
                },
            )
            .await
            .expect("complete_link");
        assert!(linked.account_linked);
        assert_eq!(linked.account_display.as_deref(), Some("Fixture User"));
        assert!(providers.account_view(&alice).providers[0].linked);

        let page = providers
            .search(&ctx, &alice, &fixture, SearchQuery::any_kind("demo"), 10, 0)
            .await
            .expect("search");
        assert_eq!(page.items.items.len(), 4);
        let t1 = &page.items.items[0];
        assert_eq!(t1.delivery, Delivery::Bytes);
        let art_id = t1.snapshot.art_id.as_deref().expect("stamped pa~ art id");
        assert!(matches!(ArtId::parse(art_id), Ok(ArtId::Remote(_))));
        assert!(providers.cached_snapshot(&alice, &t1.entity_ref).is_some());

        verify_fixture_streams_and_unlink(
            &ctx,
            providers.as_ref(),
            &alice,
            &fixture,
            &unlinked_count,
        )
        .await;

        core.supervisor.shutdown_all().await;
    })
    .expect("tokio");
}
