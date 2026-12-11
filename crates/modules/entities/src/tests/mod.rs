//! Unit and integration tests for `timbre-entities`: materialization,
//! per-user isolation, dynamic delivery, delta sync, `ProviderUnlinked` purge,
//! two-strike availability, and sweep retention/grace/cap rules.

mod fakes;
mod links;

use crate::config::{Settings, shared_db};
use crate::store;
use crate::sweep;
use fakes::setup;
use std::sync::atomic::Ordering;
use timbre_kernel::entities::Entities;
use timbre_kernel::entity::{
    EntityChange, EntityKind, EntityRef, ProviderId, Resolved, Retention, Unavailability,
};
use timbre_kernel::identity::UserName;
use timbre_kernel::signals::ProviderUnlinked;
use timbre_kernel::{Ctx, SyncCursor, block_on};

#[test]
fn materialize_resolve_sync_and_provider_unlinked_purge() {
    let (_dir, kernel, providers, _playlists) = setup("sync-unlink");
    let ctx = Ctx::root(&kernel);
    let entities = ctx.ports().get::<dyn Entities>().expect("Entities");
    let alice = UserName::parse_canonical("alice").expect("alice");
    let bob = UserName::parse_canonical("bob").expect("bob");
    let sc = ProviderId::parse("sc").expect("sc");

    let refs = vec![
        EntityRef::remote(sc.clone(), EntityKind::Track, "t1").expect("t1"),
        EntityRef::remote(sc.clone(), EntityKind::Track, "t2").expect("t2"),
        EntityRef::remote(sc.clone(), EntityKind::Track, "drm").expect("drm"),
    ];
    let ids = block_on(entities.materialize(&ctx, &alice, refs, Retention::Durable)).expect("mat");
    assert_eq!(ids, vec!["sc~t1", "sc~t2", "sc~drm"]);
    assert_eq!(providers.remembered_art.load(Ordering::SeqCst), 1);

    let bob_resolved = entities
        .resolve_stored(&ctx, &bob, EntityKind::Track, &["sc~t1"])
        .expect("bob resolve");
    assert_eq!(bob_resolved, vec![Resolved::Unknown]);

    let alice_resolved = entities
        .resolve_stored(&ctx, &alice, EntityKind::Track, &["sc~t1", "sc~drm"])
        .expect("alice resolve");
    let stored = alice_resolved[0].entity().expect("t1 stored");
    assert_eq!(stored.snapshot.meta, fakes::sample_meta());
    assert_eq!(stored.snapshot.artists[0].role.as_deref(), Some("featured"));
    assert!(matches!(
        alice_resolved[1],
        Resolved::Unavailable {
            reason: Unavailability::DrmUnsupported,
            ..
        }
    ));

    providers.linked_alice.store(false, Ordering::SeqCst);
    let unlinked_view = entities
        .resolve_stored(&ctx, &alice, EntityKind::Track, &["sc~t1"])
        .expect("unlinked resolve");
    assert!(matches!(
        unlinked_view[0],
        Resolved::Unavailable {
            reason: Unavailability::NoAccount,
            ..
        }
    ));
    providers.linked_alice.store(true, Ordering::SeqCst);

    let p1 = entities
        .sync_since(&ctx, &alice, SyncCursor::START, 2)
        .expect("sync p1");
    assert_eq!(p1.changes.len(), 2);
    let EntityChange::Upsert { entity, .. } = &p1.changes[0] else {
        panic!("first change is an upsert");
    };
    assert_eq!(entity.snapshot.meta, fakes::sample_meta());
    assert!(p1.has_more);
    let p2 = entities
        .sync_since(&ctx, &alice, p1.next_cursor, 2)
        .expect("sync p2");
    assert_eq!(p2.changes.len(), 1);
    assert!(!p2.has_more);

    ctx.publish(&ProviderUnlinked {
        user: alice.clone(),
        provider: sc,
    });
    let after = entities
        .sync_since(&ctx, &alice, p2.next_cursor, 10)
        .expect("delta after unlink");
    assert_eq!(after.changes.len(), 3);
    assert!(
        after
            .changes
            .iter()
            .all(|c| matches!(c, EntityChange::Tombstone { .. }))
    );

    let reset = entities
        .sync_since(&ctx, &alice, SyncCursor::Delta(99_999), 10)
        .expect("reset");
    assert!(reset.reset_required);
}

#[test]
fn two_strike_availability_requires_24h_separation_and_recovers() {
    let (_dir, kernel, _providers, _playlists) = setup("avail");
    let ctx = Ctx::root(&kernel);
    let entities = ctx.ports().get::<dyn Entities>().expect("Entities");
    let alice = UserName::parse_canonical("alice").expect("alice");
    let sc = ProviderId::parse("sc").expect("sc");

    let t1 = EntityRef::remote(sc, EntityKind::Track, "t1").expect("t1");
    block_on(entities.materialize(&ctx, &alice, vec![t1], Retention::Durable)).expect("mat");

    let shared = shared_db(&ctx).expect("shared");
    let db = shared.get(&ctx).expect("db");
    db.write(|tx| store::record_availability_at(tx, "alice", "sc~t1", true, None, 1_000))
        .expect("strike 1");
    assert!(matches!(
        entities
            .resolve_stored(&ctx, &alice, EntityKind::Track, &["sc~t1"])
            .expect("r")[0],
        Resolved::Present(_)
    ));
    db.write(|tx| {
        store::record_availability_at(
            tx,
            "alice",
            "sc~t1",
            true,
            None,
            1_000 + store::TWO_STRIKE_WINDOW_MS / 2,
        )
    })
    .expect("strike 12h");
    assert!(matches!(
        entities
            .resolve_stored(&ctx, &alice, EntityKind::Track, &["sc~t1"])
            .expect("r")[0],
        Resolved::Present(_)
    ));
    db.write(|tx| {
        store::record_availability_at(
            tx,
            "alice",
            "sc~t1",
            true,
            None,
            1_000 + store::TWO_STRIKE_WINDOW_MS,
        )
    })
    .expect("strike 24h");
    assert!(matches!(
        entities
            .resolve_stored(&ctx, &alice, EntityKind::Track, &["sc~t1"])
            .expect("r")[0],
        Resolved::Unavailable {
            reason: Unavailability::NotFound,
            ..
        }
    ));
    entities
        .record_availability_check(&ctx, &alice, "sc~t1", false, None)
        .expect("recover");
    assert!(matches!(
        entities
            .resolve_stored(&ctx, &alice, EntityKind::Track, &["sc~t1"])
            .expect("r")[0],
        Resolved::Present(_)
    ));
}

#[test]
fn sweep_honors_grace_window_repromotes_referenced_and_enforces_transient_cap() {
    let (_dir, kernel, _providers, playlists) = setup("sweep");
    let ctx = Ctx::root(&kernel);
    let entities = ctx.ports().get::<dyn Entities>().expect("Entities");
    let alice = UserName::parse_canonical("alice").expect("alice");
    let sc = ProviderId::parse("sc").expect("sc");

    let refs = vec![
        EntityRef::remote(sc.clone(), EntityKind::Track, "t1").expect("t1"),
        EntityRef::remote(sc.clone(), EntityKind::Track, "t2").expect("t2"),
        EntityRef::remote(sc, EntityKind::Track, "t3").expect("t3"),
    ];
    block_on(entities.materialize(
        &ctx,
        &alice,
        refs,
        Retention::Transient {
            retain_until_ms: 1_000,
        },
    ))
    .expect("mat");

    playlists.0.lock().expect("lock").push("sc~t1".to_owned());
    let now = 500_000_000_i64;
    let settings = Settings {
        sweep_interval_secs: 60,
        transient_ttl_ms: 86_400_000,
        max_transient_per_user: 10,
        grace_ms: 86_400_000,
    };
    let shared = shared_db(&ctx).expect("shared");
    let db = shared.get(&ctx).expect("db");
    db.write(|tx| {
        tx.execute(
            "UPDATE entities_item SET touched_at_ms = ?1 WHERE canonical_id = 'sc~t2'",
            [now - 100_000_000],
        )
        .expect("age t2");
        tx.execute(
            "UPDATE entities_item SET touched_at_ms = ?1 WHERE canonical_id = 'sc~t3'",
            [now - 1_000],
        )
        .expect("fresh t3");
        Ok(())
    })
    .expect("timestamps");

    let stats = sweep::run_sweep_once(&ctx, settings, now).expect("sweep");
    assert_eq!(stats.promoted, 1, "sc~t1 promoted to durable");
    assert_eq!(
        stats.evicted, 1,
        "sc~t2 expired past grace; sc~t3 protected by 24h grace"
    );
    let post = entities
        .resolve_stored(
            &ctx,
            &alice,
            EntityKind::Track,
            &["sc~t1", "sc~t2", "sc~t3"],
        )
        .expect("post sweep");
    assert!(matches!(post[0], Resolved::Present(_)));
    assert_eq!(post[1], Resolved::Unknown);
    assert!(matches!(post[2], Resolved::Present(_)));
}

#[test]
fn sweep_enforces_per_user_transient_cap_evicting_oldest_touched() {
    let (_dir, kernel, _providers, _playlists) = setup("sweep-cap");
    let ctx = Ctx::root(&kernel);
    let entities = ctx.ports().get::<dyn Entities>().expect("Entities");
    let alice = UserName::parse_canonical("alice").expect("alice");
    let sc = ProviderId::parse("sc").expect("sc");

    let refs = vec![
        EntityRef::remote(sc.clone(), EntityKind::Track, "t1").expect("t1"),
        EntityRef::remote(sc.clone(), EntityKind::Track, "t2").expect("t2"),
        EntityRef::remote(sc, EntityKind::Track, "t3").expect("t3"),
    ];
    block_on(entities.materialize(
        &ctx,
        &alice,
        refs,
        Retention::Transient {
            retain_until_ms: 9_000_000_000,
        },
    ))
    .expect("mat");

    let now = 500_000_000_i64;
    let shared = shared_db(&ctx).expect("shared");
    let db = shared.get(&ctx).expect("db");
    db.write(|tx| {
        tx.execute(
            "UPDATE entities_item SET touched_at_ms = ?1 WHERE canonical_id = 'sc~t1'",
            [now - 30_000],
        )
        .expect("t1");
        tx.execute(
            "UPDATE entities_item SET touched_at_ms = ?1 WHERE canonical_id = 'sc~t2'",
            [now - 20_000],
        )
        .expect("t2");
        tx.execute(
            "UPDATE entities_item SET touched_at_ms = ?1 WHERE canonical_id = 'sc~t3'",
            [now - 10_000],
        )
        .expect("t3");
        Ok(())
    })
    .expect("timestamps");

    let settings = Settings {
        sweep_interval_secs: 60,
        transient_ttl_ms: 86_400_000,
        max_transient_per_user: 1,
        grace_ms: 86_400_000,
    };
    let stats = sweep::run_sweep_once(&ctx, settings, now).expect("cap sweep");
    assert_eq!(stats.evicted, 2);
    let post = entities
        .resolve_stored(
            &ctx,
            &alice,
            EntityKind::Track,
            &["sc~t1", "sc~t2", "sc~t3"],
        )
        .expect("post cap");
    assert_eq!(post[0], Resolved::Unknown);
    assert_eq!(post[1], Resolved::Unknown);
    assert!(matches!(post[2], Resolved::Present(_)));
}
