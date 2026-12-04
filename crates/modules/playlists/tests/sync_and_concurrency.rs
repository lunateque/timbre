#![expect(
    clippy::unwrap_used,
    reason = "integration test setup failures must fail the test"
)]

//! Tests for playlist optimistic concurrency (`expected_updated_at`), delta sync
//! (`Playlists::sync_since`), visibility transitions, and v1 -> v2 migration backfill.

#[expect(
    dead_code,
    reason = "shared test harness exposes helpers used by other integration test binaries"
)]
mod support;

use std::collections::BTreeSet;
use support::{Harness, first, user};
use timbre_edge_sqlite::Database;
use timbre_kernel::playlists::{CreatePlaylist, PlaylistSummary, UpdatePlaylist};
use timbre_kernel::{MAX_PAGE_LIMIT, SyncCursor, failures::PAGE_TOO_LARGE};

fn drain_sync(
    h: &Harness,
    actor: &timbre_kernel::identity::UserName,
    mut cursor: SyncCursor,
    limit: usize,
) -> (u64, Vec<PlaylistSummary>, Vec<String>) {
    let ctx = h.ctx();
    let pl = h.port();
    let mut playlists = Vec::new();
    let mut tombstones = Vec::new();
    let mut latest = 0;
    let mut converged = false;
    for _ in 0..100 {
        let page = pl.sync_since(&ctx, actor, cursor, limit).unwrap();
        assert!(!page.reset_required);
        assert!(page.playlists.len() + page.tombstones.len() <= limit);
        playlists.extend(page.playlists);
        tombstones.extend(page.tombstones.into_iter().map(|t| t.id));
        if !page.has_more {
            assert_eq!(page.next_cursor, SyncCursor::Delta(page.latest_seq));
            latest = page.latest_seq;
            converged = true;
            break;
        }
        assert_ne!(page.next_cursor, cursor);
        cursor = page.next_cursor;
    }
    assert!(converged, "playlist sync did not converge");
    (latest, playlists, tombstones)
}

#[test]
fn expected_updated_at_guards_updates_and_rejects_stale_writes_with_409() {
    let h = Harness::new("optimistic", "", false);
    let ctx = h.ctx();
    let pl = h.port();
    let alice = user("alice");
    let bob = user("bob");

    let created = pl
        .create(
            &ctx,
            &alice,
            &CreatePlaylist {
                name: "V1",
                comment: Some("initial"),
                public: false,
                tracks: &["t1", "t2"],
            },
        )
        .unwrap();

    // Matching expected_updated_at succeeds and advances updated_at atomically
    // alongside replace_tracks.
    let v2 = pl
        .update(
            &ctx,
            &alice,
            &created.id,
            &UpdatePlaylist {
                name: Some("V2"),
                replace_tracks: Some(&["t2", "t3"]),
                expected_updated_at: Some(created.updated_at),
                ..UpdatePlaylist::default()
            },
        )
        .unwrap();
    assert_eq!(v2.name, "V2");
    assert!(v2.updated_at > created.updated_at);
    assert_eq!(
        pl.get(&ctx, &alice, &created.id, first(10))
            .unwrap()
            .entries
            .items,
        ["t2", "t3"]
    );

    // Reusing the stale timestamp fails with 409 playlists.conflict without
    // mutating metadata or entries.
    let err = pl
        .update(
            &ctx,
            &alice,
            &created.id,
            &UpdatePlaylist {
                name: Some("Stale Overwrite"),
                replace_tracks: Some(&["t9"]),
                expected_updated_at: Some(created.updated_at),
                ..UpdatePlaylist::default()
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), timbre_playlists::failures::CONFLICT);
    assert_eq!(err.status(), 409);

    let after = pl.get(&ctx, &alice, &created.id, first(10)).unwrap();
    assert_eq!(after.summary.name, "V2");
    assert_eq!(after.summary.updated_at, v2.updated_at);
    assert_eq!(after.entries.items, ["t2", "t3"]);

    // Foreign user with expected_updated_at still gets 404 on private playlist.
    let err = pl
        .update(
            &ctx,
            &bob,
            &created.id,
            &UpdatePlaylist {
                name: Some("Probe"),
                expected_updated_at: Some(created.updated_at),
                ..UpdatePlaylist::default()
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), timbre_playlists::failures::NOT_FOUND);
}

#[test]
fn sync_since_enforces_visibility_transitions_tombstones_and_pagination() {
    let h = Harness::new("sync", "", false);
    let ctx = h.ctx();
    let pl = h.port();
    let alice = user("alice");
    let bob = user("bob");

    assert_eq!(
        pl.sync_since(&ctx, &alice, SyncCursor::START, MAX_PAGE_LIMIT + 1)
            .unwrap_err()
            .code(),
        PAGE_TOO_LARGE
    );

    let priv_pl = pl
        .create(
            &ctx,
            &alice,
            &CreatePlaylist {
                name: "Alice Private",
                comment: None,
                public: false,
                tracks: &["t1"],
            },
        )
        .unwrap();
    let pub_pl = pl
        .create(
            &ctx,
            &alice,
            &CreatePlaylist {
                name: "Alice Public",
                comment: None,
                public: true,
                tracks: &["t2"],
            },
        )
        .unwrap();

    // Alice sees both playlists when paginating at limit=1; Bob sees only the public one.
    let (alice_seq, alice_items, alice_tombs) = drain_sync(&h, &alice, SyncCursor::START, 1);
    assert_eq!(alice_tombs, [] as [String; 0]);
    let alice_ids: BTreeSet<_> = alice_items.iter().map(|p| p.id.as_str()).collect();
    assert_eq!(
        alice_ids,
        BTreeSet::from([priv_pl.id.as_str(), pub_pl.id.as_str()])
    );

    let (bob_seq, bob_items, bob_tombs) = drain_sync(&h, &bob, SyncCursor::START, 1);
    assert_eq!(bob_tombs, [] as [String; 0]);
    assert_eq!(
        bob_items.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
        vec![pub_pl.id.as_str()]
    );

    // Public -> Private transition: Alice receives the updated playlist with no
    // tombstone; Bob receives a tombstone to evict it from his cache.
    pl.update(
        &ctx,
        &alice,
        &pub_pl.id,
        &UpdatePlaylist {
            public: Some(false),
            ..UpdatePlaylist::default()
        },
    )
    .unwrap();

    let (alice_seq2, alice_delta, alice_tombs2) =
        drain_sync(&h, &alice, SyncCursor::Delta(alice_seq), 1);
    assert_eq!(alice_delta.len(), 1);
    assert_eq!(alice_delta[0].id, pub_pl.id);
    assert!(!alice_delta[0].public);
    assert_eq!(alice_tombs2, [] as [String; 0]);

    let (bob_seq2, bob_delta, bob_tombs2) = drain_sync(&h, &bob, SyncCursor::Delta(bob_seq), 1);
    assert_eq!(bob_delta, []);
    assert_eq!(bob_tombs2, vec![pub_pl.id.clone()]);

    // Private -> Public transition restores visibility for Bob with no stale tombstone.
    pl.update(
        &ctx,
        &alice,
        &pub_pl.id,
        &UpdatePlaylist {
            public: Some(true),
            ..UpdatePlaylist::default()
        },
    )
    .unwrap();
    let (bob_seq3, bob_delta3, bob_tombs3) = drain_sync(&h, &bob, SyncCursor::Delta(bob_seq2), 10);
    assert_eq!(bob_tombs3, [] as [String; 0]);
    assert_eq!(bob_delta3.len(), 1);
    assert_eq!(bob_delta3[0].id, pub_pl.id);
    assert!(bob_delta3[0].public);

    // Deleting Alice's never-public private playlist emits a tombstone ONLY to Alice,
    // never leaking its id to Bob.
    pl.delete(&ctx, &alice, &priv_pl.id).unwrap();
    let (alice_seq3, _, alice_tombs3) = drain_sync(&h, &alice, SyncCursor::Delta(alice_seq2), 10);
    assert_eq!(alice_tombs3, vec![priv_pl.id.clone()]);
    let (bob_seq4, bob_delta4, bob_tombs4) = drain_sync(&h, &bob, SyncCursor::Delta(bob_seq3), 10);
    assert_eq!(bob_delta4, []);
    assert_eq!(bob_tombs4, [] as [String; 0]);

    // Deleting Alice's public playlist emits a tombstone to both Alice and Bob.
    pl.delete(&ctx, &alice, &pub_pl.id).unwrap();
    let (_, _, alice_tombs4) = drain_sync(&h, &alice, SyncCursor::Delta(alice_seq3), 10);
    assert_eq!(alice_tombs4, vec![pub_pl.id.clone()]);
    let (_, _, bob_tombs5) = drain_sync(&h, &bob, SyncCursor::Delta(bob_seq4), 10);
    assert_eq!(bob_tombs5, vec![pub_pl.id]);
}

#[test]
fn v1_to_v2_migration_backfills_existing_playlists() {
    let h = Harness::try_new_with_db("v1-upgrade", "", false, |db_path| {
        let db = Database::open(db_path).unwrap();
        let v1_sql = include_str!("../src/schema.sql");
        db.write(|sql| {
            sql.execute_batch(
                "CREATE TABLE kernel_migrations (\
                   module TEXT NOT NULL,\
                   version INTEGER NOT NULL,\
                   applied_at TEXT NOT NULL DEFAULT (datetime('now')),\
                   PRIMARY KEY (module, version)\
                 ) WITHOUT ROWID;",
            )
            .unwrap();
            sql.execute_batch(v1_sql).unwrap();
            sql.execute(
                "INSERT INTO kernel_migrations(module, version) VALUES('playlists', 1)",
                [],
            )
            .unwrap();
            sql.execute(
                "INSERT INTO playlists_lists(id,owner,name,comment,public,created_at,updated_at) \
                 VALUES('pl-a','alice','Private Mix',NULL,0,1700000000000,1700000000000)",
                [],
            )
            .unwrap();
            sql.execute(
                "INSERT INTO playlists_lists(id,owner,name,comment,public,created_at,updated_at) \
                 VALUES('pl-b','alice','Shared Mix','hello',1,1700000001000,1700000001000)",
                [],
            )
            .unwrap();
            sql.execute(
                "INSERT INTO playlists_entries(playlist_id,position,track_id) \
                 VALUES('pl-b',0,'t1')",
                [],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
    })
    .unwrap();

    let alice = user("alice");
    let bob = user("bob");
    let (latest_a, items_a, tombs_a) = drain_sync(&h, &alice, SyncCursor::START, 1);
    assert_eq!(latest_a, 2);
    assert_eq!(tombs_a, [] as [String; 0]);
    assert_eq!(items_a.len(), 2);

    let (latest_b, items_b, tombs_b) = drain_sync(&h, &bob, SyncCursor::START, 10);
    assert_eq!(latest_b, 2);
    assert_eq!(tombs_b, [] as [String; 0]);
    assert_eq!(items_b.len(), 1);
    assert_eq!(items_b[0].id, "pl-b");
    assert_eq!(items_b[0].song_count, 1);
}
