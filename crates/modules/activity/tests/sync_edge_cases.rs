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
use timbre_kernel::activity::{ItemKind, Scrobble};
use timbre_kernel::signals::{UserAdded, UserRemoved};

#[test]
fn sync_since_rejects_zero_limit_and_reports_reset_required() {
    let h = Harness::new("act-reset", "", false);
    let ctx = h.ctx();
    let act = h.port();
    let alice = user("alice");

    let err = act.sync_since(&ctx, &alice, 0, 0).unwrap_err();
    assert_eq!(err.code(), timbre_activity::failures::INVALID_INPUT);
    assert_eq!(err.status(), 400);

    act.star(&ctx, &alice, ItemKind::Track, &["t1", "t2"])
        .unwrap();
    let initial = act.sync_since(&ctx, &alice, 0, 50).unwrap();
    assert!(!initial.reset_required);
    assert_eq!(initial.latest_seq, 2);

    // Cursor ahead of server latest_seq requires reset.
    let future = act
        .sync_since(&ctx, &alice, initial.latest_seq + 1, 50)
        .unwrap();
    assert!(future.reset_required);
    assert_eq!(future.next_since, 0);
    assert!(!future.has_more);
    assert_eq!(future.stars, []);
    assert!(future.play_queue.is_none());
    assert_eq!(future.tombstones, []);

    // Cursor behind pruned_through_seq requires reset, while since=0 still works.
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

    let stale = act.sync_since(&ctx, &alice, 1, 50).unwrap();
    assert!(stale.reset_required);
    assert_eq!(stale.next_since, 0);
    assert_eq!(stale.stars, []);

    let resync = act.sync_since(&ctx, &alice, 0, 50).unwrap();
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

    let rater_page = act.sync_since(&ctx, &user("rater"), 0, 50).unwrap();
    assert!(!rater_page.reset_required);
    assert_eq!(rater_page.latest_seq, 1);
    assert_eq!(rater_page.ratings.len(), 1);
    assert_eq!(rater_page.ratings[0].id, "al9");
    assert_eq!(rater_page.ratings[0].rating, 4);
    assert_eq!(rater_page.stars, []);
    assert!(rater_page.play_queue.is_none());

    let queuer_page = act.sync_since(&ctx, &user("queuer"), 0, 50).unwrap();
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

    let clean = act.sync_since(&ctx, &alice, 0, 50).unwrap();
    assert!(!clean.reset_required);
    assert_eq!(clean.latest_seq, 0);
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
