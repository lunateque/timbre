//! Targeted edge-case tests for playlists delta sync and concurrency:
//! `limit == 0`, per-owner and shared `reset_required`, public -> private ->
//! delete visibility preservation, `UserRemoved`/`UserAdded` purge isolation,
//! and `expected_updated_at` on `add_tracks` / `remove_indices`.

#[expect(
    dead_code,
    reason = "shared test harness exposes helpers used across other integration test binaries"
)]
mod support;

use support::{Harness, first, user};
use timbre_edge_sqlite::SharedDatabase;
use timbre_kernel::SyncCursor;
use timbre_kernel::playlists::{CreatePlaylist, UpdatePlaylist};
use timbre_kernel::signals::{UserAdded, UserRemoved};

#[test]
fn sync_since_rejects_zero_limit_and_isolates_owner_vs_shared_reset_required() {
    let h = Harness::new("pl-reset", "", false);
    let ctx = h.ctx();
    let pl = h.port();
    let alice = user("alice");
    let bob = user("bob");

    let err = pl
        .sync_since(&ctx, &alice, SyncCursor::START, 0)
        .unwrap_err();
    assert_eq!(err.code(), timbre_playlists::failures::INVALID_INPUT);
    assert_eq!(err.status(), 400);

    let p = pl
        .create(
            &ctx,
            &alice,
            &CreatePlaylist {
                name: "Shared",
                comment: None,
                public: true,
                tracks: &["t1"],
            },
        )
        .unwrap();
    let initial = pl.sync_since(&ctx, &alice, SyncCursor::START, 50).unwrap();
    assert!(!initial.reset_required);
    assert_eq!(initial.playlists[0].id, p.id);

    // Cursor ahead of latest_seq requires reset.
    let future = pl
        .sync_since(&ctx, &alice, SyncCursor::Delta(initial.latest_seq + 1), 50)
        .unwrap();
    assert!(future.reset_required);
    assert_eq!(future.next_cursor, SyncCursor::START);
    assert!(!future.has_more);
    assert_eq!(future.playlists, []);
    assert_eq!(future.tombstones, []);

    // Per-owner pruning for Alice requires reset for Alice only, not Bob.
    let p2 = pl
        .create(
            &ctx,
            &alice,
            &CreatePlaylist {
                name: "Priv",
                comment: None,
                public: false,
                tracks: &[],
            },
        )
        .unwrap();
    pl.delete(&ctx, &alice, &p2.id).unwrap();
    let after = pl.sync_since(&ctx, &alice, SyncCursor::START, 50).unwrap();
    let shared = ctx.resource::<SharedDatabase>().unwrap();
    let db = shared.get(&ctx).unwrap();
    db.write(|sql| {
        sql.execute(
            "UPDATE playlists_owner_sync SET pruned_through_seq = ?1 WHERE owner = 'alice'",
            [i64::try_from(after.latest_seq).unwrap()],
        )
        .unwrap();
        Ok(())
    })
    .unwrap();

    let alice_stale = pl
        .sync_since(&ctx, &alice, SyncCursor::Delta(1), 50)
        .unwrap();
    assert!(alice_stale.reset_required);
    assert_eq!(alice_stale.next_cursor, SyncCursor::START);
    let alice_zero = pl.sync_since(&ctx, &alice, SyncCursor::START, 50).unwrap();
    assert!(!alice_zero.reset_required);

    let bob_still_ok = pl.sync_since(&ctx, &bob, SyncCursor::Delta(1), 50).unwrap();
    assert!(!bob_still_ok.reset_required);

    // Shared pruning requires reset for Bob too.
    db.write(|sql| {
        sql.execute(
            "UPDATE playlists_sync SET pruned_through_seq = ?1 WHERE id = 1",
            [i64::try_from(after.latest_seq).unwrap()],
        )
        .unwrap();
        Ok(())
    })
    .unwrap();
    let bob_stale = pl.sync_since(&ctx, &bob, SyncCursor::Delta(1), 50).unwrap();
    assert!(bob_stale.reset_required);
    assert_eq!(bob_stale.next_cursor, SyncCursor::START);
}

#[test]
fn public_to_private_then_delete_still_tombstones_for_non_owner() {
    let h = Harness::new("pub-priv-del", "", false);
    let ctx = h.ctx();
    let pl = h.port();
    let alice = user("alice");
    let bob = user("bob");

    let created = pl
        .create(
            &ctx,
            &alice,
            &CreatePlaylist {
                name: "Transient Public",
                comment: None,
                public: true,
                tracks: &["t1"],
            },
        )
        .unwrap();
    let bob_init = pl.sync_since(&ctx, &bob, SyncCursor::START, 50).unwrap();
    let alice_init = pl.sync_since(&ctx, &alice, SyncCursor::START, 50).unwrap();
    assert_eq!(bob_init.playlists.len(), 1);

    // Flip public -> private, then delete before Bob ever polls again.
    pl.update(
        &ctx,
        &alice,
        &created.id,
        &UpdatePlaylist {
            public: Some(false),
            ..UpdatePlaylist::default()
        },
    )
    .unwrap();
    pl.delete(&ctx, &alice, &created.id).unwrap();

    let bob_delta = pl.sync_since(&ctx, &bob, bob_init.next_cursor, 50).unwrap();
    assert_eq!(bob_delta.playlists, []);
    assert_eq!(bob_delta.tombstones.len(), 1);
    assert_eq!(bob_delta.tombstones[0].id, created.id);

    let alice_delta = pl
        .sync_since(&ctx, &alice, alice_init.next_cursor, 50)
        .unwrap();
    assert_eq!(alice_delta.tombstones.len(), 1);
    assert_eq!(alice_delta.tombstones[0].id, created.id);
}

#[test]
fn user_removed_and_recreated_tombstones_public_for_others_only() {
    let h = Harness::new("user-purge", "", false);
    let ctx = h.ctx();
    let pl = h.port();
    let alice = user("alice");
    let bob = user("bob");

    let pub_pl = pl
        .create(
            &ctx,
            &alice,
            &CreatePlaylist {
                name: "Alice Public",
                comment: None,
                public: true,
                tracks: &["t1"],
            },
        )
        .unwrap();
    let priv_pl = pl
        .create(
            &ctx,
            &alice,
            &CreatePlaylist {
                name: "Alice Private",
                comment: None,
                public: false,
                tracks: &["t2"],
            },
        )
        .unwrap();
    let deleted_priv = pl
        .create(
            &ctx,
            &alice,
            &CreatePlaylist {
                name: "Alice Deleted Private",
                comment: None,
                public: false,
                tracks: &[],
            },
        )
        .unwrap();
    pl.delete(&ctx, &alice, &deleted_priv.id).unwrap();

    let bob_init = pl.sync_since(&ctx, &bob, SyncCursor::START, 50).unwrap();
    assert_eq!(bob_init.playlists.len(), 1);
    assert_eq!(bob_init.playlists[0].id, pub_pl.id);

    ctx.publish(&UserRemoved {
        user: alice.clone(),
    });
    ctx.publish(&UserAdded {
        user: alice.clone(),
    });

    // Bob receives a tombstone ONLY for Alice's public playlist.
    let bob_delta = pl.sync_since(&ctx, &bob, bob_init.next_cursor, 50).unwrap();
    assert_eq!(bob_delta.playlists, []);
    assert_eq!(
        bob_delta
            .tombstones
            .iter()
            .map(|t| t.id.as_str())
            .collect::<Vec<_>>(),
        vec![pub_pl.id.as_str()]
    );
    assert!(!bob_delta.tombstones.iter().any(|t| t.id == priv_pl.id));

    // Recreated Alice sees neither playlists nor tombstones from the old account.
    let new_alice = pl.sync_since(&ctx, &alice, SyncCursor::START, 50).unwrap();
    assert!(!new_alice.reset_required);
    assert_eq!(new_alice.playlists, []);
    assert_eq!(new_alice.tombstones, []);

    // Per-owner sync state row was cleaned up too.
    let shared = ctx.resource::<SharedDatabase>().unwrap();
    let db = shared.get(&ctx).unwrap();
    let owner_rows: i64 = db
        .read(|sql| {
            Ok(sql
                .query_row(
                    "SELECT count(*) FROM playlists_owner_sync WHERE owner = 'alice'",
                    [],
                    |r| r.get(0),
                )
                .unwrap())
        })
        .unwrap();
    assert_eq!(owner_rows, 0);
}

#[test]
fn expected_updated_at_guards_add_tracks_and_remove_indices() {
    let h = Harness::new("optimistic-add-rm", "", false);
    let ctx = h.ctx();
    let pl = h.port();
    let alice = user("alice");

    let created = pl
        .create(
            &ctx,
            &alice,
            &CreatePlaylist {
                name: "Queue",
                comment: None,
                public: false,
                tracks: &["t1", "t2", "t3"],
            },
        )
        .unwrap();

    // Matching timestamp allows add_tracks.
    let added = pl
        .update(
            &ctx,
            &alice,
            &created.id,
            &UpdatePlaylist {
                add_tracks: &["t4"],
                expected_updated_at: Some(created.updated_at),
                ..UpdatePlaylist::default()
            },
        )
        .unwrap();
    assert!(added.updated_at > created.updated_at);
    assert_eq!(
        pl.get(&ctx, &alice, &created.id, first(10))
            .unwrap()
            .entries
            .items,
        ["t1", "t2", "t3", "t4"]
    );

    // Stale timestamp rejects add_tracks with 409 without mutating.
    let err = pl
        .update(
            &ctx,
            &alice,
            &created.id,
            &UpdatePlaylist {
                add_tracks: &["t5"],
                expected_updated_at: Some(created.updated_at),
                ..UpdatePlaylist::default()
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), timbre_playlists::failures::CONFLICT);
    assert_eq!(err.status(), 409);

    // Matching timestamp allows remove_indices.
    let removed = pl
        .update(
            &ctx,
            &alice,
            &created.id,
            &UpdatePlaylist {
                remove_indices: &[1],
                expected_updated_at: Some(added.updated_at),
                ..UpdatePlaylist::default()
            },
        )
        .unwrap();
    assert!(removed.updated_at > added.updated_at);
    assert_eq!(
        pl.get(&ctx, &alice, &created.id, first(10))
            .unwrap()
            .entries
            .items,
        ["t1", "t3", "t4"]
    );

    // Stale timestamp rejects remove_indices with 409 without mutating.
    let err = pl
        .update(
            &ctx,
            &alice,
            &created.id,
            &UpdatePlaylist {
                remove_indices: &[0],
                expected_updated_at: Some(added.updated_at),
                ..UpdatePlaylist::default()
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), timbre_playlists::failures::CONFLICT);
    assert_eq!(err.status(), 409);
    assert_eq!(
        pl.get(&ctx, &alice, &created.id, first(10))
            .unwrap()
            .entries
            .items,
        ["t1", "t3", "t4"]
    );
}
