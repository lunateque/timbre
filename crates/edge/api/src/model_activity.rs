//! Activity, play queue, bookmark, and playlist wire DTOs for `/api/v1`.

use crate::envelope::{
    PatchField, deserialize_opt_index_list, deserialize_opt_track_list, deserialize_track_list,
};
use crate::model::PageWire;
use serde::{Deserialize, Serialize};

/// Request body for `POST /api/v1/activity/now-playing`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NowPlayingRequest {
    /// Opaque catalog track id.
    pub track_id: String,
    /// Optional current playback offset in milliseconds.
    #[serde(default)]
    pub position_ms: Option<u64>,
    /// Optional client label overriding `X-Timbre-Client`.
    #[serde(default)]
    pub client: Option<String>,
}

/// Request body for `POST /api/v1/activity/scrobble`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ScrobbleRequest {
    /// Opaque catalog track id.
    pub track_id: String,
    /// Optional playback completion timestamp in Unix milliseconds.
    #[serde(default)]
    pub played_at_ms: Option<u64>,
    /// Optional client-generated idempotency key (1..=64 printable ASCII bytes).
    #[serde(default)]
    pub op_id: Option<String>,
    /// Optional client label overriding `X-Timbre-Client`.
    #[serde(default)]
    pub client: Option<String>,
}

/// Request body for `PUT /api/v1/ratings/{kind}/{id}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetRatingRequest {
    /// Rating value in `1..=5`.
    pub rating: u8,
}

/// Saved per-user play queue.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PlayQueueWire {
    /// Ordered opaque track ids.
    pub track_ids: Vec<String>,
    /// Zero-based index of the current track inside `track_ids`, when set.
    pub current_index: Option<usize>,
    /// Playback position inside the current track, in milliseconds.
    pub position_ms: u64,
    /// Client label that last saved the queue.
    pub changed_by: String,
    /// Last-updated timestamp in Unix milliseconds.
    pub changed_at_ms: u64,
}

/// Response payload for `GET /api/v1/play-queue`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PlayQueueResponseWire {
    /// Current saved queue, or `null` when none is saved.
    pub queue: Option<PlayQueueWire>,
}

/// Request body for `PUT /api/v1/play-queue`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SavePlayQueueRequest {
    /// Ordered opaque track ids; an empty list clears the saved queue.
    #[serde(deserialize_with = "deserialize_track_list")]
    pub track_ids: Vec<String>,
    /// Zero-based index into `track_ids` for the current track, when set.
    #[serde(default)]
    pub current_index: Option<usize>,
    /// Playback position in milliseconds.
    #[serde(default)]
    pub position_ms: u64,
    /// Optional client label overriding `X-Timbre-Client`.
    #[serde(default)]
    pub client: Option<String>,
}

/// Saved track playback bookmark.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct BookmarkWire {
    /// Opaque catalog track id.
    pub track_id: String,
    /// Saved playback offset in milliseconds.
    pub position_ms: u64,
    /// Optional user note attached to the bookmark.
    pub comment: Option<String>,
    /// Creation timestamp in Unix milliseconds.
    pub created_at_ms: u64,
    /// Last-updated timestamp in Unix milliseconds.
    pub updated_at_ms: u64,
}

/// Request body for `PUT /api/v1/bookmarks/{track_id}`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SaveBookmarkRequest {
    /// Playback offset in milliseconds.
    pub position_ms: u64,
    /// Optional user note.
    #[serde(default)]
    pub comment: Option<String>,
}

/// Playlist metadata summary without track entries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PlaylistSummaryWire {
    /// Opaque playlist id.
    pub id: String,
    /// Display title.
    pub name: String,
    /// Optional description.
    pub comment: Option<String>,
    /// Canonical owning user name.
    pub owner: String,
    /// Whether other users may view this playlist.
    pub public: bool,
    /// Number of visible entries.
    pub song_count: u64,
    /// Combined duration of visible tracks in milliseconds.
    pub duration_ms: u64,
    /// Creation timestamp in Unix milliseconds.
    pub created_at_ms: u64,
    /// Last-updated timestamp in Unix milliseconds (optimistic concurrency token).
    pub updated_at_ms: u64,
}

/// Playlist summary paired with a page of its ordered track ids.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PlaylistDetailWire {
    /// Playlist metadata.
    pub playlist: PlaylistSummaryWire,
    /// Ordered opaque track ids (duplicates preserved).
    pub track_ids: PageWire<String>,
}

/// Request body for `POST /api/v1/playlists`.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreatePlaylistRequest {
    /// Playlist title.
    pub name: String,
    /// Optional description.
    #[serde(default)]
    pub comment: Option<String>,
    /// Visibility to other users (default `false`).
    #[serde(default)]
    pub public: bool,
    /// Initial ordered track ids.
    #[serde(default, deserialize_with = "deserialize_track_list")]
    pub track_ids: Vec<String>,
}

/// Request body for `PATCH /api/v1/playlists/{id}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UpdatePlaylistRequest {
    /// New title, when changing it.
    #[serde(default)]
    pub name: Option<String>,
    /// Omitted leaves the comment unchanged; `null` clears it; a string replaces it.
    #[serde(default)]
    pub comment: PatchField<String>,
    /// New visibility, when changing it.
    #[serde(default)]
    pub public: Option<bool>,
    /// Replace every entry with this ordered list; mutually exclusive with `add_track_ids` and `remove_indices`.
    #[serde(default, deserialize_with = "deserialize_opt_track_list")]
    pub replace_track_ids: Option<Vec<String>>,
    /// Track ids appended to the end of the playlist.
    #[serde(default, deserialize_with = "deserialize_opt_track_list")]
    pub add_track_ids: Option<Vec<String>>,
    /// Zero-based visible entry indices to remove before appending `add_track_ids`.
    #[serde(default, deserialize_with = "deserialize_opt_index_list")]
    pub remove_indices: Option<Vec<usize>>,
    /// Optimistic concurrency check against `updated_at_ms` (returns `409 playlists.conflict` on mismatch).
    #[serde(default)]
    pub expected_updated_at_ms: Option<u64>,
}
