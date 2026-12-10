//! Per-user activity sequence allocation, bounded tombstones, and idempotent
//! scrobble deduplication.

use super::{all, as_i64, exec, u64_col};
use timbre_edge_sqlite::failures::query_error;
use timbre_edge_sqlite::rusqlite::{Connection, params};
use timbre_kernel::Fallible;
use timbre_kernel::activity::{ActivityTombstoneKind, ItemKind};
use timbre_kernel::identity::UserName;

/// Hard ceiling on retained activity tombstones per user.
const MAX_TOMBSTONES_PER_USER: usize = 50_000;
/// Hard ceiling on retained scrobble deduplication keys per user.
const MAX_SCROBBLE_DEDUP_PER_USER: usize = 10_000;

const fn tombstone_label(kind: ActivityTombstoneKind) -> &'static str {
    match kind {
        ActivityTombstoneKind::Star(ItemKind::Track) => "star_track",
        ActivityTombstoneKind::Star(ItemKind::Album) => "star_album",
        ActivityTombstoneKind::Star(ItemKind::Artist) => "star_artist",
        ActivityTombstoneKind::Rating(ItemKind::Track) => "rating_track",
        ActivityTombstoneKind::Rating(ItemKind::Album) => "rating_album",
        ActivityTombstoneKind::Rating(ItemKind::Artist) => "rating_artist",
        ActivityTombstoneKind::Bookmark => "bookmark",
        ActivityTombstoneKind::PlayQueue => "play_queue",
    }
}

pub(super) fn parse_tombstone_kind(label: &str) -> Option<ActivityTombstoneKind> {
    match label {
        "star_track" => Some(ActivityTombstoneKind::Star(ItemKind::Track)),
        "star_album" => Some(ActivityTombstoneKind::Star(ItemKind::Album)),
        "star_artist" => Some(ActivityTombstoneKind::Star(ItemKind::Artist)),
        "rating_track" => Some(ActivityTombstoneKind::Rating(ItemKind::Track)),
        "rating_album" => Some(ActivityTombstoneKind::Rating(ItemKind::Album)),
        "rating_artist" => Some(ActivityTombstoneKind::Rating(ItemKind::Artist)),
        "bookmark" => Some(ActivityTombstoneKind::Bookmark),
        "play_queue" => Some(ActivityTombstoneKind::PlayQueue),
        _ => None,
    }
}

/// Allocate the next strictly increasing per-user activity sequence number.
pub(crate) fn next_seq(sql: &Connection, user: &UserName) -> Fallible<i64> {
    sql.prepare_cached(
        "INSERT INTO activity_sync(user, seq) VALUES(?1, 1) \
         ON CONFLICT(user) DO UPDATE SET seq = seq + 1 RETURNING seq",
    )
    .map_err(query_error)?
    .query_row(params![user.as_str()], |row| row.get(0))
    .map_err(query_error)
}

/// Remove any superseded tombstone when an activity record is recreated.
pub(crate) fn clear_tombstone(
    sql: &Connection,
    user: &UserName,
    kind: ActivityTombstoneKind,
    entity_id: &str,
) -> Fallible {
    let deleted = exec(
        sql,
        "DELETE FROM activity_tombstones WHERE user = ?1 AND kind = ?2 AND entity_id = ?3",
        params![user.as_str(), tombstone_label(kind), entity_id],
    )?;
    if deleted > 0 {
        exec(
            sql,
            "UPDATE activity_sync \
             SET tombstone_count = max(0, tombstone_count - ?2) \
             WHERE user = ?1",
            params![user.as_str(), as_i64(deleted)],
        )?;
    }
    Ok(())
}

/// Insert one per-user tombstone without pruning yet, returning the user's
/// updated tombstone count so batch callers can hoist pruning once per batch.
pub(crate) fn record_tombstone_unpruned(
    sql: &Connection,
    user: &UserName,
    kind: ActivityTombstoneKind,
    entity_id: &str,
) -> Fallible<u64> {
    clear_tombstone(sql, user, kind, entity_id)?;
    let seq = next_seq(sql, user)?;
    exec(
        sql,
        "INSERT INTO activity_tombstones(user, seq, kind, entity_id) VALUES(?1, ?2, ?3, ?4)",
        params![user.as_str(), seq, tombstone_label(kind), entity_id],
    )?;
    sql.prepare_cached(
        "UPDATE activity_sync \
         SET tombstone_count = tombstone_count + 1 \
         WHERE user = ?1 \
         RETURNING tombstone_count",
    )
    .map_err(query_error)?
    .query_row(params![user.as_str()], |row| u64_col(row, 0))
    .map_err(query_error)
}

/// Record a per-user tombstone, deduplicating per `(user, kind, entity_id)`
/// and keeping rows per user bounded without full-table counts.
pub(crate) fn record_tombstone(
    sql: &Connection,
    user: &UserName,
    kind: ActivityTombstoneKind,
    entity_id: &str,
) -> Fallible {
    let count = record_tombstone_unpruned(sql, user, kind, entity_id)?;
    prune_tombstones(sql, user, count)
}

/// Prune excess tombstones for `user` down to [`MAX_TOMBSTONES_PER_USER`].
pub(crate) fn prune_tombstones(sql: &Connection, user: &UserName, count: u64) -> Fallible {
    prune_tombstones_to(sql, user, count, MAX_TOMBSTONES_PER_USER)
}

pub(crate) fn prune_tombstones_to(
    sql: &Connection,
    user: &UserName,
    count: u64,
    cap: usize,
) -> Fallible {
    let cap_u64 = u64::try_from(cap).unwrap_or(u64::MAX);
    if count <= cap_u64 {
        return Ok(());
    }
    let excess = i64::try_from(count - cap_u64).unwrap_or(i64::MAX);
    let deleted_seqs = all(
        sql,
        "DELETE FROM activity_tombstones WHERE user = ?1 AND seq IN (\
           SELECT seq FROM activity_tombstones WHERE user = ?1 ORDER BY seq ASC LIMIT ?2\
         ) RETURNING seq",
        params![user.as_str(), excess],
        |row| row.get::<_, i64>(0),
    )?;
    if let Some(&max_seq) = deleted_seqs.iter().max() {
        exec(
            sql,
            "UPDATE activity_sync \
             SET tombstone_count = max(0, tombstone_count - ?2), \
                 pruned_through_seq = max(pruned_through_seq, ?3) \
             WHERE user = ?1",
            params![user.as_str(), as_i64(deleted_seqs.len()), max_seq],
        )?;
    }
    Ok(())
}

/// Claim `(user, op_id)` inside the scrobble write transaction.
///
/// Returns `Ok(true)` if this is a fresh operation (and prunes excess old rows
/// for `user` without evicting `op_id`), or `Ok(false)` if `(user, op_id)` was
/// already recorded.
pub(crate) fn claim_scrobble_op(
    sql: &Connection,
    user: &UserName,
    op_id: &str,
    recorded_at: i64,
) -> Fallible<bool> {
    claim_scrobble_op_capped(sql, user, op_id, recorded_at, MAX_SCROBBLE_DEDUP_PER_USER)
}

pub(crate) fn claim_scrobble_op_capped(
    sql: &Connection,
    user: &UserName,
    op_id: &str,
    recorded_at: i64,
    cap: usize,
) -> Fallible<bool> {
    let inserted = exec(
        sql,
        "INSERT OR IGNORE INTO activity_scrobble_dedup(user, op_id, recorded_at) \
         VALUES(?1, ?2, ?3)",
        params![user.as_str(), op_id, recorded_at],
    )?;
    if inserted == 0 {
        return Ok(false);
    }
    let count: u64 = sql
        .prepare_cached(
            "INSERT INTO activity_sync(user, seq, scrobble_dedup_count) \
             VALUES(?1, 0, 1) \
             ON CONFLICT(user) DO UPDATE SET scrobble_dedup_count = scrobble_dedup_count + 1 \
             RETURNING scrobble_dedup_count",
        )
        .map_err(query_error)?
        .query_row(params![user.as_str()], |row| u64_col(row, 0))
        .map_err(query_error)?;
    let cap_u64 = u64::try_from(cap).unwrap_or(u64::MAX);
    if count > cap_u64 {
        let excess = i64::try_from(count - cap_u64).unwrap_or(i64::MAX);
        // Exclude the just-claimed `op_id` so a same-millisecond burst cannot
        // evict the key that was just accepted.
        let deleted = exec(
            sql,
            "DELETE FROM activity_scrobble_dedup WHERE user = ?1 AND op_id IN (\
               SELECT op_id FROM activity_scrobble_dedup \
               WHERE user = ?1 AND op_id != ?3 \
               ORDER BY recorded_at ASC, op_id ASC LIMIT ?2\
             )",
            params![user.as_str(), excess, op_id],
        )?;
        if deleted > 0 {
            exec(
                sql,
                "UPDATE activity_sync \
                 SET scrobble_dedup_count = max(0, scrobble_dedup_count - ?2) \
                 WHERE user = ?1",
                params![user.as_str(), as_i64(deleted)],
            )?;
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::sync_read::sync_since;
    use timbre_kernel::SyncCursor;

    fn open_db() -> Connection {
        let sql = Connection::open_in_memory().unwrap();
        sql.execute_batch(include_str!("../schema.sql")).unwrap();
        sql.execute_batch(include_str!("../sync.sql")).unwrap();
        sql
    }

    #[test]
    fn same_ms_scrobble_dedup_pruning_never_evicts_just_claimed_key() {
        let sql = open_db();
        let alice = UserName::normalize("alice").unwrap();
        let same_ts = 1_700_000_000_000i64;
        assert!(claim_scrobble_op_capped(&sql, &alice, "op-b", same_ts, 2).unwrap());
        assert!(claim_scrobble_op_capped(&sql, &alice, "op-c", same_ts, 2).unwrap());
        assert!(claim_scrobble_op_capped(&sql, &alice, "0000", same_ts, 2).unwrap());
        assert!(!claim_scrobble_op_capped(&sql, &alice, "0000", same_ts, 2).unwrap());

        let count: i64 = sql
            .query_row(
                "SELECT scrobble_dedup_count FROM activity_sync WHERE user = 'alice'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count, 2);
        let remaining: Vec<String> = all(
            &sql,
            "SELECT op_id FROM activity_scrobble_dedup WHERE user = 'alice' ORDER BY op_id ASC",
            [],
            |r| r.get(0),
        )
        .unwrap();
        assert_eq!(remaining, vec!["0000", "op-c"]);
    }

    #[test]
    fn tombstone_pruning_tracks_count_and_triggers_reset_required() {
        let sql = open_db();
        let alice = UserName::normalize("alice").unwrap();
        let mut last = 0;
        for id in ["t1", "t2", "t3", "t4"] {
            last = record_tombstone_unpruned(
                &sql,
                &alice,
                ActivityTombstoneKind::Star(ItemKind::Track),
                id,
            )
            .unwrap();
        }
        prune_tombstones_to(&sql, &alice, last, 2).unwrap();
        let (count, pruned): (i64, i64) = sql
            .query_row(
                "SELECT tombstone_count, pruned_through_seq FROM activity_sync WHERE user = 'alice'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(count, 2);
        assert_eq!(pruned, 2);

        let stale = sync_since(&sql, &alice, SyncCursor::Delta(1), 50, false).unwrap();
        assert!(stale.reset_required);
        assert_eq!(stale.next_cursor, SyncCursor::START);
        assert_eq!(stale.tombstones, []);

        let boundary = sync_since(&sql, &alice, SyncCursor::Delta(2), 50, false).unwrap();
        assert!(!boundary.reset_required);
        assert_eq!(boundary.tombstones.len(), 2);

        let full = sync_since(&sql, &alice, SyncCursor::START, 50, false).unwrap();
        assert!(!full.reset_required);
        assert_eq!(full.next_cursor, SyncCursor::Delta(4));
        assert_eq!(full.tombstones, []);
    }
}
