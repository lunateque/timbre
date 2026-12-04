//! Targeted edge-case tests for activity delta sync: `limit == 0`,
//! `reset_required`, v1 -> v2 migration for ratings-only / play-queue-only
//! users, and `UserRemoved`/`UserAdded` cleanup of sync/tombstones/`op_id`.

#[expect(
    dead_code,
    reason = "shared harness exposes helpers used across other integration test binaries"
)]
mod support;

use std::time::{Duration, UNIX_EPOCH};
use support::{Harness, user};
use timbre_edge_sqlite::{Database, SharedDatabase};
use timbre_kernel::SyncCursor;
use timbre_kernel::activity::{ActivityTombstoneKind, ItemKind, SavePlayQueue, Scrobble};
use timbre_kernel::signals::{UserAdded, UserRemoved};

#[test]
fn sync_since_rejects_zero_limit_and_reports_reset_required() {
    let h = Harness::new("act-reset", "", false);
    let ctx = h.ctx();
    let act = h.port();
    let alice = user("alice");

    let err = act
        .sync_since(&ctx, &alice, SyncCursor::START, 0)
        .unwrap_err();
    assert_eq!(err.code(), timbre_activity::failures::INVALID_INPUT);
    assert_eq!(err.status(), 400);

    act.star(&ctx, &alice, ItemKind::Track, &["t1", "t2"])
        .unwrap();
    let initial = act.sync_since(&ctx, &alice, SyncCursor::START, 50).unwrap();
    assert!(!initial.reset_required);
    assert_eq!(initial.latest_seq, 2);

    // Cursor ahead of server latest_seq requires reset.
    let future = act
        .sync_since(&ctx, &alice, SyncCursor::Delta(initial.latest_seq + 1), 50)
        .unwrap();
    assert!(future.reset_required);
    assert_eq!(future.next_cursor, SyncCursor::START);
    assert!(!future.has_more);
    assert_eq!(future.stars, []);
    assert!(future.play_queue.is_none());
    assert_eq!(future.tombstones, []);

    // Cursor behind pruned_through_seq requires reset, while START still works.
    let shared = ctx.resource::<SharedDatabase>().unwrap();
    let db = shared.get(&ctx).unwrap();
    db.write(|sql| {
        sql.execute(
            "UPDATE activity_sync SET pruned_through_seq = 2 WHERE user = 'alice'",
            [],
        )
        .unwrap();
        Ok(())
    })
    .unwrap();

    let stale = act
        .sync_since(&ctx, &alice, SyncCursor::Delta(1), 50)
        .unwrap();
    assert!(stale.reset_required);
    assert_eq!(stale.next_cursor, SyncCursor::START);
    assert_eq!(stale.stars, []);

    let resync = act.sync_since(&ctx, &alice, SyncCursor::START, 50).unwrap();
    assert!(!resync.reset_required);
    assert_eq!(resync.stars.len(), 2);
}

#[test]
fn v1_to_v2_migration_handles_users_with_only_ratings_or_only_play_queue() {
    let h = Harness::try_new_with_db("v1-sparse-users", "", false, |db_path| {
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
                "INSERT INTO kernel_migrations(module, version) VALUES('activity', 1)",
                [],
            )
            .unwrap();
            sql.execute(
                "INSERT INTO activity_ratings(user,kind,item_id,rating,updated_at) \
                 VALUES('rater',2,'al9',4,1700000000000)",
                [],
            )
            .unwrap();
            sql.execute(
                "INSERT INTO activity_play_queues(user,current_index,position_ms,changed_by,changed_at) \
                 VALUES('queuer',0,2500,'old-app',1700000000000)",
                [],
            )
            .unwrap();
            sql.execute(
                "INSERT INTO activity_play_queue_tracks(user,position,track_id) \
                 VALUES('queuer',0,'t9')",
                [],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
    })
    .unwrap();

    let ctx = h.ctx();
    let act = h.port();

    let rater_page = act
        .sync_since(&ctx, &user("rater"), SyncCursor::START, 50)
        .unwrap();
    assert!(!rater_page.reset_required);
    assert_eq!(rater_page.latest_seq, 1);
    assert_eq!(rater_page.ratings.len(), 1);
    assert_eq!(rater_page.ratings[0].id, "al9");
    assert_eq!(rater_page.ratings[0].rating, 4);
    assert_eq!(rater_page.stars, []);
    assert!(rater_page.play_queue.is_none());

    let queuer_page = act
        .sync_since(&ctx, &user("queuer"), SyncCursor::START, 50)
        .unwrap();
    assert!(!queuer_page.reset_required);
    assert_eq!(queuer_page.latest_seq, 1);
    assert_eq!(queuer_page.ratings, []);
    let queue = queuer_page
        .play_queue
        .expect("play queue must be backfilled");
    assert_eq!(queue.tracks, ["t9"]);
    assert_eq!(queue.position_ms, 2500);
}

#[test]
fn user_removed_and_recreated_clears_sync_tombstones_and_scrobble_dedup() {
    let h = Harness::new("act-user-purge", "", false);
    let ctx = h.ctx();
    let act = h.port();
    let alice = user("alice");
    let at = UNIX_EPOCH + Duration::from_secs(1_700_000_000);

    act.star(&ctx, &alice, ItemKind::Track, &["t1"]).unwrap();
    act.unstar(&ctx, &alice, ItemKind::Track, &["t1"]).unwrap();
    act.scrobble(
        &ctx,
        &alice,
        &Scrobble {
            track: "t1",
            client: "Desktop",
            at: Some(at),
            submission: true,
            op_id: Some("op-reusable"),
        },
    )
    .unwrap();
    assert_eq!(
        act.track_stats(&ctx, &alice, &["t1"]).unwrap()[0].play_count,
        1
    );

    ctx.publish(&UserRemoved {
        user: alice.clone(),
    });
    ctx.publish(&UserAdded {
        user: alice.clone(),
    });

    let clean = act.sync_since(&ctx, &alice, SyncCursor::START, 50).unwrap();
    assert!(!clean.reset_required);
    assert_eq!(clean.latest_seq, 0);
    assert_eq!(clean.next_cursor, SyncCursor::START);
    assert_eq!(clean.stars, []);
    assert_eq!(clean.track_plays, []);
    assert_eq!(clean.tombstones, []);

    // Same op_id is accepted fresh for the recreated user account.
    act.scrobble(
        &ctx,
        &alice,
        &Scrobble {
            track: "t1",
            client: "Desktop",
            at: Some(at + Duration::from_secs(10)),
            submission: true,
            op_id: Some("op-reusable"),
        },
    )
    .unwrap();
    assert_eq!(
        act.track_stats(&ctx, &alice, &["t1"]).unwrap()[0].play_count,
        1
    );
}

#[test]
fn multi_page_bootstrap_survives_pruning_and_catches_concurrent_changes() {
    let h = Harness::new("act-boot-pruned", "", false);
    let ctx = h.ctx();
    let act = h.port();
    let alice = user("alice");

    act.star(
        &ctx,
        &alice,
        ItemKind::Track,
        &["t1", "t2", "t3", "t4", "t5"],
    )
    .unwrap();
    let baseline = act.sync_since(&ctx, &alice, SyncCursor::START, 50).unwrap();
    assert_eq!(baseline.latest_seq, 5);

    let shared = ctx.resource::<SharedDatabase>().unwrap();
    shared
        .get(&ctx)
        .unwrap()
        .write(|sql| {
            sql.execute(
                "UPDATE activity_sync SET pruned_through_seq = 5 WHERE user = 'alice'",
                [],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();

    let p1 = act.sync_since(&ctx, &alice, SyncCursor::START, 2).unwrap();
    assert!(!p1.reset_required);
    assert!(p1.has_more);
    assert_eq!(p1.stars.len(), 2);
    let SyncCursor::Bootstrap {
        after_seq,
        snapshot_seq,
    } = p1.next_cursor
    else {
        panic!("expected Bootstrap cursor: {:?}", p1.next_cursor);
    };
    assert_eq!(snapshot_seq, 5);
    assert!(after_seq < 5);

    // Concurrent unstar + rating between page 1 and page 2.
    act.unstar(&ctx, &alice, ItemKind::Track, &["t1"]).unwrap();
    act.set_rating(&ctx, &alice, ItemKind::Track, "t3", 5)
        .unwrap();

    let mut cursor = p1.next_cursor;
    let mut stars: std::collections::BTreeSet<String> =
        p1.stars.into_iter().map(|s| s.id).collect();
    let mut rated_t3 = false;
    let mut saw_t1_tombstone = false;
    let mut saw_transition = false;
    for _ in 0..30 {
        let page = act.sync_since(&ctx, &alice, cursor, 2).unwrap();
        assert!(!page.reset_required);
        for s in page.stars {
            stars.insert(s.id);
        }
        if page.ratings.iter().any(|r| r.id == "t3" && r.rating == 5) {
            rated_t3 = true;
        }
        for t in page.tombstones {
            if t.kind == ActivityTombstoneKind::Star(ItemKind::Track) && t.id == "t1" {
                saw_t1_tombstone = true;
                stars.remove(&t.id);
            }
        }
        if page.next_cursor == SyncCursor::Delta(snapshot_seq) {
            saw_transition = true;
            assert!(page.has_more);
        }
        cursor = page.next_cursor;
        if !page.has_more {
            break;
        }
    }
    assert!(saw_transition && saw_t1_tombstone && rated_t3);
    assert_eq!(
        stars,
        ["t2", "t3", "t4", "t5"]
            .into_iter()
            .map(str::to_owned)
            .collect()
    );

    let stale = act
        .sync_since(
            &ctx,
            &alice,
            SyncCursor::Bootstrap {
                after_seq: 0,
                snapshot_seq: 4,
            },
            2,
        )
        .unwrap();
    assert!(stale.reset_required);
    assert_eq!(stale.next_cursor, SyncCursor::START);
}

#[test]
fn sync_since_filters_play_queue_identically_to_play_queue_when_tracks_vanish() {
    let h = Harness::new("act-sync-queue-filter", "", true);
    let catalog = h.catalog.as_ref().unwrap();
    catalog.add_track("t1", "al1");
    catalog.add_track("t2", "al1");
    catalog.add_track("t3", "al1");

    let ctx = h.ctx();
    let act = h.port();
    let alice = user("alice");
    act.save_play_queue(
        &ctx,
        &alice,
        &SavePlayQueue {
            tracks: &["t1", "t2", "t3"],
            current_index: Some(1),
            position_ms: 42_000,
            changed_by: "App",
        },
    )
    .unwrap();

    // Remove track before current_index: current_index shifts 1 -> 0, position preserved.
    catalog.remove_track("t1");
    let direct = act.play_queue(&ctx, &alice).unwrap();
    let synced = act
        .sync_since(&ctx, &alice, SyncCursor::START, 50)
        .unwrap()
        .play_queue;
    assert_eq!(synced, direct);
    let q = synced.unwrap();
    assert_eq!(q.tracks, ["t2", "t3"]);
    assert_eq!(q.current_index, Some(0));
    assert_eq!(q.position_ms, 42_000);

    // Remove the current track itself: current_index becomes None and position resets to 0.
    catalog.remove_track("t2");
    let direct2 = act.play_queue(&ctx, &alice).unwrap();
    let synced2 = act
        .sync_since(&ctx, &alice, SyncCursor::START, 50)
        .unwrap()
        .play_queue;
    assert_eq!(synced2, direct2);
    let q2 = synced2.unwrap();
    assert_eq!(q2.tracks, ["t3"]);
    assert_eq!(q2.current_index, None);
    assert_eq!(q2.position_ms, 0);

    // Remove last live track: both play_queue and sync_since omit the queue (None).
    catalog.remove_track("t3");
    assert_eq!(act.play_queue(&ctx, &alice).unwrap(), None);
    assert_eq!(
        act.sync_since(&ctx, &alice, SyncCursor::START, 50)
            .unwrap()
            .play_queue,
        None
    );
}
