#![expect(
    clippy::unwrap_used,
    reason = "integration test setup failures must fail the test"
)]

//! Tests for activity delta sync (`Activity::sync_since`), principal
//! enforcement, and v1 -> v2 migration backfill.

#[expect(
    dead_code,
    reason = "shared harness exposes helpers used across other integration test binaries"
)]
mod support;

use std::time::{Duration, UNIX_EPOCH};
use support::{Harness, user};
use timbre_edge_sqlite::Database;
use timbre_kernel::activity::{
    ActivityTombstoneKind, ItemKind, PlayQueue, SaveBookmark, SavePlayQueue, Scrobble,
    SyncedRating, SyncedStar, TrackStats,
};
use timbre_kernel::identity::UserName;
use timbre_kernel::{MAX_PAGE_LIMIT, SyncCursor, failures::PAGE_TOO_LARGE};

struct SyncedAll {
    latest: u64,
    stars: Vec<SyncedStar>,
    ratings: Vec<SyncedRating>,
    plays: Vec<TrackStats>,
    bookmarks: Vec<timbre_kernel::activity::Bookmark>,
    queue: Option<PlayQueue>,
    tombstones: Vec<(ActivityTombstoneKind, String)>,
}

fn drain_sync(h: &Harness, actor: &UserName, mut cursor: SyncCursor, limit: usize) -> SyncedAll {
    let ctx = h.ctx();
    let act = h.port();
    let mut stars = Vec::new();
    let mut ratings = Vec::new();
    let mut plays = Vec::new();
    let mut bookmarks = Vec::new();
    let mut queue = None;
    let mut tombstones = Vec::new();
    let mut latest = 0;
    let mut converged = false;
    for _ in 0..100 {
        let page = act.sync_since(&ctx, actor, cursor, limit).unwrap();
        assert!(!page.reset_required);
        let count = page.stars.len()
            + page.ratings.len()
            + page.track_plays.len()
            + page.bookmarks.len()
            + usize::from(page.play_queue.is_some())
            + page.tombstones.len();
        assert!(count <= limit, "page exceeded limit {limit}: {count}");
        stars.extend(page.stars);
        ratings.extend(page.ratings);
        plays.extend(page.track_plays);
        bookmarks.extend(page.bookmarks);
        if let Some(q) = page.play_queue {
            queue = Some(q);
        }
        tombstones.extend(page.tombstones.into_iter().map(|t| (t.kind, t.id)));
        if !page.has_more {
            assert_eq!(page.next_cursor, SyncCursor::Delta(page.latest_seq));
            latest = page.latest_seq;
            converged = true;
            break;
        }
        assert_ne!(page.next_cursor, cursor);
        cursor = page.next_cursor;
    }
    assert!(converged, "activity sync did not converge");
    SyncedAll {
        latest,
        stars,
        ratings,
        plays,
        bookmarks,
        queue,
        tombstones,
    }
}

fn seed_all_kinds(h: &Harness, actor: &UserName) {
    let ctx = h.ctx();
    let act = h.port();
    act.star(&ctx, actor, ItemKind::Track, &["tr1"]).unwrap();
    act.set_rating(&ctx, actor, ItemKind::Album, "al1", 5)
        .unwrap();
    act.scrobble(
        &ctx,
        actor,
        &Scrobble {
            track: "tr1",
            client: "Client",
            at: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            submission: true,
            op_id: Some("play-1"),
        },
    )
    .unwrap();
    act.save_bookmark(
        &ctx,
        actor,
        &SaveBookmark {
            track: "tr2",
            position_ms: 42_000,
            comment: Some("chorus"),
        },
    )
    .unwrap();
    act.save_play_queue(
        &ctx,
        actor,
        &SavePlayQueue {
            tracks: &["tr1", "tr2"],
            current_index: Some(1),
            position_ms: 5_000,
            changed_by: "Client",
        },
    )
    .unwrap();
}

#[test]
fn sync_since_streams_all_activity_kinds_and_tombstones_across_pages() {
    let h = Harness::new("act-sync", "", false);
    let ctx = h.ctx();
    let act = h.port();
    let alice = user("alice");

    assert_eq!(
        act.sync_since(&ctx, &alice, SyncCursor::START, MAX_PAGE_LIMIT + 1)
            .unwrap_err()
            .code(),
        PAGE_TOO_LARGE
    );
    seed_all_kinds(&h, &alice);

    // Paginate at limit=1 to verify zero skips or duplicates across every kind.
    let full = drain_sync(&h, &alice, SyncCursor::START, 1);
    assert_eq!(full.latest, 5);
    assert_eq!(full.stars.len(), 1);
    assert_eq!(
        (full.stars[0].kind, full.stars[0].id.as_str()),
        (ItemKind::Track, "tr1")
    );
    assert_eq!(full.ratings.len(), 1);
    assert_eq!(
        (
            full.ratings[0].kind,
            full.ratings[0].id.as_str(),
            full.ratings[0].rating
        ),
        (ItemKind::Album, "al1", 5)
    );
    assert_eq!(full.plays.len(), 1);
    assert_eq!(
        (full.plays[0].track.as_str(), full.plays[0].play_count),
        ("tr1", 1)
    );
    assert_eq!(full.bookmarks.len(), 1);
    assert_eq!(
        (
            full.bookmarks[0].track.as_str(),
            full.bookmarks[0].position_ms
        ),
        ("tr2", 42_000)
    );
    let queue = full.queue.expect("play queue present");
    assert_eq!(queue.tracks, ["tr1", "tr2"]);
    assert_eq!(queue.current_index, Some(1));
    assert_eq!(full.tombstones, []);

    // Remove star, rating, bookmark, and play queue -> tombstones emitted for each.
    act.unstar(&ctx, &alice, ItemKind::Track, &["tr1"]).unwrap();
    act.set_rating(&ctx, &alice, ItemKind::Album, "al1", 0)
        .unwrap();
    act.delete_bookmark(&ctx, &alice, "tr2").unwrap();
    act.save_play_queue(
        &ctx,
        &alice,
        &SavePlayQueue {
            tracks: &[],
            current_index: None,
            position_ms: 0,
            changed_by: "Client",
        },
    )
    .unwrap();

    let delta = drain_sync(&h, &alice, SyncCursor::Delta(full.latest), 2);
    assert_eq!(delta.stars, []);
    assert_eq!(delta.ratings, []);
    assert_eq!(delta.bookmarks, []);
    assert!(delta.queue.is_none());
    assert_eq!(
        delta.tombstones,
        vec![
            (
                ActivityTombstoneKind::Star(ItemKind::Track),
                "tr1".to_owned()
            ),
            (
                ActivityTombstoneKind::Rating(ItemKind::Album),
                "al1".to_owned()
            ),
            (ActivityTombstoneKind::Bookmark, "tr2".to_owned()),
            (ActivityTombstoneKind::PlayQueue, String::new()),
        ]
    );

    // Re-starring supersedes the earlier star tombstone cleanly.
    act.star(&ctx, &alice, ItemKind::Track, &["tr1"]).unwrap();
    let re_starred = drain_sync(&h, &alice, SyncCursor::Delta(full.latest), 50);
    assert_eq!(re_starred.stars.len(), 1);
    assert!(!re_starred.tombstones.contains(&(
        ActivityTombstoneKind::Star(ItemKind::Track),
        "tr1".to_owned()
    )));
}

#[test]
fn v1_to_v2_migration_backfills_existing_activity_rows() {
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
                "INSERT INTO kernel_migrations(module, version) VALUES('activity', 1)",
                [],
            )
            .unwrap();
            sql.execute(
                "INSERT INTO activity_stars(user,kind,item_id,starred_at) \
                 VALUES('alice',1,'t1',1700000000000)",
                [],
            )
            .unwrap();
            sql.execute(
                "INSERT INTO activity_ratings(user,kind,item_id,rating,updated_at) \
                 VALUES('alice',2,'a1',4,1700000000000)",
                [],
            )
            .unwrap();
            sql.execute(
                "INSERT INTO activity_track_plays(user,track_id,play_count,last_played) \
                 VALUES('alice','t1',3,1700000000000)",
                [],
            )
            .unwrap();
            sql.execute(
                "INSERT INTO activity_bookmarks(user,track_id,position_ms,comment,created_at,updated_at) \
                 VALUES('alice','t2',9000,'note',1700000000000,1700000000000)",
                [],
            )
            .unwrap();
            sql.execute(
                "INSERT INTO activity_play_queues(user,current_index,position_ms,changed_by,changed_at) \
                 VALUES('alice',0,1500,'old-app',1700000000000)",
                [],
            )
            .unwrap();
            sql.execute(
                "INSERT INTO activity_play_queue_tracks(user,position,track_id) \
                 VALUES('alice',0,'t1')",
                [],
            )
            .unwrap();
            sql.execute(
                "INSERT INTO activity_stars(user,kind,item_id,starred_at) \
                 VALUES('bob',3,'ar1',1700000000000)",
                [],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();
    })
    .unwrap();

    let alice_all = drain_sync(&h, &user("alice"), SyncCursor::START, 1);
    assert_eq!(alice_all.latest, 5);
    assert_eq!(alice_all.stars.len(), 1);
    assert_eq!(alice_all.ratings.len(), 1);
    assert_eq!(alice_all.plays.len(), 1);
    assert_eq!(alice_all.plays[0].play_count, 3);
    assert_eq!(alice_all.bookmarks.len(), 1);
    assert_eq!(alice_all.queue.unwrap().tracks, ["t1"]);

    let bob_all = drain_sync(&h, &user("bob"), SyncCursor::START, 10);
    assert_eq!(bob_all.latest, 1);
    assert_eq!(bob_all.stars.len(), 1);
    assert_eq!(bob_all.stars[0].kind, ItemKind::Artist);
}
