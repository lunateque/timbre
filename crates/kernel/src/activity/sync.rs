use super::{Bookmark, ItemKind, PlayQueue, TrackStats};
use crate::SyncCursor;
use std::time::SystemTime;

/// One starred catalog item returned by [`Activity::sync_since`](super::Activity::sync_since).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncedStar {
    /// Which catalog entity kind was starred.
    pub kind: ItemKind,
    /// Opaque catalog id.
    pub id: String,
    /// When the user starred this item.
    pub starred_at: SystemTime,
}

/// One per-user rating (`1..=5`) returned by [`Activity::sync_since`](super::Activity::sync_since).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncedRating {
    /// Which catalog entity kind was rated.
    pub kind: ItemKind,
    /// Opaque catalog id.
    pub id: String,
    /// User rating (`1..=5`).
    pub rating: u8,
    /// When the user last updated this rating.
    pub updated_at: SystemTime,
}

/// Which kind of per-user activity record a sync tombstone removes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ActivityTombstoneKind {
    /// A removed star on an entity of [`ItemKind`].
    Star(ItemKind),
    /// A cleared rating on an entity of [`ItemKind`].
    Rating(ItemKind),
    /// A deleted track bookmark.
    Bookmark,
    /// A cleared play queue.
    PlayQueue,
}

/// A removed per-user activity record reported by
/// [`Activity::sync_since`](super::Activity::sync_since).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityTombstone {
    /// Per-user sequence number at which the removal was recorded.
    pub seq: u64,
    /// Which kind of activity record was removed.
    pub kind: ActivityTombstoneKind,
    /// Opaque entity id (empty for [`ActivityTombstoneKind::PlayQueue`]).
    pub id: String,
}

/// One keyset-paginated page of per-user activity changes strictly after `since`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivitySyncPage {
    /// Highest committed per-user sequence number in the snapshot.
    pub latest_seq: u64,
    /// Cursor to pass on the next call.
    ///
    /// When `reset_required` is `true`, this is [`SyncCursor::START`]; during
    /// multi-page bootstrap it advances through `Bootstrap { after_seq, snapshot_seq }`
    /// and transitions to `Delta(snapshot_seq)` once the live baseline completes.
    pub next_cursor: SyncCursor,
    /// Whether more per-user changes remain after `next_cursor` in this snapshot.
    pub has_more: bool,
    /// `true` when the cursor falls behind pruned tombstones or exceeds
    /// `latest_seq`; callers must clear local activity state and re-sync from
    /// [`SyncCursor::START`].
    pub reset_required: bool,
    /// Stars added after `since`.
    pub stars: Vec<SyncedStar>,
    /// Ratings set or updated after `since`.
    pub ratings: Vec<SyncedRating>,
    /// Track play counts updated after `since`.
    pub track_plays: Vec<TrackStats>,
    /// Bookmarks created or updated after `since`.
    pub bookmarks: Vec<Bookmark>,
    /// Saved play queue if updated after `since`.
    pub play_queue: Option<PlayQueue>,
    /// Activity records removed after `since`.
    pub tombstones: Vec<ActivityTombstone>,
}
