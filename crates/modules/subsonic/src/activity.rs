//! Activity OpenSubsonic endpoints: star, unstar, setRating, scrobble,
//! play queue (ID and index-based), and bookmarks.

use crate::remote;
use crate::support::{SubsonicError, actor, blocking_payload, hydrate_track_map, hydrate_tracks};
use std::collections::HashSet;
use std::time::SystemTime;
use timbre_edge_subsonic::ids::{self, EntityRef};
use timbre_edge_subsonic::model::{
    BookmarkWire, BookmarksWire, Payload, PlayQueueByIndexWire, PlayQueueWire,
};
use timbre_edge_subsonic::params;
use timbre_edge_subsonic::time::{format_rfc3339, from_unix_millis};
use timbre_kernel::activity::{Activity, ItemKind, SaveBookmark, SavePlayQueue, Scrobble};
use timbre_kernel::catalog::Catalog;
use timbre_kernel::http::{Request, Response};
use timbre_kernel::{BoxFuture, Ctx, Fallible, MAX_PAGE_LIMIT, PageRequest};

/// Maximum distinct scrobble entries accepted in one HTTP call.
const MAX_SCROBBLE_BATCH: usize = 50;

pub(crate) fn star(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    toggle_star(ctx, req, true)
}

pub(crate) fn unstar(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    toggle_star(ctx, req, false)
}

fn toggle_star(ctx: Ctx, req: Request, add: bool) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, move |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let activity = ctx
            .ports()
            .get::<dyn Activity>()
            .ok_or_else(SubsonicError::unavailable)?;
        let mut track_ids: Vec<&str> = Vec::new();
        let mut album_ids: Vec<&str> = Vec::new();
        let mut artist_ids: Vec<&str> = Vec::new();
        for wire in req.query_all("id").filter(|s| !s.is_empty()) {
            match ids::parse_entity(wire) {
                Some(EntityRef::Track(raw)) => track_ids.push(raw),
                Some(EntityRef::Album(raw)) => album_ids.push(raw),
                Some(EntityRef::Artist(raw)) => artist_ids.push(raw),
                None => track_ids
                    .push(remote::track_raw(ctx, wire).ok_or_else(SubsonicError::not_found)?),
            }
        }
        for wire in req.query_all("albumId").filter(|s| !s.is_empty()) {
            let raw = ids::parse_album(wire).ok_or_else(SubsonicError::not_found)?;
            album_ids.push(raw);
        }
        for wire in req.query_all("artistId").filter(|s| !s.is_empty()) {
            let raw = ids::parse_artist(wire).ok_or_else(SubsonicError::not_found)?;
            artist_ids.push(raw);
        }
        if track_ids.is_empty() && album_ids.is_empty() && artist_ids.is_empty() {
            return Err(SubsonicError::missing(
                "At least one of `id`, `albumId` or `artistId` is required.",
            ));
        }
        for (kind, ids) in [
            (ItemKind::Track, track_ids),
            (ItemKind::Album, album_ids),
            (ItemKind::Artist, artist_ids),
        ] {
            if ids.is_empty() {
                continue;
            }
            if add {
                remote::materialize_tracks(ctx, &user, &ids)?;
                activity.star(ctx, &user, kind, &ids)?;
            } else {
                activity.unstar(ctx, &user, kind, &ids)?;
            }
        }
        Ok(Payload::Empty)
    })
}

pub(crate) fn set_rating(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let activity = ctx
            .ports()
            .get::<dyn Activity>()
            .ok_or_else(SubsonicError::unavailable)?;
        let wire_id = params::required_str(req, "id")
            .ok_or_else(|| SubsonicError::missing("Required parameter `id` is missing."))?;
        let rating = params::opt_u32(req, "rating")
            .map_err(|_| SubsonicError::missing("Invalid `rating`."))?
            .ok_or_else(|| SubsonicError::missing("Required parameter `rating` is missing."))?;
        let rating = u8::try_from(rating)
            .ok()
            .filter(|&r| r <= 5)
            .ok_or_else(|| SubsonicError::missing("Rating must be between 0 and 5."))?;
        let (kind, raw_id) = match ids::parse_entity(wire_id) {
            Some(EntityRef::Track(raw)) => (ItemKind::Track, raw),
            Some(EntityRef::Album(raw)) => (ItemKind::Album, raw),
            Some(EntityRef::Artist(raw)) => (ItemKind::Artist, raw),
            None => return Err(SubsonicError::not_found()),
        };
        activity.set_rating(ctx, &user, kind, raw_id, rating)?;
        Ok(Payload::Empty)
    })
}

pub(crate) fn scrobble(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let activity = ctx
            .ports()
            .get::<dyn Activity>()
            .ok_or_else(SubsonicError::unavailable)?;
        let raw_ids: Vec<&str> = req.query_all("id").filter(|s| !s.is_empty()).collect();
        if raw_ids.is_empty() {
            return Err(SubsonicError::missing(
                "Required parameter `id` is missing.",
            ));
        }
        let mut times: Vec<Option<SystemTime>> = Vec::new();
        for raw in req.query_all("time") {
            if raw.is_empty() {
                times.push(None);
                continue;
            }
            let ms = raw
                .parse::<u64>()
                .map_err(|_| SubsonicError::missing("Invalid `time` parameter."))?;
            let instant = from_unix_millis(ms)
                .ok_or_else(|| SubsonicError::missing("Invalid `time` parameter."))?;
            times.push(Some(instant));
        }
        let submission = params::opt_bool(req, "submission")
            .map_err(|_| SubsonicError::missing("Invalid `submission` boolean."))?
            .unwrap_or(true);
        let client = params::opt_str(req, "c").unwrap_or("unknown");

        // Deduplicate `(track, timestamp)` within a single request and cap the
        // batch so one HTTP call cannot trigger a 500-write `Played` storm.
        let mut seen: HashSet<(&str, Option<SystemTime>)> = HashSet::new();
        let mut entries: Vec<(&str, Option<SystemTime>)> = Vec::new();
        for (idx, &wire) in raw_ids.iter().enumerate() {
            let track = remote::track_raw(ctx, wire).ok_or_else(SubsonicError::not_found)?;
            let at = times.get(idx).copied().flatten();
            if seen.insert((track, at)) {
                if entries.len() >= MAX_SCROBBLE_BATCH {
                    return Err(SubsonicError::missing("Too many `id` parameters."));
                }
                entries.push((track, at));
            }
        }
        for (track, at) in entries {
            activity.scrobble(
                ctx,
                &user,
                &Scrobble {
                    track,
                    client,
                    at,
                    submission,
                    op_id: None,
                },
            )?;
        }
        Ok(Payload::Empty)
    })
}

pub(crate) fn get_play_queue(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, _req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let Some(activity) = ctx.ports().get::<dyn Activity>() else {
            return Ok(Payload::Empty);
        };
        let Some(catalog) = ctx.ports().get::<dyn Catalog>() else {
            return Ok(Payload::Empty);
        };
        let Some(queue) = activity.play_queue(ctx, &user)? else {
            return Ok(Payload::Empty);
        };
        let entry = hydrate_tracks(ctx, catalog.as_ref(), &user, &queue.tracks)?;
        if entry.is_empty() {
            return Ok(Payload::Empty);
        }
        let current = queue
            .current_index
            .and_then(|idx| entry.get(idx).map(|c| c.id.clone()));
        Ok(Payload::PlayQueue(PlayQueueWire {
            current,
            position: queue.position_ms,
            username: user.to_string(),
            changed: format_rfc3339(queue.changed_at),
            changed_by: queue.changed_by,
            entry,
        }))
    })
}

pub(crate) fn save_play_queue(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let activity = ctx
            .ports()
            .get::<dyn Activity>()
            .ok_or_else(SubsonicError::unavailable)?;
        let mut tracks = Vec::new();
        for wire in req.query_all("id").filter(|s| !s.is_empty()) {
            tracks.push(remote::track_raw(ctx, wire).ok_or_else(SubsonicError::not_found)?);
        }
        let current_index = match params::opt_str(req, "current") {
            Some(cur_wire) => remote::track_raw(ctx, cur_wire)
                .and_then(|raw| tracks.iter().position(|&id| id == raw)),
            None => None,
        };
        let position_ms = params::opt_u64(req, "position")
            .map_err(|_| SubsonicError::missing("Invalid `position`."))?
            .unwrap_or(0);
        let changed_by = params::opt_str(req, "c").unwrap_or("unknown");
        remote::materialize_tracks(ctx, &user, &tracks)?;
        activity.save_play_queue(
            ctx,
            &user,
            &SavePlayQueue {
                tracks: &tracks,
                current_index,
                position_ms,
                changed_by,
            },
        )?;
        Ok(Payload::Empty)
    })
}

pub(crate) fn get_play_queue_by_index(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, _req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let Some(activity) = ctx.ports().get::<dyn Activity>() else {
            return Ok(Payload::Empty);
        };
        let Some(catalog) = ctx.ports().get::<dyn Catalog>() else {
            return Ok(Payload::Empty);
        };
        let Some(queue) = activity.play_queue(ctx, &user)? else {
            return Ok(Payload::Empty);
        };
        let entry = hydrate_tracks(ctx, catalog.as_ref(), &user, &queue.tracks)?;
        if entry.is_empty() {
            return Ok(Payload::Empty);
        }
        let current_index = queue.current_index.filter(|&idx| idx < entry.len());
        Ok(Payload::PlayQueueByIndex(PlayQueueByIndexWire {
            current_index,
            position: queue.position_ms,
            username: user.to_string(),
            changed: format_rfc3339(queue.changed_at),
            changed_by: queue.changed_by,
            entry,
        }))
    })
}

pub(crate) fn save_play_queue_by_index(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let activity = ctx
            .ports()
            .get::<dyn Activity>()
            .ok_or_else(SubsonicError::unavailable)?;
        let mut tracks = Vec::new();
        for wire in req.query_all("id").filter(|s| !s.is_empty()) {
            tracks.push(remote::track_raw(ctx, wire).ok_or_else(SubsonicError::not_found)?);
        }
        let current_index = params::opt_usize(req, "currentIndex")
            .map_err(|_| SubsonicError::missing("Invalid `currentIndex`."))?;
        let position_ms = params::opt_u64(req, "position")
            .map_err(|_| SubsonicError::missing("Invalid `position`."))?
            .unwrap_or(0);
        let changed_by = params::opt_str(req, "c").unwrap_or("unknown");
        remote::materialize_tracks(ctx, &user, &tracks)?;
        activity.save_play_queue(
            ctx,
            &user,
            &SavePlayQueue {
                tracks: &tracks,
                current_index,
                position_ms,
                changed_by,
            },
        )?;
        Ok(Payload::Empty)
    })
}

pub(crate) fn get_bookmarks(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, _req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let Some(activity) = ctx.ports().get::<dyn Activity>() else {
            return Ok(Payload::Bookmarks(BookmarksWire {
                bookmark: Vec::new(),
            }));
        };
        let Some(catalog) = ctx.ports().get::<dyn Catalog>() else {
            return Ok(Payload::Bookmarks(BookmarksWire {
                bookmark: Vec::new(),
            }));
        };
        let mut raw = Vec::new();
        let mut cursor = None;
        for _ in 0..100 {
            let page = activity.bookmarks(
                ctx,
                &user,
                PageRequest {
                    limit: MAX_PAGE_LIMIT,
                    cursor: cursor.as_ref(),
                },
            )?;
            raw.extend(page.items);
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        let ids: Vec<String> = raw.iter().map(|b| b.track.clone()).collect();
        let track_map = hydrate_track_map(ctx, catalog.as_ref(), &user, &ids)?;
        let mut bookmark = Vec::with_capacity(raw.len());
        for item in raw {
            let Some(entry) = track_map.get(&item.track).cloned() else {
                continue;
            };
            bookmark.push(BookmarkWire {
                position: item.position_ms,
                username: user.to_string(),
                comment: item.comment,
                created: format_rfc3339(item.created_at),
                changed: format_rfc3339(item.updated_at),
                entry,
            });
        }
        Ok(Payload::Bookmarks(BookmarksWire { bookmark }))
    })
}

pub(crate) fn create_bookmark(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let activity = ctx
            .ports()
            .get::<dyn Activity>()
            .ok_or_else(SubsonicError::unavailable)?;
        let wire_id = params::required_str(req, "id")
            .ok_or_else(|| SubsonicError::missing("Required parameter `id` is missing."))?;
        let track = remote::track_raw(ctx, wire_id).ok_or_else(SubsonicError::not_found)?;
        let position_ms = params::opt_u64(req, "position")
            .map_err(|_| SubsonicError::missing("Invalid `position`."))?
            .ok_or_else(|| SubsonicError::missing("Required parameter `position` is missing."))?;
        let comment = params::opt_str(req, "comment");
        remote::materialize_tracks(ctx, &user, &[track])?;
        activity.save_bookmark(
            ctx,
            &user,
            &SaveBookmark {
                track,
                position_ms,
                comment,
            },
        )?;
        Ok(Payload::Empty)
    })
}

pub(crate) fn delete_bookmark(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let activity = ctx
            .ports()
            .get::<dyn Activity>()
            .ok_or_else(SubsonicError::unavailable)?;
        let wire_id = params::required_str(req, "id")
            .ok_or_else(|| SubsonicError::missing("Required parameter `id` is missing."))?;
        let track = remote::track_raw(ctx, wire_id).ok_or_else(SubsonicError::not_found)?;
        activity.delete_bookmark(ctx, &user, track)?;
        Ok(Payload::Empty)
    })
}
