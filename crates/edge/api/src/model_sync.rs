//! Delta sync wire DTOs for `GET /api/v1/sync`.

use crate::model_activity::{BookmarkWire, PlayQueueWire, PlaylistSummaryWire};
use crate::model_catalog::{AlbumWire, ArtistWire, TrackWire};
use crate::model_entities::EntitySyncWire;
use serde::Serialize;

/// Deleted catalog entity reported in a delta sync page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CatalogTombstoneWire {
    /// Monotonic catalog sequence number at which deletion was recorded.
    pub seq: u64,
    /// Removed entity kind (`"artist"`, `"album"`, `"track"`).
    pub kind: &'static str,
    /// Opaque id of the removed entity.
    pub id: String,
}

/// One keyset-paginated catalog delta page.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct CatalogSyncWire {
    /// Highest committed catalog sequence number in this snapshot.
    pub latest_seq: u64,
    /// Cursor to pass as `catalog_since` on the next call.
    pub next_cursor: String,
    /// Whether additional changes remain after `next_cursor`.
    pub has_more: bool,
    /// `true` when the client must clear local catalog state and re-sync from `0`.
    pub reset_required: bool,
    /// Created or updated artists.
    pub artists: Vec<ArtistWire>,
    /// Created or updated albums.
    pub albums: Vec<AlbumWire>,
    /// Created or updated tracks.
    pub tracks: Vec<TrackWire>,
    /// Removed catalog entities.
    pub tombstones: Vec<CatalogTombstoneWire>,
}

/// Deleted or hidden playlist reported in a delta sync page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PlaylistTombstoneWire {
    /// Monotonic playlist sequence number at which removal became visible.
    pub seq: u64,
    /// Opaque playlist id removed from the user's view.
    pub id: String,
}

/// One keyset-paginated playlist delta page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PlaylistSyncWire {
    /// Highest committed playlist sequence number in this snapshot.
    pub latest_seq: u64,
    /// Cursor to pass as `playlists_since` on the next call.
    pub next_cursor: String,
    /// Whether additional visible changes remain after `next_cursor`.
    pub has_more: bool,
    /// `true` when the client must clear local playlist state and re-sync from `0`.
    pub reset_required: bool,
    /// Visible created or updated playlists.
    pub playlists: Vec<PlaylistSummaryWire>,
    /// Removed or newly hidden playlists.
    pub tombstones: Vec<PlaylistTombstoneWire>,
}

/// One starred entity returned by activity delta sync.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SyncedStarWire {
    /// Catalog entity kind (`"track"`, `"album"`, `"artist"`).
    pub kind: &'static str,
    /// Opaque catalog entity id.
    pub id: String,
    /// Timestamp when starred in Unix milliseconds.
    pub starred_at_ms: u64,
}

/// One per-user rating returned by activity delta sync.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SyncedRatingWire {
    /// Catalog entity kind (`"track"`, `"album"`, `"artist"`).
    pub kind: &'static str,
    /// Opaque catalog entity id.
    pub id: String,
    /// Rating value (`1..=5`).
    pub rating: u8,
    /// Last-updated timestamp in Unix milliseconds.
    pub updated_at_ms: u64,
}

/// Track play count and recency returned by activity delta sync.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TrackStatsWire {
    /// Opaque catalog track id.
    pub track_id: String,
    /// Total completed play submissions.
    pub play_count: u64,
    /// Most recent play timestamp in Unix milliseconds, when known.
    pub last_played_at_ms: Option<u64>,
}

/// Deleted activity record reported by activity delta sync.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ActivityTombstoneWire {
    /// Per-user activity sequence number at which removal was recorded.
    pub seq: u64,
    /// Activity record kind (`"star"`, `"rating"`, `"bookmark"`, `"play_queue"`).
    pub kind: &'static str,
    /// Target catalog entity kind (`"track"`, `"album"`, `"artist"`) for star/rating tombstones.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entity_kind: Option<&'static str>,
    /// Opaque entity id (empty for `"play_queue"`).
    pub id: String,
}

/// One keyset-paginated per-user activity delta page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ActivitySyncWire {
    /// Highest committed per-user activity sequence number in this snapshot.
    pub latest_seq: u64,
    /// Cursor to pass as `activity_since` on the next call.
    pub next_cursor: String,
    /// Whether additional changes remain after `next_cursor`.
    pub has_more: bool,
    /// `true` when the client must clear local activity state and re-sync from `0`.
    pub reset_required: bool,
    /// Added stars.
    pub stars: Vec<SyncedStarWire>,
    /// Set or updated ratings.
    pub ratings: Vec<SyncedRatingWire>,
    /// Updated track play statistics.
    pub track_plays: Vec<TrackStatsWire>,
    /// Created or updated bookmarks.
    pub bookmarks: Vec<BookmarkWire>,
    /// Saved play queue when updated after `since`.
    pub play_queue: Option<PlayQueueWire>,
    /// Removed activity records.
    pub tombstones: Vec<ActivityTombstoneWire>,
}

/// Combined delta sync response for `GET /api/v1/sync`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SyncResponseWire {
    /// Catalog delta page, when requested or available during full bootstrap.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog: Option<CatalogSyncWire>,
    /// Playlist delta page, when requested or available during full bootstrap.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub playlists: Option<PlaylistSyncWire>,
    /// Activity delta page, when requested or available during full bootstrap.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<ActivitySyncWire>,
    /// Federated remote entities delta page, when explicitly requested via `entities_since`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entities: Option<EntitySyncWire>,
}
