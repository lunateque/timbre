//! Tests for idempotent scrobble deduplication (`Scrobble::op_id`) and
//! validation of malformed deduplication keys.

#[expect(
    dead_code,
    reason = "shared harness exposes helpers used across other integration test binaries"
)]
mod support;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use support::{Harness, user};
use timbre_edge_config::Config;
use timbre_edge_sqlite::SharedDatabase;
use timbre_kernel::activity::{Activity, Scrobble};
use timbre_kernel::credential::{Credential, CredentialKind, CredentialProvider, Verdict};
use timbre_kernel::guard::{Denial, Extraction, Guard};
use timbre_kernel::http::{Body, Method, Request, Response};
use timbre_kernel::identity::{Identity, Permission};
use timbre_kernel::route::RouteMatch;
use timbre_kernel::testing::Shared;
use timbre_kernel::{
    BoxFuture, Ctx, Format, LogFilter, Logger, Registry, Resources, Secret, SyncCursor,
    ThreadRuntime, block_on,
};

#[test]
fn scrobble_rejects_malformed_op_ids() {
    let h = Harness::new("scrobble-bad-op", "", false);
    let ctx = h.ctx();
    let act = h.port();
    let alice = user("alice");
    let at = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let long_op = "a".repeat(65);

    for bad in [
        "",
        "has space",
        "line\nbreak",
        "caf\u{00e9}",
        long_op.as_str(),
    ] {
        let err = act
            .scrobble(
                &ctx,
                &alice,
                &Scrobble {
                    track: "tr1",
                    client: "Desktop",
                    at: Some(at),
                    submission: true,
                    op_id: Some(bad),
                },
            )
            .unwrap_err();
        assert_eq!(
            err.code(),
            timbre_activity::failures::INVALID_INPUT,
            "bad op_id {bad:?}"
        );
        assert_eq!(err.status(), 400);
    }
    assert_eq!(*h.played.lock().unwrap(), []);
}

#[test]
fn scrobble_op_id_deduplicates_per_user_without_replaying_played_signal() {
    let h = Harness::new("scrobble-dedup", "", false);
    let ctx = h.ctx();
    let act = h.port();
    let alice = user("alice");
    let bob = user("bob");
    let at = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let valid_64 = "x".repeat(64);

    act.scrobble(
        &ctx,
        &alice,
        &Scrobble {
            track: "tr1",
            client: "Desktop",
            at: Some(at),
            submission: true,
            op_id: Some(&valid_64),
        },
    )
    .unwrap();
    assert_eq!(
        act.track_stats(&ctx, &alice, &["tr1"]).unwrap()[0].play_count,
        1
    );
    assert_eq!(h.played.lock().unwrap().len(), 1);
    let seq_after_first = act
        .sync_since(&ctx, &alice, SyncCursor::START, 50)
        .unwrap()
        .latest_seq;

    // Duplicate replay with the same (user, op_id) succeeds as a no-op.
    act.scrobble(
        &ctx,
        &alice,
        &Scrobble {
            track: "tr1",
            client: "Desktop",
            at: Some(at + Duration::from_secs(60)),
            submission: true,
            op_id: Some(&valid_64),
        },
    )
    .unwrap();
    assert_eq!(
        act.track_stats(&ctx, &alice, &["tr1"]).unwrap()[0].play_count,
        1
    );
    assert_eq!(h.played.lock().unwrap().len(), 1);
    assert_eq!(
        act.sync_since(&ctx, &alice, SyncCursor::START, 50)
            .unwrap()
            .latest_seq,
        seq_after_first
    );

    // Separate user may use the same op_id; distinct op_id for Alice increments.
    for (who, op, offset) in [(&bob, valid_64.as_str(), 0), (&alice, "op-2", 120)] {
        act.scrobble(
            &ctx,
            who,
            &Scrobble {
                track: "tr1",
                client: "Desktop",
                at: Some(at + Duration::from_secs(offset)),
                submission: true,
                op_id: Some(op),
            },
        )
        .unwrap();
    }
    assert_eq!(
        act.track_stats(&ctx, &alice, &["tr1"]).unwrap()[0].play_count,
        2
    );
    assert_eq!(
        act.track_stats(&ctx, &bob, &["tr1"]).unwrap()[0].play_count,
        1
    );
    assert_eq!(h.played.lock().unwrap().len(), 3);
}

const SYNC_PERM: Permission = Permission::new("test.sync");

struct Captured(Mutex<Option<Ctx>>);

struct SyncProvider;
impl CredentialProvider for SyncProvider {
    fn check(&self, _: Ctx, cred: Credential) -> BoxFuture<Verdict> {
        let name = match cred {
            Credential::Bearer(s) => s.expose().clone(),
            _ => String::new(),
        };
        Box::pin(async move {
            Verdict::Recognized(Identity {
                user: user(&name),
                permissions: vec![SYNC_PERM],
                device: None,
            })
        })
    }
}

#[test]
fn sync_since_rejects_mismatched_principal() {
    let dir = std::env::temp_dir().join(format!("timbre-act-authz-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = dir.join("timbre.toml");
    std::fs::write(&cfg, "").unwrap();
    let captured = Arc::new(Captured(Mutex::new(None)));
    let resources = Resources::new()
        .with(Arc::new(Config::load(Some(&cfg)).unwrap()))
        .unwrap()
        .with(Arc::new(SharedDatabase::new(
            dir.join("timbre.db"),
            |_, _| Ok(()),
        )))
        .unwrap()
        .with(Arc::clone(&captured))
        .unwrap();
    let kernel = Registry::new()
        .module("activity", timbre_activity::register)
        .unwrap()
        .module("test", |r| {
            r.permission(SYNC_PERM, "test")?;
            r.credential_provider(CredentialKind::Bearer, Arc::new(SyncProvider))?;
            r.route(
                Method::Get,
                "/_auth",
                Guard::Requires {
                    permission: SYNC_PERM,
                    extract: |req| {
                        req.header("authorization")
                            .and_then(|b| std::str::from_utf8(b).ok())
                            .map_or(Extraction::None, |s| {
                                Extraction::One(Credential::Bearer(Secret::new(s.to_owned())))
                            })
                    },
                    deny: |_, _, _: Denial| Response::new(401),
                    form_credentials: false,
                },
                |ctx, _| {
                    *ctx.resource::<Captured>().unwrap().0.lock().unwrap() = Some(ctx.clone());
                    Box::pin(async { Ok(Response::new(200)) })
                },
            )
        })
        .unwrap()
        .finish_with_resources(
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

    let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let req = Request {
        method: Method::Get,
        path: "/_auth".to_owned(),
        param: None,
        params: Vec::new(),
        query: Vec::new(),
        headers: vec![("authorization".to_owned(), b"bob".to_vec())],
        peer: SocketAddr::new(ip, 12345),
        client: ip,
        from_trusted_proxy: false,
        body: Body::Empty,
    };
    let RouteMatch::Found(matched) = kernel.find_route(Method::Get, "/_auth") else {
        panic!("route missing");
    };
    let Ok(authorized) = block_on(kernel.guarded(Ctx::root(&kernel), &matched, &req)) else {
        panic!("must authorize");
    };
    let _ = block_on(authorized.run(req)).unwrap();
    let bob_ctx = captured.0.lock().unwrap().take().unwrap();
    let act = bob_ctx.ports().get::<dyn Activity>().unwrap();

    let err = act
        .sync_since(&bob_ctx, &user("alice"), SyncCursor::START, 10)
        .unwrap_err();
    assert_eq!(err.code(), timbre_activity::failures::FORBIDDEN);
    assert_eq!(err.status(), 403);
    assert!(
        act.sync_since(&bob_ctx, &user("bob"), SyncCursor::START, 10)
            .is_ok()
    );

    let _ = std::fs::remove_dir_all(&dir);
}
