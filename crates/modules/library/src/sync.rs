//! Monotonic catalog change sequence allocation, tombstone maintenance, and
//! keyset-paginated delta sync (`Catalog::sync_since`).

use crate::failures::LibraryFailure;
use crate::store::{all, exec, one, unsigned};
use timbre_edge_sqlite::rusqlite::{Connection, params};
use timbre_kernel::Fallible;
use timbre_kernel::catalog::{CatalogEntityKind, CatalogSyncPage, CatalogTombstone};
use timbre_kernel::page::Window;

/// Hard ceiling on retained tombstones so repeated scans cannot grow the table
/// without bound.
const MAX_TOMBSTONES: usize = 100_000;

const fn kind_label(kind: CatalogEntityKind) -> &'static str {
    match kind {
        CatalogEntityKind::Artist => "artist",
        CatalogEntityKind::Album => "album",
        CatalogEntityKind::Track => "track",
    }
}

fn parse_kind(label: &str) -> Option<CatalogEntityKind> {
    match label {
        "artist" => Some(CatalogEntityKind::Artist),
        "album" => Some(CatalogEntityKind::Album),
        "track" => Some(CatalogEntityKind::Track),
        _ => None,
    }
}

/// Allocate the next strictly increasing catalog sequence number inside the
/// active write transaction.
pub(crate) fn next_seq(sql: &Connection) -> Fallible<i64> {
    one(
        sql,
        "UPDATE library_state SET sync_seq = sync_seq + 1 WHERE id = 1 RETURNING sync_seq",
        [],
        |row| row.get(0),
    )
}

/// Remove any superseded tombstone for `(kind, id)` when an entity is upserted.
pub(crate) fn clear_tombstone(sql: &Connection, kind: CatalogEntityKind, id: i64) -> Fallible {
    let entity = id.to_string();
    let deleted = exec(
        sql,
        "DELETE FROM library_tombstones WHERE kind = ?1 AND entity_id = ?2",
        params![kind_label(kind), entity],
    )?;
    if deleted > 0 {
        let dec = i64::try_from(deleted).unwrap_or(i64::MAX);
        exec(
            sql,
            "UPDATE library_state \
             SET tombstone_count = max(0, tombstone_count - ?1) \
             WHERE id = 1",
            [dec],
        )?;
    }
    Ok(())
}

/// Record tombstones for removed entity ids, deduplicating per `(kind, entity_id)`
/// and keeping total rows bounded without full-table counts.
pub(crate) fn record_tombstones(
    sql: &Connection,
    kind: CatalogEntityKind,
    ids: &[i64],
) -> Fallible {
    record_tombstones_capped(sql, kind, ids, MAX_TOMBSTONES)
}

fn record_tombstones_capped(
    sql: &Connection,
    kind: CatalogEntityKind,
    ids: &[i64],
    cap: usize,
) -> Fallible {
    if ids.is_empty() {
        return Ok(());
    }
    let label = kind_label(kind);
    let mut net_delta = 0i64;
    for &id in ids {
        let entity = id.to_string();
        let removed = exec(
            sql,
            "DELETE FROM library_tombstones WHERE kind = ?1 AND entity_id = ?2",
            params![label, entity],
        )?;
        let seq = next_seq(sql)?;
        exec(
            sql,
            "INSERT INTO library_tombstones(seq, kind, entity_id) VALUES(?1, ?2, ?3)",
            params![seq, label, entity],
        )?;
        let removed_i64 = i64::try_from(removed).unwrap_or(i64::MAX);
        net_delta = net_delta.saturating_add(1).saturating_sub(removed_i64);
    }
    let count: u64 = one(
        sql,
        "UPDATE library_state \
         SET tombstone_count = max(0, tombstone_count + ?1) \
         WHERE id = 1 \
         RETURNING tombstone_count",
        [net_delta],
        |row| unsigned(row, 0),
    )?;
    prune_tombstones_to(sql, count, cap)
}

fn prune_tombstones_to(sql: &Connection, count: u64, cap: usize) -> Fallible {
    let cap_u64 = u64::try_from(cap).unwrap_or(u64::MAX);
    if count <= cap_u64 {
        return Ok(());
    }
    let excess = i64::try_from(count - cap_u64).unwrap_or(i64::MAX);
    let deleted_seqs = all(
        sql,
        "DELETE FROM library_tombstones WHERE seq IN (\
           SELECT seq FROM library_tombstones ORDER BY seq ASC LIMIT ?1\
         ) RETURNING seq",
        params![excess],
        |row| row.get::<_, i64>(0),
    )?;
    if let Some(&max_seq) = deleted_seqs.iter().max() {
        let dec = i64::try_from(deleted_seqs.len()).unwrap_or(i64::MAX);
        exec(
            sql,
            "UPDATE library_state \
             SET tombstone_count = max(0, tombstone_count - ?1), \
                 pruned_through_seq = max(pruned_through_seq, ?2) \
             WHERE id = 1",
            params![dec, max_seq],
        )?;
    }
    Ok(())
}

/// Bump `change_seq` on an existing track that already belongs to an album.
/// Newly inserted tracks (`album_id IS NULL`) wait until `albums::regroup`
/// assigns their album so `sync_since` never exposes half-grouped tracks.
pub(crate) fn touch_track_if_grouped(sql: &Connection, track: i64) -> Fallible {
    let grouped: bool = one(
        sql,
        "SELECT album_id IS NOT NULL FROM library_tracks WHERE id = ?1",
        [track],
        |row| row.get(0),
    )?;
    if grouped {
        let seq = next_seq(sql)?;
        exec(
            sql,
            "UPDATE library_tracks SET change_seq = ?1 WHERE id = ?2",
            params![seq, track],
        )?;
        clear_tombstone(sql, CatalogEntityKind::Track, track)?;
    }
    Ok(())
}

/// Distinct artist ids currently linked to a track or album.
pub(crate) fn credit_artists(
    sql: &Connection,
    track: Option<i64>,
    album: Option<i64>,
) -> Fallible<Vec<i64>> {
    all(
        sql,
        "SELECT DISTINCT artist_id FROM library_credits WHERE track_id = ?1 OR album_id = ?2",
        params![track, album],
        |row| row.get(0),
    )
}

/// Bump `change_seq` on surviving artists whose album counts or roles changed.
pub(crate) fn touch_surviving_artists(sql: &Connection, artists: &[i64]) -> Fallible {
    for &artist in artists {
        let exists: bool = one(
            sql,
            "SELECT EXISTS(SELECT 1 FROM library_artists WHERE id = ?1)",
            [artist],
            |row| row.get(0),
        )?;
        if exists {
            let seq = next_seq(sql)?;
            exec(
                sql,
                "UPDATE library_artists SET change_seq = ?1 WHERE id = ?2",
                params![seq, artist],
            )?;
        }
    }
    Ok(())
}

/// Touch artists that were previously credited on a track or album and dropped
/// by a credit rewrite, skipping artists already updated in `kept`.
pub(crate) fn touch_dropped_artists(sql: &Connection, before: &[i64], kept: &[i64]) -> Fallible {
    let dropped: Vec<i64> = before
        .iter()
        .copied()
        .filter(|id| !kept.contains(id))
        .collect();
    touch_surviving_artists(sql, &dropped)
}

enum Change {
    Artist(i64),
    Album(i64),
    Track(i64),
    Tombstone(CatalogEntityKind, String),
}

fn collect_changes(sql: &Connection, since: i64, fetch: i64) -> Fallible<Vec<(u64, u8, Change)>> {
    let mut entries = Vec::new();
    for (seq, id) in all(
        sql,
        "SELECT change_seq, id FROM library_artists \
         WHERE change_seq > ?1 ORDER BY change_seq ASC, id ASC LIMIT ?2",
        params![since, fetch],
        |row| Ok((unsigned(row, 0)?, row.get::<_, i64>(1)?)),
    )? {
        entries.push((seq, 0, Change::Artist(id)));
    }
    for (seq, id) in all(
        sql,
        "SELECT change_seq, id FROM library_albums \
         WHERE change_seq > ?1 ORDER BY change_seq ASC, id ASC LIMIT ?2",
        params![since, fetch],
        |row| Ok((unsigned(row, 0)?, row.get::<_, i64>(1)?)),
    )? {
        entries.push((seq, 1, Change::Album(id)));
    }
    for (seq, id) in all(
        sql,
        "SELECT change_seq, id FROM library_tracks \
         WHERE album_id IS NOT NULL AND change_seq > ?1 ORDER BY change_seq ASC, id ASC LIMIT ?2",
        params![since, fetch],
        |row| Ok((unsigned(row, 0)?, row.get::<_, i64>(1)?)),
    )? {
        entries.push((seq, 2, Change::Track(id)));
    }
    for (seq, kind_str, entity_id) in all(
        sql,
        "SELECT seq, kind, entity_id FROM library_tombstones \
         WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
        params![since, fetch],
        |row| {
            Ok((
                unsigned(row, 0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        },
    )? {
        if let Some(kind) = parse_kind(&kind_str) {
            entries.push((seq, 3, Change::Tombstone(kind, entity_id)));
        }
    }
    Ok(entries)
}

/// Validate that `limit` is within `1..=MAX_PAGE_LIMIT`.
pub(crate) fn check_sync_limit(limit: usize) -> Fallible {
    if limit == 0 {
        return Err(LibraryFailure::InvalidInput("Sync limit must be between 1 and 500.").boxed());
    }
    Window::check_limit(limit)
}

/// Read one keyset-paginated delta page strictly after `since` inside a single
/// read transaction snapshot.
pub(crate) fn sync_since(sql: &Connection, since: u64, limit: usize) -> Fallible<CatalogSyncPage> {
    check_sync_limit(limit)?;
    let (latest_seq, pruned_through_seq): (u64, u64) = one(
        sql,
        "SELECT sync_seq, pruned_through_seq FROM library_state WHERE id = 1",
        [],
        |row| Ok((unsigned(row, 0)?, unsigned(row, 1)?)),
    )?;
    if since > 0 && (since < pruned_through_seq || since > latest_seq) {
        return Ok(CatalogSyncPage {
            latest_seq,
            next_since: 0,
            has_more: false,
            reset_required: true,
            artists: Vec::new(),
            albums: Vec::new(),
            tracks: Vec::new(),
            tombstones: Vec::new(),
        });
    }
    let since_i64 = i64::try_from(since).unwrap_or(i64::MAX);
    let fetch = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);

    let mut entries = collect_changes(sql, since_i64, fetch)?;
    entries.sort_by_key(|(seq, ord, _)| (*seq, *ord));
    let has_more = entries.len() > limit;
    entries.truncate(limit);

    let next_since = if has_more {
        entries.last().map_or(since, |(seq, _, _)| *seq)
    } else {
        latest_seq
    };

    let mut artists = Vec::new();
    let mut albums = Vec::new();
    let mut tracks = Vec::new();
    let mut tombstones = Vec::new();
    for (seq, _, change) in entries {
        match change {
            Change::Artist(id) => artists.push(crate::views::artist(sql, id)?),
            Change::Album(id) => albums.push(crate::views::album(sql, id)?),
            Change::Track(id) => tracks.push(crate::views::track(sql, id)?),
            Change::Tombstone(kind, id) => tombstones.push(CatalogTombstone { seq, kind, id }),
        }
    }

    Ok(CatalogSyncPage {
        latest_seq,
        next_since,
        has_more,
        reset_required: false,
        artists,
        albums,
        tracks,
        tombstones,
    })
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
    fn pruning_tracks_count_and_pruned_through_seq_for_reset_required() {
        let sql = open_db();
        record_tombstones_capped(&sql, CatalogEntityKind::Track, &[1, 2, 3, 4], 2).unwrap();
        let (count, pruned): (i64, i64) = sql
            .query_row(
                "SELECT tombstone_count, pruned_through_seq FROM library_state WHERE id = 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(count, 2);
        assert_eq!(pruned, 2);

        clear_tombstone(&sql, CatalogEntityKind::Track, 3).unwrap();
        let count_after: i64 = sql
            .query_row(
                "SELECT tombstone_count FROM library_state WHERE id = 1",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(count_after, 1);

        let initial = sync_since(&sql, 0, 50).unwrap();
        assert!(!initial.reset_required);
        assert_eq!(initial.tombstones.len(), 1);
        assert_eq!(initial.tombstones[0].id, "4");

        let stale = sync_since(&sql, 1, 50).unwrap();
        assert!(stale.reset_required);
        assert_eq!(stale.next_since, 0);
        assert!(!stale.has_more);
        assert_eq!(stale.tombstones, []);

        let boundary = sync_since(&sql, 2, 50).unwrap();
        assert!(!boundary.reset_required);
        assert_eq!(boundary.tombstones.len(), 1);
        assert_eq!(boundary.tombstones[0].id, "4");

        let future = sync_since(&sql, initial.latest_seq + 1, 50).unwrap();
        assert!(future.reset_required);
        assert_eq!(future.next_since, 0);
    }
}
