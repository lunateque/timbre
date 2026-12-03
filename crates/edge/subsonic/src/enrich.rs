//! Optional `Activity` enrichment batches for tracks, albums and artists.
//!
//! When the `activity` module is absent, every lookup yields empty maps so
//! catalog endpoints remain fully functional without stars, ratings or counts.

use std::collections::HashMap;
use std::time::SystemTime;
use timbre_kernel::activity::{Activity, AlbumStats, ItemKind, RatedItem, TrackStats};
use timbre_kernel::identity::UserName;
use timbre_kernel::{Ctx, Fallible, MAX_PAGE_LIMIT};

/// Batched user activity data attached to wire items of one entity kind.
#[derive(Default)]
pub struct Enrichment {
    /// `id -> starred_at`.
    pub starred: HashMap<String, SystemTime>,
    /// `id -> rating info`.
    pub ratings: HashMap<String, RatedItem>,
    /// `track_id -> play count & recency`.
    pub track_stats: HashMap<String, TrackStats>,
    /// `album_id -> play count & recency`.
    pub album_stats: HashMap<String, AlbumStats>,
}

impl Enrichment {
    /// Load stars, ratings and play stats for `track_ids` if `Activity` is registered.
    ///
    /// # Errors
    /// Propagates storage failures from the `Activity` port.
    pub fn for_tracks(ctx: &Ctx, user: &UserName, track_ids: &[&str]) -> Fallible<Self> {
        let mut out = Self::default();
        let Some(activity) = ctx.ports().get::<dyn Activity>() else {
            return Ok(out);
        };
        for chunk in track_ids.chunks(MAX_PAGE_LIMIT) {
            if chunk.is_empty() {
                continue;
            }
            for item in activity.starred_by_ids(ctx, user, ItemKind::Track, chunk)? {
                out.starred.insert(item.id, item.starred_at);
            }
            for item in activity.ratings(ctx, user, ItemKind::Track, chunk)? {
                out.ratings.insert(item.id.clone(), item);
            }
            for item in activity.track_stats(ctx, user, chunk)? {
                out.track_stats.insert(item.track.clone(), item);
            }
        }
        Ok(out)
    }

    /// Load stars, ratings and play stats for `album_ids` if `Activity` is registered.
    ///
    /// # Errors
    /// Propagates storage failures from the `Activity` port.
    pub fn for_albums(ctx: &Ctx, user: &UserName, album_ids: &[&str]) -> Fallible<Self> {
        let mut out = Self::default();
        let Some(activity) = ctx.ports().get::<dyn Activity>() else {
            return Ok(out);
        };
        for chunk in album_ids.chunks(MAX_PAGE_LIMIT) {
            if chunk.is_empty() {
                continue;
            }
            for item in activity.starred_by_ids(ctx, user, ItemKind::Album, chunk)? {
                out.starred.insert(item.id, item.starred_at);
            }
            for item in activity.ratings(ctx, user, ItemKind::Album, chunk)? {
                out.ratings.insert(item.id.clone(), item);
            }
            for item in activity.album_stats(ctx, user, chunk)? {
                out.album_stats.insert(item.album.clone(), item);
            }
        }
        Ok(out)
    }

    /// Load stars and ratings for `artist_ids` if `Activity` is registered.
    ///
    /// # Errors
    /// Propagates storage failures from the `Activity` port.
    pub fn for_artists(ctx: &Ctx, user: &UserName, artist_ids: &[&str]) -> Fallible<Self> {
        let mut out = Self::default();
        let Some(activity) = ctx.ports().get::<dyn Activity>() else {
            return Ok(out);
        };
        for chunk in artist_ids.chunks(MAX_PAGE_LIMIT) {
            if chunk.is_empty() {
                continue;
            }
            for item in activity.starred_by_ids(ctx, user, ItemKind::Artist, chunk)? {
                out.starred.insert(item.id, item.starred_at);
            }
            for item in activity.ratings(ctx, user, ItemKind::Artist, chunk)? {
                out.ratings.insert(item.id.clone(), item);
            }
        }
        Ok(out)
    }
}
