//! Monotonic playlist sequence allocation and visibility-aware tombstone
//! maintenance with per-owner and shared retention bounds.

use crate::store::{all, exec, optional};
use timbre_edge_sqlite::failures::query_error;
use timbre_edge_sqlite::rusqlite::{Connection, Row, params};
use timbre_kernel::Fallible;
use timbre_kernel::identity::UserName;

/// Hard ceiling on private `'owner'` tombstones retained per user so one user's
/// churn cannot evict another user's private tombstones.
const MAX_OWNER_TOMBSTONES_PER_USER: usize = 10_000;
/// Hard ceiling on shared (`'others'` and `'all'`) tombstones across the server.
const MAX_SHARED_TOMBSTONES: usize = 50_000;

/// Who should observe a playlist tombstone in `sync_since`.
#[derive(Clone, Copy)]
pub(crate) enum Audience {
    /// Only the owner (a private playlist was deleted; never leak its id to others).
    Owner,
    /// Only non-owners (a public playlist became private or a user was purged).
    Others,
    /// Both the owner and non-owners (a public or previously-public playlist was deleted).
    All,
}

impl Audience {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Owner => "owner",
            Self::Others => "others",
            Self::All => "all",
        }
    }
}

pub(crate) fn u64_col(row: &Row<'_>, idx: usize) -> timbre_edge_sqlite::rusqlite::Result<u64> {
    let raw: i64 = row.get(idx)?;
    u64::try_from(raw)
        .map_err(|_| timbre_edge_sqlite::rusqlite::Error::IntegralValueOutOfRange(idx, raw))
}

/// Allocate the next strictly increasing playlist sequence number inside the
/// active write transaction.
pub(crate) fn next_seq(sql: &Connection) -> Fallible<i64> {
    sql.prepare_cached("UPDATE playlists_sync SET seq = seq + 1 WHERE id = 1 RETURNING seq")
        .map_err(query_error)?
        .query_row([], |row| row.get(0))
        .map_err(query_error)
}

/// Remove any existing tombstone for `playlist_id` (for example when a private
/// playlist becomes public again) and adjust the corresponding bucket counter.
pub(crate) fn clear_tombstone(sql: &Connection, playlist_id: &str) -> Fallible {
    let removed: Vec<(String, String)> = all(
        sql,
        "DELETE FROM playlists_tombstones WHERE playlist_id = ?1 RETURNING owner, audience",
        params![playlist_id],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?;
    let mut shared_removed = 0i64;
    for (owner, audience) in removed {
        if audience == "owner" {
            exec(
                sql,
                "UPDATE playlists_owner_sync \
                 SET tombstone_count = max(0, tombstone_count - 1) \
                 WHERE owner = ?1",
                params![owner],
            )?;
        } else {
            shared_removed = shared_removed.saturating_add(1);
        }
    }
    if shared_removed > 0 {
        exec(
            sql,
            "UPDATE playlists_sync \
             SET shared_tombstone_count = max(0, shared_tombstone_count - ?1) \
             WHERE id = 1",
            params![shared_removed],
        )?;
    }
    Ok(())
}

/// Record one visibility-scoped tombstone, superseding any earlier tombstone
/// for the same playlist and pruning only the affected bucket when over cap.
pub(crate) fn record_tombstone(
    sql: &Connection,
    playlist_id: &str,
    owner: &str,
    audience: Audience,
) -> Fallible {
    record_tombstone_capped(
        sql,
        playlist_id,
        owner,
        audience,
        MAX_OWNER_TOMBSTONES_PER_USER,
        MAX_SHARED_TOMBSTONES,
    )
}

pub(crate) fn record_tombstone_capped(
    sql: &Connection,
    playlist_id: &str,
    owner: &str,
    audience: Audience,
    owner_cap: usize,
    shared_cap: usize,
) -> Fallible {
    let count = insert_tombstone_unpruned(sql, playlist_id, owner, audience)?;
    match audience {
        Audience::Owner => prune_owner_tombstones_to(sql, owner, count, owner_cap),
        Audience::Others | Audience::All => prune_shared_tombstones_to(sql, count, shared_cap),
    }
}

fn insert_tombstone_unpruned(
    sql: &Connection,
    playlist_id: &str,
    owner: &str,
    audience: Audience,
) -> Fallible<u64> {
    clear_tombstone(sql, playlist_id)?;
    let seq = next_seq(sql)?;
    exec(
        sql,
        "INSERT INTO playlists_tombstones(seq, playlist_id, owner, audience) VALUES(?1, ?2, ?3, ?4)",
        params![seq, playlist_id, owner, audience.as_str()],
    )?;
    match audience {
        Audience::Owner => sql
            .prepare_cached(
                "INSERT INTO playlists_owner_sync(owner, tombstone_count, pruned_through_seq) \
                 VALUES(?1, 1, 0) \
                 ON CONFLICT(owner) DO UPDATE SET tombstone_count = tombstone_count + 1 \
                 RETURNING tombstone_count",
            )
            .map_err(query_error)?
            .query_row(params![owner], |row| u64_col(row, 0))
            .map_err(query_error),
        Audience::Others | Audience::All => sql
            .prepare_cached(
                "UPDATE playlists_sync \
                 SET shared_tombstone_count = shared_tombstone_count + 1 \
                 WHERE id = 1 \
                 RETURNING shared_tombstone_count",
            )
            .map_err(query_error)?
            .query_row([], |row| u64_col(row, 0))
            .map_err(query_error),
    }
}

/// Record deletion of a playlist, preserving visibility for non-owners if the
/// playlist was public or had a pending `'others'` visibility-revocation tombstone.
pub(crate) fn record_delete_tombstone(
    sql: &Connection,
    playlist_id: &str,
    owner: &str,
    was_public: bool,
) -> Fallible {
    let had_public_tombstone = optional(
        sql,
        "SELECT 1 FROM playlists_tombstones WHERE playlist_id = ?1 AND audience IN ('others', 'all')",
        params![playlist_id],
        |row| row.get::<_, i64>(0),
    )?
    .is_some();
    let audience = if was_public || had_public_tombstone {
        Audience::All
    } else {
        Audience::Owner
    };
    record_tombstone(sql, playlist_id, owner, audience)
}

/// Remove private tombstones and per-owner sync state of a purged user while
/// recording `'others'` deletion tombstones for any playlists other users could
/// have cached (so a later recreated account with the same name never receives
/// the old account's tombstones).
pub(crate) fn record_user_purge(
    sql: &Connection,
    owner: &UserName,
    removed: &[(String, bool)],
) -> Fallible {
    let mut shared_count: Option<u64> = None;
    for (id, was_public) in removed {
        let had_public_tombstone = optional(
            sql,
            "SELECT 1 FROM playlists_tombstones WHERE playlist_id = ?1 AND audience IN ('others', 'all')",
            params![id.as_str()],
            |row| row.get::<_, i64>(0),
        )?
        .is_some();
        if *was_public || had_public_tombstone {
            shared_count = Some(insert_tombstone_unpruned(
                sql,
                id,
                owner.as_str(),
                Audience::Others,
            )?);
        }
    }
    if let Some(count) = shared_count {
        prune_shared_tombstones_to(sql, count, MAX_SHARED_TOMBSTONES)?;
    }
    exec(
        sql,
        "UPDATE playlists_tombstones SET audience = 'others' \
         WHERE owner = ?1 AND audience = 'all'",
        params![owner.as_str()],
    )?;
    exec(
        sql,
        "DELETE FROM playlists_tombstones WHERE owner = ?1 AND audience = 'owner'",
        params![owner.as_str()],
    )?;
    exec(
        sql,
        "DELETE FROM playlists_owner_sync WHERE owner = ?1",
        params![owner.as_str()],
    )?;
    Ok(())
}

fn prune_owner_tombstones_to(sql: &Connection, owner: &str, count: u64, cap: usize) -> Fallible {
    let cap_u64 = u64::try_from(cap).unwrap_or(u64::MAX);
    if count <= cap_u64 {
        return Ok(());
    }
    let excess = i64::try_from(count - cap_u64).unwrap_or(i64::MAX);
    let deleted_seqs = all(
        sql,
        "DELETE FROM playlists_tombstones WHERE seq IN (\
           SELECT seq FROM playlists_tombstones \
           WHERE owner = ?1 AND audience = 'owner' \
           ORDER BY seq ASC LIMIT ?2\
         ) RETURNING seq",
        params![owner, excess],
        |row| row.get::<_, i64>(0),
    )?;
    if let Some(&max_seq) = deleted_seqs.iter().max() {
        let dec = i64::try_from(deleted_seqs.len()).unwrap_or(i64::MAX);
        exec(
            sql,
            "UPDATE playlists_owner_sync \
             SET tombstone_count = max(0, tombstone_count - ?2), \
                 pruned_through_seq = max(pruned_through_seq, ?3) \
             WHERE owner = ?1",
            params![owner, dec, max_seq],
        )?;
    }
    Ok(())
}

fn prune_shared_tombstones_to(sql: &Connection, count: u64, cap: usize) -> Fallible {
    let cap_u64 = u64::try_from(cap).unwrap_or(u64::MAX);
    if count <= cap_u64 {
        return Ok(());
    }
    let excess_u64 = count - cap_u64;
    let excess_usize = usize::try_from(excess_u64).unwrap_or(usize::MAX);
    let excess = i64::try_from(excess_u64).unwrap_or(i64::MAX);
    let mut candidates = all(
        sql,
        "SELECT seq FROM playlists_tombstones \
         WHERE audience = 'all' ORDER BY seq ASC LIMIT ?1",
        params![excess],
        |row| row.get::<_, i64>(0),
    )?;
    candidates.extend(all(
        sql,
        "SELECT seq FROM playlists_tombstones \
         WHERE audience = 'others' ORDER BY seq ASC LIMIT ?1",
        params![excess],
        |row| row.get::<_, i64>(0),
    )?);
    candidates.sort_unstable();
    candidates.truncate(excess_usize);

    let mut deleted = 0i64;
    let mut max_seq = 0i64;
    for seq in candidates {
        let n = exec(
            sql,
            "DELETE FROM playlists_tombstones WHERE seq = ?1",
            params![seq],
        )?;
        if n > 0 {
            deleted = deleted.saturating_add(i64::try_from(n).unwrap_or(i64::MAX));
            max_seq = max_seq.max(seq);
        }
    }
    if deleted > 0 {
        exec(
            sql,
            "UPDATE playlists_sync \
             SET shared_tombstone_count = max(0, shared_tombstone_count - ?1), \
                 pruned_through_seq = max(pruned_through_seq, ?2) \
             WHERE id = 1",
            params![deleted, max_seq],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open_db() -> Connection {
        let sql = Connection::open_in_memory().unwrap();
        sql.execute_batch(include_str!("schema.sql")).unwrap();
        sql.execute_batch(include_str!("sync.sql")).unwrap();
        sql
    }

    #[test]
    fn per_owner_tombstone_pruning_isolates_tenants_and_shared_bucket() {
        let sql = open_db();
        // seq 1: shared, seq 2: bob private, seq 3..=6: alice private (cap 2).
        record_tombstone_capped(&sql, "pub-1", "alice", Audience::All, 2, 2).unwrap();
        record_tombstone_capped(&sql, "bob-1", "bob", Audience::Owner, 2, 2).unwrap();
        for id in ["a-1", "a-2", "a-3", "a-4"] {
            record_tombstone_capped(&sql, id, "alice", Audience::Owner, 2, 2).unwrap();
        }

        let (alice_count, alice_pruned): (i64, i64) = sql
            .query_row(
                "SELECT tombstone_count, pruned_through_seq \
                 FROM playlists_owner_sync WHERE owner = 'alice'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(alice_count, 2);
        assert_eq!(alice_pruned, 4);

        let (bob_count, bob_pruned): (i64, i64) = sql
            .query_row(
                "SELECT tombstone_count, pruned_through_seq \
                 FROM playlists_owner_sync WHERE owner = 'bob'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(bob_count, 1);
        assert_eq!(bob_pruned, 0);

        let (shared_count, shared_pruned): (i64, i64) = sql
            .query_row(
                "SELECT shared_tombstone_count, pruned_through_seq \
                 FROM playlists_sync WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(shared_count, 1);
        assert_eq!(shared_pruned, 0);

        // Shared bucket pruning evicts only oldest shared row (seq 1) and keeps Bob's.
        record_tombstone_capped(&sql, "pub-2", "alice", Audience::Others, 2, 2).unwrap();
        record_tombstone_capped(&sql, "pub-3", "bob", Audience::All, 2, 2).unwrap();
        let (shared_count2, shared_pruned2): (i64, i64) = sql
            .query_row(
                "SELECT shared_tombstone_count, pruned_through_seq \
                 FROM playlists_sync WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(shared_count2, 2);
        assert_eq!(shared_pruned2, 1);

        let remaining: Vec<String> = all(
            &sql,
            "SELECT playlist_id FROM playlists_tombstones ORDER BY seq ASC",
            [],
            |r| r.get(0),
        )
        .unwrap();
        assert_eq!(remaining, vec!["bob-1", "a-3", "a-4", "pub-2", "pub-3"]);
    }
}
