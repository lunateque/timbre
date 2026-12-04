//! Keyset-paginated read side of catalog bootstrap and delta sync
//! (`Catalog::sync_since`).

use crate::failures::LibraryFailure;
use crate::store::{all, one, unsigned};
use crate::sync::parse_kind;
use timbre_edge_sqlite::rusqlite::{Connection, params};
use timbre_kernel::catalog::{CatalogEntityKind, CatalogSyncPage, CatalogTombstone};
use timbre_kernel::page::Window;
use timbre_kernel::{Fallible, SyncCursor};

enum Change {
    Artist(i64),
    Album(i64),
    Track(i64),
    Tombstone(CatalogEntityKind, String),
}

fn collect_changes(
    sql: &Connection,
    after: i64,
    ceiling: i64,
    fetch: i64,
    include_tombstones: bool,
) -> Fallible<Vec<(u64, u8, Change)>> {
    let mut entries = Vec::new();
    for (seq, id) in all(
        sql,
        "SELECT change_seq, id FROM library_artists \
         WHERE change_seq > ?1 AND change_seq <= ?2 ORDER BY change_seq ASC, id ASC LIMIT ?3",
        params![after, ceiling, fetch],
        |row| Ok((unsigned(row, 0)?, row.get::<_, i64>(1)?)),
    )? {
        entries.push((seq, 0, Change::Artist(id)));
    }
    for (seq, id) in all(
        sql,
        "SELECT change_seq, id FROM library_albums \
         WHERE change_seq > ?1 AND change_seq <= ?2 ORDER BY change_seq ASC, id ASC LIMIT ?3",
        params![after, ceiling, fetch],
        |row| Ok((unsigned(row, 0)?, row.get::<_, i64>(1)?)),
    )? {
        entries.push((seq, 1, Change::Album(id)));
    }
    for (seq, id) in all(
        sql,
        "SELECT change_seq, id FROM library_tracks \
         WHERE album_id IS NOT NULL AND change_seq > ?1 AND change_seq <= ?2 \
         ORDER BY change_seq ASC, id ASC LIMIT ?3",
        params![after, ceiling, fetch],
        |row| Ok((unsigned(row, 0)?, row.get::<_, i64>(1)?)),
    )? {
        entries.push((seq, 2, Change::Track(id)));
    }
    if include_tombstones {
        for (seq, kind_str, entity_id) in all(
            sql,
            "SELECT seq, kind, entity_id FROM library_tombstones \
             WHERE seq > ?1 ORDER BY seq ASC LIMIT ?2",
            params![after, fetch],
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
    }
    Ok(entries)
}

/// Validate `cursor` invariants and that `limit` is within `1..=MAX_PAGE_LIMIT`.
pub(crate) fn check_sync_args(cursor: SyncCursor, limit: usize) -> Fallible {
    if limit == 0 {
        return Err(LibraryFailure::InvalidInput("Sync limit must be between 1 and 500.").boxed());
    }
    Window::check_limit(limit)?;
    if let SyncCursor::Bootstrap {
        after_seq,
        snapshot_seq,
    } = cursor
        && after_seq > snapshot_seq
    {
        return Err(LibraryFailure::InvalidInput("Invalid sync cursor.").boxed());
    }
    Ok(())
}

fn reset_page(latest_seq: u64) -> CatalogSyncPage {
    CatalogSyncPage {
        latest_seq,
        next_cursor: SyncCursor::START,
        has_more: false,
        reset_required: true,
        artists: Vec::new(),
        albums: Vec::new(),
        tracks: Vec::new(),
        tombstones: Vec::new(),
    }
}

/// Read one keyset-paginated bootstrap or delta page inside a single read
/// transaction snapshot.
pub(crate) fn sync_since(
    sql: &Connection,
    cursor: SyncCursor,
    limit: usize,
) -> Fallible<CatalogSyncPage> {
    check_sync_args(cursor, limit)?;
    let (latest_seq, pruned_through_seq): (u64, u64) = one(
        sql,
        "SELECT sync_seq, pruned_through_seq FROM library_state WHERE id = 1",
        [],
        |row| Ok((unsigned(row, 0)?, unsigned(row, 1)?)),
    )?;
    let normalized = match cursor {
        SyncCursor::Delta(0) => SyncCursor::START,
        other => other,
    };
    let fetch = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);

    let (entries, has_more, next_cursor) = match normalized {
        SyncCursor::Bootstrap {
            after_seq,
            snapshot_seq,
        } => {
            if snapshot_seq > 0 && (snapshot_seq < pruned_through_seq || snapshot_seq > latest_seq)
            {
                return Ok(reset_page(latest_seq));
            }
            let anchor = if snapshot_seq == 0 {
                latest_seq
            } else {
                snapshot_seq
            };
            let after_i64 = i64::try_from(after_seq).unwrap_or(i64::MAX);
            let ceiling_i64 = i64::try_from(anchor).unwrap_or(i64::MAX);
            let mut entries = collect_changes(sql, after_i64, ceiling_i64, fetch, false)?;
            entries.sort_by_key(|(seq, ord, _)| (*seq, *ord));
            if entries.len() > limit {
                entries.truncate(limit);
                let last_seq = entries.last().map_or(after_seq, |(seq, _, _)| *seq);
                (
                    entries,
                    true,
                    SyncCursor::Bootstrap {
                        after_seq: last_seq,
                        snapshot_seq: anchor,
                    },
                )
            } else {
                let next = if anchor == 0 {
                    SyncCursor::START
                } else {
                    SyncCursor::Delta(anchor)
                };
                (entries, latest_seq > anchor, next)
            }
        }
        SyncCursor::Delta(since) => {
            if since < pruned_through_seq || since > latest_seq {
                return Ok(reset_page(latest_seq));
            }
            let since_i64 = i64::try_from(since).unwrap_or(i64::MAX);
            let mut entries = collect_changes(sql, since_i64, i64::MAX, fetch, true)?;
            entries.sort_by_key(|(seq, ord, _)| (*seq, *ord));
            let has_more = entries.len() > limit;
            entries.truncate(limit);
            let next = if has_more {
                SyncCursor::Delta(entries.last().map_or(since, |(seq, _, _)| *seq))
            } else {
                SyncCursor::Delta(latest_seq)
            };
            (entries, has_more, next)
        }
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
        next_cursor,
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
    use crate::sync::{clear_tombstone, record_tombstones_capped};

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

        // Bootstrap skips tombstones and anchors at latest_seq -> Delta(4).
        let initial = sync_since(&sql, SyncCursor::START, 50).unwrap();
        assert!(!initial.reset_required);
        assert!(!initial.has_more);
        assert_eq!(initial.next_cursor, SyncCursor::Delta(4));
        assert_eq!(initial.tombstones, []);

        let stale = sync_since(&sql, SyncCursor::Delta(1), 50).unwrap();
        assert!(stale.reset_required);
        assert_eq!(stale.next_cursor, SyncCursor::START);
        assert!(!stale.has_more);
        assert_eq!(stale.tombstones, []);

        let boundary = sync_since(&sql, SyncCursor::Delta(2), 50).unwrap();
        assert!(!boundary.reset_required);
        assert_eq!(boundary.tombstones.len(), 1);
        assert_eq!(boundary.tombstones[0].id, "4");

        let future = sync_since(&sql, SyncCursor::Delta(initial.latest_seq + 1), 50).unwrap();
        assert!(future.reset_required);
        assert_eq!(future.next_cursor, SyncCursor::START);

        let stale_boot = sync_since(
            &sql,
            SyncCursor::Bootstrap {
                after_seq: 0,
                snapshot_seq: 1,
            },
            50,
        )
        .unwrap();
        assert!(stale_boot.reset_required);
        assert_eq!(stale_boot.next_cursor, SyncCursor::START);

        let malformed = sync_since(
            &sql,
            SyncCursor::Bootstrap {
                after_seq: 5,
                snapshot_seq: 3,
            },
            50,
        )
        .unwrap_err();
        assert_eq!(malformed.code(), crate::failures::INVALID_INPUT);
        assert_eq!(malformed.status(), 400);
    }
}
