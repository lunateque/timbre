//! Keyset-paginated read side of per-user activity bootstrap and delta sync
//! (`Activity::sync_since`).

use super::sync::parse_tombstone_kind;
use super::{all, as_i64, optional, playback as playback_db, u64_col};
use crate::failures::ActivityFailure;
use crate::validate::kind_from_code;
use timbre_edge_sqlite::rusqlite::{Connection, params};
use timbre_kernel::activity::{
    ActivitySyncPage, ActivityTombstone, Bookmark, PlayQueue, SyncedRating, SyncedStar, TrackStats,
};
use timbre_kernel::clock::from_unix_millis;
use timbre_kernel::identity::UserName;
use timbre_kernel::page::Window;
use timbre_kernel::{Fallible, SyncCursor};

enum Change {
    Star(SyncedStar),
    Rating(SyncedRating),
    TrackPlay(TrackStats),
    Bookmark(Bookmark),
    PlayQueue,
    Tombstone(ActivityTombstone),
}

struct SyncQuery<'a> {
    user: &'a str,
    after: i64,
    ceiling: i64,
    fetch: i64,
    include_remote: i64,
}

fn collect_stars_and_ratings(
    sql: &Connection,
    q: &SyncQuery<'_>,
    out: &mut Vec<(u64, Change)>,
) -> Fallible {
    for (seq, kind_code, id, starred_at) in all(
        sql,
        "SELECT change_seq, kind, item_id, starred_at FROM activity_stars \
         WHERE user = ?1 AND change_seq > ?2 AND change_seq <= ?3 \
           AND (?5 = 1 OR instr(item_id, '~') = 0) \
         ORDER BY change_seq ASC LIMIT ?4",
        params![q.user, q.after, q.ceiling, q.fetch, q.include_remote],
        |row| {
            Ok((
                u64_col(row, 0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
            ))
        },
    )? {
        if let Some(kind) = kind_from_code(kind_code) {
            out.push((
                seq,
                Change::Star(SyncedStar {
                    kind,
                    id,
                    starred_at: from_unix_millis(starred_at),
                }),
            ));
        }
    }
    for (seq, kind_code, id, rating_raw, updated_at) in all(
        sql,
        "SELECT change_seq, kind, item_id, rating, updated_at FROM activity_ratings \
         WHERE user = ?1 AND change_seq > ?2 AND change_seq <= ?3 \
           AND (?5 = 1 OR instr(item_id, '~') = 0) \
         ORDER BY change_seq ASC LIMIT ?4",
        params![q.user, q.after, q.ceiling, q.fetch, q.include_remote],
        |row| {
            Ok((
                u64_col(row, 0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, i64>(4)?,
            ))
        },
    )? {
        if let (Some(kind), Ok(rating)) = (kind_from_code(kind_code), u8::try_from(rating_raw)) {
            out.push((
                seq,
                Change::Rating(SyncedRating {
                    kind,
                    id,
                    rating,
                    updated_at: from_unix_millis(updated_at),
                }),
            ));
        }
    }
    Ok(())
}

fn collect_plays_bookmarks_and_tombstones(
    sql: &Connection,
    q: &SyncQuery<'_>,
    include_tombstones: bool,
    out: &mut Vec<(u64, Change)>,
) -> Fallible {
    for (seq, track, play_count, last_played) in all(
        sql,
        "SELECT change_seq, track_id, play_count, last_played FROM activity_track_plays \
         WHERE user = ?1 AND change_seq > ?2 AND change_seq <= ?3 \
           AND (?5 = 1 OR instr(track_id, '~') = 0) \
         ORDER BY change_seq ASC LIMIT ?4",
        params![q.user, q.after, q.ceiling, q.fetch, q.include_remote],
        |row| {
            Ok((
                u64_col(row, 0)?,
                row.get::<_, String>(1)?,
                u64_col(row, 2)?,
                row.get::<_, i64>(3)?,
            ))
        },
    )? {
        out.push((
            seq,
            Change::TrackPlay(TrackStats {
                track,
                play_count,
                last_played: Some(from_unix_millis(last_played)),
            }),
        ));
    }
    for (seq, track, position_ms, comment, created_at, updated_at) in all(
        sql,
        "SELECT change_seq, track_id, position_ms, comment, created_at, updated_at \
         FROM activity_bookmarks \
         WHERE user = ?1 AND change_seq > ?2 AND change_seq <= ?3 \
           AND (?5 = 1 OR instr(track_id, '~') = 0) \
         ORDER BY change_seq ASC LIMIT ?4",
        params![q.user, q.after, q.ceiling, q.fetch, q.include_remote],
        |row| {
            Ok((
                u64_col(row, 0)?,
                row.get::<_, String>(1)?,
                u64_col(row, 2)?,
                row.get::<_, Option<String>>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, i64>(5)?,
            ))
        },
    )? {
        out.push((
            seq,
            Change::Bookmark(Bookmark {
                track,
                position_ms,
                comment,
                created_at: from_unix_millis(created_at),
                updated_at: from_unix_millis(updated_at),
            }),
        ));
    }
    if let Some(seq) = optional(
        sql,
        "SELECT change_seq FROM activity_play_queues \
         WHERE user = ?1 AND change_seq > ?2 AND change_seq <= ?3",
        params![q.user, q.after, q.ceiling],
        |row| u64_col(row, 0),
    )? {
        out.push((seq, Change::PlayQueue));
    }
    if include_tombstones {
        for (seq, kind_str, entity_id) in all(
            sql,
            "SELECT seq, kind, entity_id FROM activity_tombstones \
             WHERE user = ?1 AND seq > ?2 \
               AND (?4 = 1 OR instr(entity_id, '~') = 0) \
             ORDER BY seq ASC LIMIT ?3",
            params![q.user, q.after, q.fetch, q.include_remote],
            |row| {
                Ok((
                    u64_col(row, 0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )? {
            if let Some(kind) = parse_tombstone_kind(&kind_str) {
                out.push((
                    seq,
                    Change::Tombstone(ActivityTombstone {
                        seq,
                        kind,
                        id: entity_id,
                    }),
                ));
            }
        }
    }
    Ok(())
}

/// Validate `cursor` invariants and that `limit` is within `1..=MAX_PAGE_LIMIT`.
pub(crate) fn check_sync_args(cursor: SyncCursor, limit: usize) -> Fallible {
    if limit == 0 {
        return Err(ActivityFailure::InvalidInput("Sync limit must be between 1 and 500.").boxed());
    }
    Window::check_limit(limit)?;
    if let SyncCursor::Bootstrap {
        after_seq,
        snapshot_seq,
    } = cursor
        && after_seq > snapshot_seq
    {
        return Err(ActivityFailure::InvalidInput("Invalid sync cursor.").boxed());
    }
    Ok(())
}

fn reset_page(latest_seq: u64) -> ActivitySyncPage {
    ActivitySyncPage {
        latest_seq,
        next_cursor: SyncCursor::START,
        has_more: false,
        reset_required: true,
        stars: Vec::new(),
        ratings: Vec::new(),
        track_plays: Vec::new(),
        bookmarks: Vec::new(),
        play_queue: None,
        tombstones: Vec::new(),
    }
}

fn collect_all(
    sql: &Connection,
    q: &SyncQuery<'_>,
    include_tombstones: bool,
) -> Fallible<Vec<(u64, Change)>> {
    let mut changes = Vec::new();
    collect_stars_and_ratings(sql, q, &mut changes)?;
    collect_plays_bookmarks_and_tombstones(sql, q, include_tombstones, &mut changes)?;
    changes.sort_by_key(|(seq, _)| *seq);
    Ok(changes)
}

fn assemble_page(
    sql: &Connection,
    user: &UserName,
    latest_seq: u64,
    next_cursor: SyncCursor,
    has_more: bool,
    changes: Vec<(u64, Change)>,
) -> Fallible<ActivitySyncPage> {
    let mut stars = Vec::new();
    let mut ratings = Vec::new();
    let mut track_plays = Vec::new();
    let mut bookmarks = Vec::new();
    let mut play_queue = None;
    let mut tombstones = Vec::new();
    for (_, change) in changes {
        match change {
            Change::Star(item) => stars.push(item),
            Change::Rating(item) => ratings.push(item),
            Change::TrackPlay(item) => track_plays.push(item),
            Change::Bookmark(item) => bookmarks.push(item),
            Change::PlayQueue => {
                if let Some(raw) = playback_db::read_queue(sql, user)? {
                    play_queue = Some(PlayQueue {
                        tracks: raw.tracks,
                        current_index: raw.current_index,
                        position_ms: raw.position_ms,
                        changed_by: raw.changed_by,
                        changed_at: from_unix_millis(raw.changed_at),
                    });
                }
            }
            Change::Tombstone(item) => tombstones.push(item),
        }
    }
    Ok(ActivitySyncPage {
        latest_seq,
        next_cursor,
        has_more,
        reset_required: false,
        stars,
        ratings,
        track_plays,
        bookmarks,
        play_queue,
        tombstones,
    })
}

/// Read one keyset-paginated bootstrap or delta page of per-user activity
/// changes inside a single read transaction snapshot.
pub(crate) fn sync_since(
    sql: &Connection,
    user: &UserName,
    cursor: SyncCursor,
    limit: usize,
    include_remote: bool,
) -> Fallible<ActivitySyncPage> {
    check_sync_args(cursor, limit)?;
    let (latest_seq, pruned_through_seq) = optional(
        sql,
        "SELECT seq, pruned_through_seq FROM activity_sync WHERE user = ?1",
        params![user.as_str()],
        |row| Ok((u64_col(row, 0)?, u64_col(row, 1)?)),
    )?
    .unwrap_or((0, 0));

    let normalized = match cursor {
        SyncCursor::Delta(0) => SyncCursor::START,
        other => other,
    };
    let fetch = as_i64(limit.saturating_add(1));

    let (changes, has_more, next_cursor) = match normalized {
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
            let q = SyncQuery {
                user: user.as_str(),
                after: i64::try_from(after_seq).unwrap_or(i64::MAX),
                ceiling: i64::try_from(anchor).unwrap_or(i64::MAX),
                fetch,
                include_remote: i64::from(include_remote),
            };
            let mut changes = collect_all(sql, &q, false)?;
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
            if since < pruned_through_seq || since > latest_seq {
                return Ok(reset_page(latest_seq));
            }
            let q = SyncQuery {
                user: user.as_str(),
                after: i64::try_from(since).unwrap_or(i64::MAX),
                ceiling: i64::MAX,
                fetch,
                include_remote: i64::from(include_remote),
            };
            let mut changes = collect_all(sql, &q, true)?;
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

    assemble_page(sql, user, latest_seq, next_cursor, has_more, changes)
}
