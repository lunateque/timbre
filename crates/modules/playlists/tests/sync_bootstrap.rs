//! Multi-page bootstrap regression tests for `Playlists::sync_since` after
//! tombstone pruning and across concurrent updates/deletes.

#[expect(
    dead_code,
    reason = "shared test harness exposes helpers used across other integration test binaries"
)]
mod support;

use std::collections::BTreeMap;
use support::{Harness, user};
use timbre_edge_sqlite::SharedDatabase;
use timbre_kernel::SyncCursor;
use timbre_kernel::playlists::{CreatePlaylist, UpdatePlaylist};

#[expect(
    clippy::unwrap_used,
    reason = "integration test setup failures must fail the test"
)]
fn seed_five_playlists(h: &Harness, actor: &timbre_kernel::identity::UserName) -> Vec<String> {
    let ctx = h.ctx();
    let pl = h.port();
    (1..=5)
        .map(|i| {
            pl.create(
                &ctx,
                actor,
                &CreatePlaylist {
                    name: &format!("Mix {i}"),
                    comment: None,
                    public: false,
                    tracks: &["t1"],
                },
            )
            .unwrap()
            .id
        })
        .collect()
}

#[test]
fn multi_page_bootstrap_survives_pruned_tombstones_and_catches_concurrent_changes() {
    let h = Harness::new("pl-boot-pruned", "", false);
    let ctx = h.ctx();
    let pl = h.port();
    let alice = user("alice");

    let ids = seed_five_playlists(&h, &alice);
    let baseline = pl.sync_since(&ctx, &alice, SyncCursor::START, 50).unwrap();
    let shared = ctx.resource::<SharedDatabase>().unwrap();
    shared
        .get(&ctx)
        .unwrap()
        .write(|sql| {
            sql.execute(
                "INSERT INTO playlists_owner_sync(owner, tombstone_count, pruned_through_seq) \
                 VALUES('alice', 0, ?1) \
                 ON CONFLICT(owner) DO UPDATE SET pruned_through_seq = ?1",
                [i64::try_from(baseline.latest_seq).unwrap()],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();

    let p1 = pl.sync_since(&ctx, &alice, SyncCursor::START, 2).unwrap();
    assert!(!p1.reset_required);
    assert!(p1.has_more);
    assert_eq!(p1.playlists.len(), 2);
    assert_eq!(p1.tombstones, []);
    let SyncCursor::Bootstrap {
        after_seq,
        snapshot_seq,
    } = p1.next_cursor
    else {
        panic!("expected Bootstrap cursor: {:?}", p1.next_cursor);
    };
    assert_eq!(snapshot_seq, baseline.latest_seq);
    assert!(after_seq < baseline.latest_seq);

    // Concurrent rename + delete between page 1 and page 2.
    pl.update(
        &ctx,
        &alice,
        &ids[0],
        &UpdatePlaylist {
            name: Some("Mix 1 Renamed"),
            ..UpdatePlaylist::default()
        },
    )
    .unwrap();
    pl.delete(&ctx, &alice, &ids[1]).unwrap();

    let mut cursor = p1.next_cursor;
    let mut seen: BTreeMap<String, String> =
        p1.playlists.into_iter().map(|p| (p.id, p.name)).collect();
    let mut saw_tomb = false;
    let mut saw_transition = false;
    for _ in 0..30 {
        let page = pl.sync_since(&ctx, &alice, cursor, 2).unwrap();
        assert!(!page.reset_required);
        for item in page.playlists {
            seen.insert(item.id, item.name);
        }
        for t in page.tombstones {
            if t.id == ids[1] {
                saw_tomb = true;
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
    assert!(saw_transition && saw_tomb);
    assert_eq!(seen.get(&ids[0]).map(String::as_str), Some("Mix 1 Renamed"));
    for id in &ids[2..] {
        assert!(seen.contains_key(id), "missing playlist {id}");
    }
}

#[test]
fn bootstrap_rejects_malformed_cursor_and_resets_stale_snapshot_seq() {
    let h = Harness::new("pl-boot-stale", "", false);
    let ctx = h.ctx();
    let pl = h.port();
    let alice = user("alice");

    let _ids = seed_five_playlists(&h, &alice);
    let baseline = pl.sync_since(&ctx, &alice, SyncCursor::START, 50).unwrap();
    let shared = ctx.resource::<SharedDatabase>().unwrap();
    shared
        .get(&ctx)
        .unwrap()
        .write(|sql| {
            sql.execute(
                "INSERT INTO playlists_owner_sync(owner, tombstone_count, pruned_through_seq) \
                 VALUES('alice', 0, ?1) \
                 ON CONFLICT(owner) DO UPDATE SET pruned_through_seq = ?1",
                [i64::try_from(baseline.latest_seq).unwrap()],
            )
            .unwrap();
            Ok(())
        })
        .unwrap();

    let stale = pl
        .sync_since(
            &ctx,
            &alice,
            SyncCursor::Bootstrap {
                after_seq: 0,
                snapshot_seq: baseline.latest_seq - 1,
            },
            2,
        )
        .unwrap();
    assert!(stale.reset_required);
    assert_eq!(stale.next_cursor, SyncCursor::START);

    let malformed = pl
        .sync_since(
            &ctx,
            &alice,
            SyncCursor::Bootstrap {
                after_seq: 5,
                snapshot_seq: 2,
            },
            2,
        )
        .unwrap_err();
    assert_eq!(malformed.code(), timbre_playlists::failures::INVALID_INPUT);
    assert_eq!(malformed.status(), 400);
}
