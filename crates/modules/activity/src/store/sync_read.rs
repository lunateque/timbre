//! Keyset-paginated read side of per-user activity delta sync (`Activity::sync_since`).

use super::sync::parse_tombstone_kind;
use super::{all, as_i64, optional, playback as playback_db, u64_col};
use crate::failures::ActivityFailure;
use crate::validate::kind_from_code;
use timbre_edge_sqlite::rusqlite::{Connection, params};
use timbre_kernel::Fallible;
use timbre_kernel::activity::{
    ActivitySyncPage, ActivityTombstone, Bookmark, PlayQueue, SyncedRating, SyncedStar, TrackStats,
};
use timbre_kernel::clock::from_unix_millis;
use timbre_kernel::identity::UserName;
use timbre_kernel::page::Window;

enum Change {
    Star(SyncedStar),
    Rating(SyncedRating),
    TrackPlay(TrackStats),
    Bookmark(Bookmark),
    PlayQueue,
    Tombstone(ActivityTombstone),
}

fn collect_stars_and_ratings(
    sql: &Connection,
    user: &str,
    since: i64,
    fetch: i64,
    out: &mut Vec<(u64, Change)>,
) -> Fallible {
    for (seq, kind_code, id, starred_at) in all(
        sql,
        "SELECT change_seq, kind, item_id, starred_at FROM activity_stars \
         WHERE user = ?1 AND change_seq > ?2 ORDER BY change_seq ASC LIMIT ?3",
        params![user, since, fetch],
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
         WHERE user = ?1 AND change_seq > ?2 ORDER BY change_seq ASC LIMIT ?3",
        params![user, since, fetch],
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
    user: &str,
    since: i64,
    fetch: i64,
    out: &mut Vec<(u64, Change)>,
) -> Fallible {
    for (seq, track, play_count, last_played) in all(
        sql,
        "SELECT change_seq, track_id, play_count, last_played FROM activity_track_plays \
         WHERE user = ?1 AND change_seq > ?2 ORDER BY change_seq ASC LIMIT ?3",
        params![user, since, fetch],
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
         WHERE user = ?1 AND change_seq > ?2 ORDER BY change_seq ASC LIMIT ?3",
        params![user, since, fetch],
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
        "SELECT change_seq FROM activity_play_queues WHERE user = ?1 AND change_seq > ?2",
        params![user, since],
        |row| u64_col(row, 0),
    )? {
        out.push((seq, Change::PlayQueue));
    }
    for (seq, kind_str, entity_id) in all(
        sql,
        "SELECT seq, kind, entity_id FROM activity_tombstones \
         WHERE user = ?1 AND seq > ?2 ORDER BY seq ASC LIMIT ?3",
        params![user, since, fetch],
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
    Ok(())
}

/// Validate that `limit` is within `1..=MAX_PAGE_LIMIT`.
pub(crate) fn check_sync_limit(limit: usize) -> Fallible {
    if limit == 0 {
        return Err(ActivityFailure::InvalidInput("Sync limit must be between 1 and 500.").boxed());
    }
    Window::check_limit(limit)
}

/// Read one keyset-paginated page of per-user activity changes strictly after
/// `since` inside a single read transaction snapshot.
pub(crate) fn sync_since(
    sql: &Connection,
    user: &UserName,
    since: u64,
    limit: usize,
) -> Fallible<ActivitySyncPage> {
    check_sync_limit(limit)?;
    let (latest_seq, pruned_through_seq) = optional(
        sql,
        "SELECT seq, pruned_through_seq FROM activity_sync WHERE user = ?1",
        params![user.as_str()],
        |row| Ok((u64_col(row, 0)?, u64_col(row, 1)?)),
    )?
    .unwrap_or((0, 0));

    if since > 0 && (since < pruned_through_seq || since > latest_seq) {
        return Ok(ActivitySyncPage {
            latest_seq,
            next_since: 0,
            has_more: false,
            reset_required: true,
            stars: Vec::new(),
            ratings: Vec::new(),
            track_plays: Vec::new(),
            bookmarks: Vec::new(),
            play_queue: None,
            tombstones: Vec::new(),
        });
    }

    let since_i64 = i64::try_from(since).unwrap_or(i64::MAX);
    let fetch = as_i64(limit.saturating_add(1));

    let mut changes = Vec::new();
    collect_stars_and_ratings(sql, user.as_str(), since_i64, fetch, &mut changes)?;
    collect_plays_bookmarks_and_tombstones(sql, user.as_str(), since_i64, fetch, &mut changes)?;

    changes.sort_by_key(|(seq, _)| *seq);
    let has_more = changes.len() > limit;
    changes.truncate(limit);

    let next_since = if has_more {
        changes.last().map_or(since, |(seq, _)| *seq)
    } else {
        latest_seq
    };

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
        next_since,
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
