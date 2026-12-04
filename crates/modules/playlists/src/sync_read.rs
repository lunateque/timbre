//! Keyset-paginated delta sync read path (`Playlists::sync_since`).

use crate::config::shared_db;
use crate::failures::PlaylistsFailure;
use crate::log_events;
use crate::service::{catalog_durations, tally_counts, to_summary};
use crate::store::{self, PlaylistRow, all, map_row, optional};
use crate::sync::u64_col;
use crate::validate::check_actor;
use std::time::Duration;
use timbre_edge_sqlite::failures::query_error;
use timbre_edge_sqlite::rusqlite::{Connection, params};
use timbre_kernel::identity::UserName;
use timbre_kernel::page::Window;
use timbre_kernel::playlists::{PlaylistSyncPage, PlaylistTombstone};
use timbre_kernel::{Ctx, Fallible, log};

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
    since: i64,
    fetch: i64,
) -> Fallible<Vec<(u64, RawChange)>> {
    let mut changes: Vec<(u64, RawChange)> = Vec::new();
    for (seq, row) in all(
        sql,
        &format!(
            "SELECT {}, change_seq FROM playlists_lists \
             WHERE owner = ?1 AND change_seq > ?2 ORDER BY change_seq ASC, id ASC LIMIT ?3",
            store::COLUMNS
        ),
        params![actor.as_str(), since, fetch],
        |r| Ok((u64_col(r, 7)?, map_row(r)?)),
    )? {
        changes.push((seq, RawChange::Row(row)));
    }
    for (seq, row) in all(
        sql,
        &format!(
            "SELECT {}, change_seq FROM playlists_lists \
             WHERE public = 1 AND owner != ?1 AND change_seq > ?2 \
             ORDER BY change_seq ASC, id ASC LIMIT ?3",
            store::COLUMNS
        ),
        params![actor.as_str(), since, fetch],
        |r| Ok((u64_col(r, 7)?, map_row(r)?)),
    )? {
        changes.push((seq, RawChange::Row(row)));
    }
    for (seq, id) in all(
        sql,
        "SELECT seq, playlist_id FROM playlists_tombstones \
         WHERE audience = 'all' AND seq > ?1 ORDER BY seq ASC LIMIT ?2",
        params![since, fetch],
        |r| Ok((u64_col(r, 0)?, r.get::<_, String>(1)?)),
    )? {
        changes.push((seq, RawChange::Tombstone(id)));
    }
    for (seq, id) in all(
        sql,
        "SELECT seq, playlist_id FROM playlists_tombstones \
         WHERE owner = ?1 AND audience = 'owner' AND seq > ?2 ORDER BY seq ASC LIMIT ?3",
        params![actor.as_str(), since, fetch],
        |r| Ok((u64_col(r, 0)?, r.get::<_, String>(1)?)),
    )? {
        changes.push((seq, RawChange::Tombstone(id)));
    }
    for (seq, id) in all(
        sql,
        "SELECT seq, playlist_id FROM playlists_tombstones \
         WHERE audience = 'others' AND owner != ?1 AND seq > ?2 ORDER BY seq ASC LIMIT ?3",
        params![actor.as_str(), since, fetch],
        |r| Ok((u64_col(r, 0)?, r.get::<_, String>(1)?)),
    )? {
        changes.push((seq, RawChange::Tombstone(id)));
    }
    Ok(changes)
}

/// Keyset-paginated delta sync of playlists and tombstones visible to `actor`.
pub(crate) fn sync_since(
    ctx: &Ctx,
    actor: &UserName,
    since: u64,
    limit: usize,
) -> Fallible<PlaylistSyncPage> {
    check_actor(ctx, actor)?;
    if limit == 0 {
        return Err(
            PlaylistsFailure::InvalidInput("Sync limit must be between 1 and 500.").boxed(),
        );
    }
    Window::check_limit(limit)?;
    let since_i64 = i64::try_from(since).unwrap_or(i64::MAX);
    let fetch = i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX);

    let (latest_seq, next_since, has_more, reset_required, selected) =
        shared_db(ctx)?.get(ctx)?.read_transaction(|sql| {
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
            if since > 0 && (since < effective_pruned || since > latest_seq) {
                return Ok((latest_seq, 0, false, true, Vec::new()));
            }
            let mut changes = collect_visible_changes(sql, actor, since_i64, fetch)?;
            changes.sort_by_key(|(seq, _)| *seq);
            let has_more = changes.len() > limit;
            changes.truncate(limit);
            let next_since = if has_more {
                changes.last().map_or(since, |(seq, _)| *seq)
            } else {
                latest_seq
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
            Ok((latest_seq, next_since, has_more, false, selected))
        })?;

    if reset_required {
        return Ok(PlaylistSyncPage {
            latest_seq,
            next_since: 0,
            has_more: false,
            reset_required: true,
            playlists: Vec::new(),
            tombstones: Vec::new(),
        });
    }

    hydrate_sync_page(ctx, latest_seq, next_since, has_more, selected)
}

fn hydrate_sync_page(
    ctx: &Ctx,
    latest_seq: u64,
    next_since: u64,
    has_more: bool,
    selected: Vec<(u64, Entry)>,
) -> Fallible<PlaylistSyncPage> {
    let flat_refs: Vec<&str> = selected
        .iter()
        .filter_map(|(_, entry)| match entry {
            Entry::Playlist(_, counts) => Some(counts),
            Entry::Tombstone(_) => None,
        })
        .flat_map(|counts| counts.iter().map(|(id, _)| id.as_str()))
        .collect();
    let durations = catalog_durations(ctx, &flat_refs)?;

    let mut playlists = Vec::new();
    let mut tombstones = Vec::new();
    for (seq, entry) in selected {
        match entry {
            Entry::Playlist(row, counts) => {
                let (count, duration) = if let Some(ref map) = durations {
                    tally_counts(&counts, map)
                } else {
                    let total = counts
                        .iter()
                        .fold(0u64, |acc, (_, c)| acc.saturating_add(*c));
                    (total, Duration::ZERO)
                };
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
        next_since,
        has_more,
        reset_required: false,
        playlists,
        tombstones,
    })
}
