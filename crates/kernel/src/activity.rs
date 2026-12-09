//! Per-user listening activity: stars, ratings, plays, now playing, play
//! queues and bookmarks.
//!
//! Rows reference catalog entities by opaque id without foreign keys so the
//! module works even when `library` is absent and tolerates removed tracks,
//! albums or artists by skipping stale ids on read when a
//! [`Catalog`](crate::catalog::Catalog) port is registered.

mod model;
mod sync;

pub use model::*;
pub use sync::*;

use crate::identity::UserName;
use crate::page::{Page, PageRequest};
use crate::{Ctx, Fallible, Port, SyncCursor};

/// Read and update per-user listening activity.
///
/// Calls may block on storage; asynchronous callers should use
/// [`Ctx::blocking`](crate::Ctx::blocking). Every paged method and every batch
/// id slice enforces [`MAX_PAGE_LIMIT`](crate::MAX_PAGE_LIMIT), refusing larger
/// requests with `kernel.page_too_large`. When [`Ctx::principal`](crate::Ctx::principal)
/// is present, per-user operations refuse calls targeting a different user.
pub trait Activity: Port {
    /// Star one or more catalog items for `user`. Idempotent: already-starred
    /// items keep their original timestamp.
    ///
    /// # Errors
    /// Returns a failure if `ids` exceeds `MAX_PAGE_LIMIT`, contains an invalid
    /// id, an item is absent from a registered catalog, the per-user cap is
    /// exceeded, the principal does not match `user`, or storage fails.
    fn star(&self, ctx: &Ctx, user: &UserName, kind: ItemKind, ids: &[&str]) -> Fallible;

    /// Remove stars on one or more catalog items for `user`. Idempotent.
    ///
    /// # Errors
    /// Returns a failure if `ids` exceeds `MAX_PAGE_LIMIT`, contains an invalid
    /// id, the principal does not match `user`, or storage fails.
    fn unstar(&self, ctx: &Ctx, user: &UserName, kind: ItemKind, ids: &[&str]) -> Fallible;

    /// Items of `kind` starred by `user`, most recently starred first, then id.
    ///
    /// # Errors
    /// Returns a failure if the page cannot be read, `limit` exceeds the cap,
    /// or the principal does not match `user`.
    fn starred(
        &self,
        ctx: &Ctx,
        user: &UserName,
        kind: ItemKind,
        page: PageRequest<'_>,
    ) -> Fallible<Page<StarredItem>>;

    /// Batch lookup of stars held by `user` among `ids`, in ascending id order,
    /// omitting unstarred or vanished catalog ids.
    ///
    /// # Errors
    /// Returns a failure if `ids` exceeds `MAX_PAGE_LIMIT`, contains an invalid
    /// id, the principal does not match `user`, or storage fails.
    fn starred_by_ids(
        &self,
        ctx: &Ctx,
        user: &UserName,
        kind: ItemKind,
        ids: &[&str],
    ) -> Fallible<Vec<StarredItem>>;

    /// Set `user`'s rating for one item (`1..=5`) or clear it (`0`).
    ///
    /// # Errors
    /// Returns a failure if `rating > 5`, `id` is invalid, the item is absent
    /// from a registered catalog (when `rating > 0`), the per-user cap is
    /// exceeded, the principal does not match `user`, or storage fails.
    fn set_rating(
        &self,
        ctx: &Ctx,
        user: &UserName,
        kind: ItemKind,
        id: &str,
        rating: u8,
    ) -> Fallible;

    /// Batch lookup of user and average ratings for `ids`, in ascending id
    /// order, omitting unrated or vanished catalog items.
    ///
    /// # Errors
    /// Returns a failure if `ids` exceeds `MAX_PAGE_LIMIT`, contains an invalid
    /// id, the principal does not match `user`, or storage fails.
    fn ratings(
        &self,
        ctx: &Ctx,
        user: &UserName,
        kind: ItemKind,
        ids: &[&str],
    ) -> Fallible<Vec<RatedItem>>;

    /// Record either a completed play submission or a now-playing update.
    ///
    /// Accepted submissions publish [`Played`](crate::signals::Played) after
    /// the write commits and clear any matching now-playing entry for the same
    /// user, client and track.
    ///
    /// # Errors
    /// Returns a failure if the input or timestamp is invalid, the track is
    /// absent from a registered catalog, the principal does not match `user`,
    /// or storage fails.
    fn scrobble(&self, ctx: &Ctx, user: &UserName, entry: &Scrobble<'_>) -> Fallible;

    /// Active now-playing entries, optionally filtered to one `user`, newest
    /// first, then user and client.
    ///
    /// # Errors
    /// Returns a failure if the page cannot be read, `limit` exceeds the cap,
    /// or a present principal asks for a different specific `user`.
    fn now_playing(
        &self,
        ctx: &Ctx,
        user: Option<&UserName>,
        page: PageRequest<'_>,
    ) -> Fallible<Page<NowPlayingEntry>>;

    /// Batch lookup of `user`'s play counts and recency for `ids`, in
    /// ascending track id order, omitting unplayed or vanished catalog tracks.
    ///
    /// # Errors
    /// Returns a failure if `ids` exceeds `MAX_PAGE_LIMIT`, contains an invalid
    /// id, the principal does not match `user`, or storage fails.
    fn track_stats(&self, ctx: &Ctx, user: &UserName, ids: &[&str]) -> Fallible<Vec<TrackStats>>;

    /// Batch lookup of `user`'s album play counts and recency for `ids`, in
    /// ascending album id order, omitting unplayed or vanished catalog albums.
    ///
    /// # Errors
    /// Returns a failure if `ids` exceeds `MAX_PAGE_LIMIT`, contains an invalid
    /// id, the principal does not match `user`, or storage fails.
    fn album_stats(&self, ctx: &Ctx, user: &UserName, ids: &[&str]) -> Fallible<Vec<AlbumStats>>;

    /// Most played tracks for one user (`Some(user)`) or across all users
    /// (`None`), ordered by play count descending, then track id (per-user
    /// breaks ties by `last_played` descending; global aggregates omit
    /// `last_played`).
    ///
    /// # Errors
    /// Returns a failure if the page cannot be read, `limit` exceeds the cap,
    /// or a present principal asks for a different specific `user`.
    fn top_tracks(
        &self,
        ctx: &Ctx,
        user: Option<&UserName>,
        page: PageRequest<'_>,
    ) -> Fallible<Page<TrackStats>>;

    /// Activity-ordered album ids for `list`.
    ///
    /// # Errors
    /// Returns a failure if the page cannot be read, `limit` exceeds the cap,
    /// or the principal does not match `user`.
    fn albums(
        &self,
        ctx: &Ctx,
        user: &UserName,
        list: AlbumActivityList,
        page: PageRequest<'_>,
    ) -> Fallible<Page<String>>;

    /// The user's saved play queue, or `None` when none is saved.
    ///
    /// # Errors
    /// Returns a failure if the principal does not match `user` or storage
    /// cannot be read.
    fn play_queue(&self, ctx: &Ctx, user: &UserName) -> Fallible<Option<PlayQueue>>;

    /// Save a play queue for `user`, or clear it when `tracks` is empty.
    ///
    /// # Errors
    /// Returns a failure if the input is invalid, exceeds configured bounds,
    /// the principal does not match `user`, or storage fails.
    fn save_play_queue(&self, ctx: &Ctx, user: &UserName, queue: &SavePlayQueue<'_>) -> Fallible;

    /// Bookmarks belonging to `user`, most recently updated first, then track.
    ///
    /// # Errors
    /// Returns a failure if the page cannot be read, `limit` exceeds the cap,
    /// or the principal does not match `user`.
    fn bookmarks(
        &self,
        ctx: &Ctx,
        user: &UserName,
        page: PageRequest<'_>,
    ) -> Fallible<Page<Bookmark>>;

    /// Create or update `user`'s bookmark on a track.
    ///
    /// # Errors
    /// Returns a failure if the input is invalid, exceeds configured bounds,
    /// the principal does not match `user`, or storage fails.
    fn save_bookmark(&self, ctx: &Ctx, user: &UserName, bookmark: &SaveBookmark<'_>) -> Fallible;

    /// Delete `user`'s bookmark on `track`.
    ///
    /// # Errors
    /// Returns a failure if `track` is invalid, the bookmark does not exist,
    /// the principal does not match `user`, or storage fails.
    fn delete_bookmark(&self, ctx: &Ctx, user: &UserName, track: &str) -> Fallible;

    /// Keyset-paginated per-user activity bootstrap or delta sync starting at
    /// `cursor`, capped at `limit` (`1..=MAX_PAGE_LIMIT`) total items across
    /// stars, ratings, track plays, bookmarks, play queue, and tombstones.
    ///
    /// Stars, ratings, track plays, and bookmarks return raw stored per-user
    /// records so syncing clients reconcile removals via catalog tombstones;
    /// when a [`Catalog`](crate::catalog::Catalog) port is registered,
    /// `play_queue` is filtered against live tracks identically to
    /// [`Activity::play_queue`].
    ///
    /// # Errors
    /// Returns a failure if `limit` is `0` or `cursor` is malformed (`400`),
    /// `limit` exceeds [`MAX_PAGE_LIMIT`](crate::MAX_PAGE_LIMIT)
    /// (`kernel.page_too_large`), a present principal does not match `user`,
    /// or storage fails.
    fn sync_since(
        &self,
        ctx: &Ctx,
        user: &UserName,
        cursor: SyncCursor,
        limit: usize,
    ) -> Fallible<ActivitySyncPage>;

    /// Return the subset of `candidates` currently referenced by `user`'s
    /// durable activity (stars or ratings) or active queue/recent plays, used by
    /// the entity membership sweep.
    ///
    /// # Errors
    /// Returns `kernel.page_too_large` when `candidates.len() > MAX_PAGE_LIMIT`,
    /// or a storage failure.
    fn referenced(
        &self,
        _ctx: &Ctx,
        _user: &UserName,
        _kind: ItemKind,
        _candidates: &[&str],
    ) -> Fallible<Vec<String>> {
        Ok(Vec::new())
    }
}
