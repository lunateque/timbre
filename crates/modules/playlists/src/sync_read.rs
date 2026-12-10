//! Keyset-paginated bootstrap and delta sync read path (`Playlists::sync_since`).

use crate::config::shared_db;
use crate::failures::PlaylistsFailure;
use crate::log_events;
use crate::scope::{ResolvedTracks, can_see_remote, is_remote_id};
use crate::service::to_summary;
use crate::store::{self, PlaylistRow, all, map_row, optional};
use crate::sync::u64_col;
use crate::validate::check_actor;
use timbre_edge_sqlite::failures::query_error;
use timbre_edge_sqlite::rusqlite::{Connection, params};
use timbre_kernel::identity::UserName;
use timbre_kernel::page::Window;
use timbre_kernel::playlists::{PlaylistSyncPage, PlaylistTombstone};
use timbre_kernel::{Ctx, Fallible, SyncCursor, log};

enum RawChange {
    Row(PlaylistRow),
    Tombstone(String),
}

enum Entry {
    Playlist(PlaylistRow, Vec<(String, u64)>),
    Tombstone(String),
}

fn collect_visible_changes(
    sql: &Connection,
    actor: &UserName,
    after: i64,
    ceiling: i64,
    fetch: i64,
    include_tombstones: bool,
) -> Fallible<Vec<(u64, RawChange)>> {
    let mut changes: Vec<(u64, RawChange)> = Vec::new();
    for (seq, row) in all(
        sql,
        &format!(
            "SELECT {}, change_seq FROM playlists_lists \
             WHERE owner = ?1 AND change_seq > ?2 AND change_seq <= ?3 \
             ORDER BY change_seq ASC, id ASC LIMIT ?4",
            store::COLUMNS
        ),
        params![actor.as_str(), after, ceiling, fetch],
        |r| Ok((u64_col(r, 7)?, map_row(r)?)),
    )? {
        changes.push((seq, RawChange::Row(row)));
    }
    for (seq, row) in all(
        sql,
        &format!(
            "SELECT {}, change_seq FROM playlists_lists \
             WHERE public = 1 AND owner != ?1 AND change_seq > ?2 AND change_seq <= ?3 \
             ORDER BY change_seq ASC, id ASC LIMIT ?4",
            store::COLUMNS
        ),
        params![actor.as_str(), after, ceiling, fetch],
        |r| Ok((u64_col(r, 7)?, map_row(r)?)),
    )? {
        changes.push((seq, RawChange::Row(row)));
    }
    if include_tombstones {
        for (seq, id) in all(
            sql,
            "SELECT seq, playlist_id FROM playlists_tombstones \
             WHERE audience = 'all' AND seq > ?1 ORDER BY seq ASC LIMIT ?2",
            params![after, fetch],
            |r| Ok((u64_col(r, 0)?, r.get::<_, String>(1)?)),
        )? {
            changes.push((seq, RawChange::Tombstone(id)));
        }
        for (seq, id) in all(
            sql,
            "SELECT seq, playlist_id FROM playlists_tombstones \
             WHERE owner = ?1 AND audience = 'owner' AND seq > ?2 ORDER BY seq ASC LIMIT ?3",
            params![actor.as_str(), after, fetch],
            |r| Ok((u64_col(r, 0)?, r.get::<_, String>(1)?)),
        )? {
            changes.push((seq, RawChange::Tombstone(id)));
        }
        for (seq, id) in all(
            sql,
            "SELECT seq, playlist_id FROM playlists_tombstones \
             WHERE audience = 'others' AND owner != ?1 AND seq > ?2 ORDER BY seq ASC LIMIT ?3",
            params![actor.as_str(), after, fetch],
            |r| Ok((u64_col(r, 0)?, r.get::<_, String>(1)?)),
        )? {
            changes.push((seq, RawChange::Tombstone(id)));
        }
    }
    Ok(changes)
}

fn check_sync_args(cursor: SyncCursor, limit: usize) -> Fallible {
    if limit == 0 {
        return Err(
            PlaylistsFailure::InvalidInput("Sync limit must be between 1 and 500.").boxed(),
        );
    }
    Window::check_limit(limit)?;
    if let SyncCursor::Bootstrap {
        after_seq,
        snapshot_seq,
    } = cursor
        && after_seq > snapshot_seq
    {
        return Err(PlaylistsFailure::InvalidInput("Invalid sync cursor.").boxed());
    }
    Ok(())
}

struct SyncSelection {
    latest_seq: u64,
    next_cursor: SyncCursor,
    has_more: bool,
    reset_required: bool,
    selected: Vec<(u64, Entry)>,
}

fn select_sync_page(
    sql: &Connection,
    actor: &UserName,
    cursor: SyncCursor,
    limit: usize,
) -> Fallible<SyncSelection> {
    let (latest_seq, shared_pruned): (u64, u64) = sql
        .prepare_cached("SELECT seq, pruned_through_seq FROM playlists_sync WHERE id = 1")
        .map_err(query_error)?
        .query_row([], |row| Ok((u64_col(row, 0)?, u64_col(row, 1)?)))
        .map_err(query_error)?;
    let owner_pruned = optional(
        sql,
        "SELECT pruned_through_seq FROM playlists_owner_sync WHERE owner = ?1",
        params![actor.as_str()],
        |row| u64_col(row, 0),
    )?
    .unwrap_or(0);
    let effective_pruned = shared_pruned.max(owner_pruned);
    let fetch = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);

    let (changes, has_more, next_cursor) = match cursor {
        SyncCursor::Bootstrap {
            after_seq,
            snapshot_seq,
        } => {
            if snapshot_seq > 0 && (snapshot_seq < effective_pruned || snapshot_seq > latest_seq) {
                return Ok(SyncSelection {
                    latest_seq,
                    next_cursor: SyncCursor::START,
                    has_more: false,
                    reset_required: true,
                    selected: Vec::new(),
                });
            }
            let anchor = if snapshot_seq == 0 {
                latest_seq
            } else {
                snapshot_seq
            };
            let after_i64 = i64::try_from(after_seq).unwrap_or(i64::MAX);
            let ceiling_i64 = i64::try_from(anchor).unwrap_or(i64::MAX);
            let mut changes =
                collect_visible_changes(sql, actor, after_i64, ceiling_i64, fetch, false)?;
            changes.sort_by_key(|(seq, _)| *seq);
            if changes.len() > limit {
                changes.truncate(limit);
                let last_seq = changes.last().map_or(after_seq, |(seq, _)| *seq);
                (
                    changes,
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
                (changes, latest_seq > anchor, next)
            }
        }
        SyncCursor::Delta(since) => {
            if since < effective_pruned || since > latest_seq {
                return Ok(SyncSelection {
                    latest_seq,
                    next_cursor: SyncCursor::START,
                    has_more: false,
                    reset_required: true,
                    selected: Vec::new(),
                });
            }
            let since_i64 = i64::try_from(since).unwrap_or(i64::MAX);
            let mut changes =
                collect_visible_changes(sql, actor, since_i64, i64::MAX, fetch, true)?;
            changes.sort_by_key(|(seq, _)| *seq);
            let has_more = changes.len() > limit;
            changes.truncate(limit);
            let next = if has_more {
                SyncCursor::Delta(changes.last().map_or(since, |(seq, _)| *seq))
            } else {
                SyncCursor::Delta(latest_seq)
            };
            (changes, has_more, next)
        }
    };

    let mut selected = Vec::with_capacity(changes.len());
    for (seq, change) in changes {
        match change {
            RawChange::Row(row) => {
                let counts = store::entry_counts_of(sql, &row.id)?;
                selected.push((seq, Entry::Playlist(row, counts)));
            }
            RawChange::Tombstone(id) => selected.push((seq, Entry::Tombstone(id))),
        }
    }
    Ok(SyncSelection {
        latest_seq,
        next_cursor,
        has_more,
        reset_required: false,
        selected,
    })
}

/// Keyset-paginated bootstrap or delta sync of playlists and tombstones visible
/// to `actor`.
pub(crate) fn sync_since(
    ctx: &Ctx,
    actor: &UserName,
    cursor: SyncCursor,
    limit: usize,
) -> Fallible<PlaylistSyncPage> {
    check_actor(ctx, actor)?;
    check_sync_args(cursor, limit)?;
    let normalized = match cursor {
        SyncCursor::Delta(0) => SyncCursor::START,
        other => other,
    };

    let selection = shared_db(ctx)?
        .get(ctx)?
        .read_transaction(|sql| select_sync_page(sql, actor, normalized, limit))?;

    if selection.reset_required {
        return Ok(PlaylistSyncPage {
            latest_seq: selection.latest_seq,
            next_cursor: SyncCursor::START,
            has_more: false,
            reset_required: true,
            playlists: Vec::new(),
            tombstones: Vec::new(),
        });
    }

    hydrate_sync_page(
        ctx,
        actor,
        selection.latest_seq,
        selection.next_cursor,
        selection.has_more,
        selection.selected,
    )
}

fn hydrate_sync_page(
    ctx: &Ctx,
    actor: &UserName,
    latest_seq: u64,
    next_cursor: SyncCursor,
    has_more: bool,
    selected: Vec<(u64, Entry)>,
) -> Fallible<PlaylistSyncPage> {
    let mut local_refs = Vec::new();
    let mut remote_refs = Vec::new();
    for (_, entry) in &selected {
        if let Entry::Playlist(row, counts) = entry {
            let allow_remote = can_see_remote(ctx, &row.owner, actor);
            for (id, _) in counts {
                if is_remote_id(id) {
                    if allow_remote {
                        remote_refs.push(id.as_str());
                    }
                } else {
                    local_refs.push(id.as_str());
                }
            }
        }
    }
    let resolved = ResolvedTracks::resolve(ctx, actor, &local_refs, &remote_refs)?;

    let mut playlists = Vec::new();
    let mut tombstones = Vec::new();
    for (seq, entry) in selected {
        match entry {
            Entry::Playlist(row, counts) => {
                let allow_remote = can_see_remote(ctx, &row.owner, actor);
                let (count, duration) = resolved.tally(&counts, allow_remote);
                match to_summary(row, count, duration) {
                    Ok(summary) => playlists.push(summary),
                    Err(failure) if failure.code() == crate::failures::STORED_OWNER_INVALID => {
                        log!(ctx, warn, log_events::STORED_OWNER_INVALID);
                    }
                    Err(failure) => return Err(failure),
                }
            }
            Entry::Tombstone(id) => tombstones.push(PlaylistTombstone { seq, id }),
        }
    }

    Ok(PlaylistSyncPage {
        latest_seq,
        next_cursor,
        has_more,
        reset_required: false,
        playlists,
        tombstones,
    })
}
