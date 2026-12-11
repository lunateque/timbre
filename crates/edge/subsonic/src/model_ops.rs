//! OpenSubsonic playlists, queues, bookmarks, users, scanning and transcoding
//! wire structures.

use crate::model_media::{ChildWire, StructuredLyricsWire};
use serde::Serialize;

/// `license` payload.
#[derive(Clone, Debug, Serialize)]
pub struct LicenseWire {
    /// Always `true` for self-hosted Timbre.
    pub valid: bool,
}

/// One advertised OpenSubsonic extension.
#[derive(Clone, Debug, Serialize)]
pub struct ExtensionWire {
    /// Spec extension name (for example `"apiKeyAuthentication"`).
    pub name: String,
    /// Supported extension version numbers.
    pub versions: Vec<u32>,
}

/// `tokenInfo` payload.
#[derive(Clone, Debug, Serialize)]
pub struct TokenInfoWire {
    /// Canonical username owning the presented API key.
    pub username: String,
}

/// `playlists` wrapper.
#[derive(Clone, Debug, Serialize)]
pub struct PlaylistsWire {
    /// Visible playlists.
    pub playlist: Vec<PlaylistSummaryWire>,
}

/// Playlist metadata without entries.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaylistSummaryWire {
    /// Opaque playlist id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Optional description.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// Canonical owner username.
    pub owner: String,
    /// Whether visible to other users.
    pub public: bool,
    /// Visible song count.
    pub song_count: u64,
    /// Combined duration in whole seconds.
    pub duration: u64,
    /// Creation timestamp (RFC 3339).
    pub created: String,
    /// Last modification timestamp (RFC 3339).
    pub changed: String,
    /// Cover art id (`pl-<id>`), omitted when the playlist has no entries.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_art: Option<String>,
}

/// Full playlist with ordered entries.
#[derive(Clone, Debug, Serialize)]
pub struct PlaylistWire {
    /// Summary metadata.
    #[serde(flatten)]
    pub summary: PlaylistSummaryWire,
    /// Ordered track entries.
    pub entry: Vec<ChildWire>,
}

/// `lyricsList` wrapper.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LyricsListWire {
    /// Structured lyrics entries.
    pub structured_lyrics: Vec<StructuredLyricsWire>,
}

/// `playQueue` payload.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayQueueWire {
    /// Track id of the current item, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    /// Playback offset in milliseconds.
    pub position: u64,
    /// Owner username.
    pub username: String,
    /// Last modification timestamp (RFC 3339).
    pub changed: String,
    /// Client label that saved the queue.
    pub changed_by: String,
    /// Ordered tracks.
    pub entry: Vec<ChildWire>,
}

/// `playQueueByIndex` payload.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlayQueueByIndexWire {
    /// Zero-based index of the current item, when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_index: Option<usize>,
    /// Playback offset in milliseconds.
    pub position: u64,
    /// Owner username.
    pub username: String,
    /// Last modification timestamp (RFC 3339).
    pub changed: String,
    /// Client label that saved the queue.
    pub changed_by: String,
    /// Ordered tracks.
    pub entry: Vec<ChildWire>,
}

/// `bookmarks` wrapper.
#[derive(Clone, Debug, Serialize)]
pub struct BookmarksWire {
    /// User's saved bookmarks.
    pub bookmark: Vec<BookmarkWire>,
}

/// One bookmark entry.
#[derive(Clone, Debug, Serialize)]
pub struct BookmarkWire {
    /// Playback offset in milliseconds.
    pub position: u64,
    /// Owner username.
    pub username: String,
    /// Optional note.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// Creation timestamp (RFC 3339).
    pub created: String,
    /// Last modification timestamp (RFC 3339).
    pub changed: String,
    /// Bookmarked track metadata.
    pub entry: ChildWire,
}

/// `users` wrapper.
#[derive(Clone, Debug, Serialize)]
pub struct UsersWire {
    /// All users in directory order.
    pub user: Vec<UserWire>,
}

/// `user` payload for `getUser` and `getUsers`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
#[expect(
    clippy::struct_excessive_bools,
    reason = "Subsonic User wire contract defines each role as a separate boolean attribute"
)]
pub struct UserWire {
    /// Canonical username.
    pub username: String,
    /// Whether scrobbling is enabled.
    pub scrobbling_enabled: bool,
    /// Whether the user has admin privileges.
    pub admin_role: bool,
    /// Settings permission flag.
    pub settings_role: bool,
    /// Download permission flag.
    pub download_role: bool,
    /// Upload permission flag (false in phase 1).
    pub upload_role: bool,
    /// Playlist management permission flag.
    pub playlist_role: bool,
    /// Cover-art editing permission flag (false in phase 1).
    pub cover_art_role: bool,
    /// Commenting/rating permission flag.
    pub comment_role: bool,
    /// Podcast permission flag (false in phase 1).
    pub podcast_role: bool,
    /// Audio streaming permission flag.
    pub stream_role: bool,
    /// Jukebox permission flag (false in phase 1).
    pub jukebox_role: bool,
    /// Share permission flag (false in phase 1).
    pub share_role: bool,
    /// Video conversion permission flag (false in phase 1).
    pub video_conversion_role: bool,
    /// Accessible music folder ids (integers per OpenSubsonic JSON spec).
    pub folder: Vec<i64>,
}

/// `scanStatus` payload for `getScanStatus` and `startScan`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScanStatusWire {
    /// Whether a scan is currently active.
    pub scanning: bool,
    /// Indexed track count.
    pub count: u64,
    /// Scanned folder count.
    pub folder_count: u64,
    /// Last completed scan timestamp (RFC 3339), if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_scan: Option<String>,
}

/// `transcodeDecision` payload for `getTranscodeDecision`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TranscodeDecisionWire {
    /// Whether the track can be direct-played under the client's profile.
    pub can_direct_play: bool,
    /// Whether the server can transcode the track for the client.
    pub can_transcode: bool,
    /// Machine-readable reasons direct play was declined.
    pub transcode_reason: Vec<String>,
    /// Optional error message if neither direct play nor transcode works.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error_reason: Option<String>,
    /// Authenticated opaque token passed to `getTranscodeStream`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcode_params: Option<String>,
    /// Original stream technical details.
    pub source_stream: StreamDetailsWire,
    /// Target transcoded stream technical details, when transcoding.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub transcode_stream: Option<StreamDetailsWire>,
}

/// `StreamDetails` object inside `TranscodeDecision`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamDetailsWire {
    /// Transport protocol (`"http"`).
    pub protocol: String,
    /// Container identifier (for example `"flac"`, `"ogg"`, `"mp3"`).
    pub container: String,
    /// Audio codec identifier (for example `"flac"`, `"opus"`, `"mp3"`).
    pub codec: String,
    /// Channel count when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_channels: Option<u8>,
    /// Bitrate in bits per second when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_bitrate: Option<u64>,
    /// Sample rate in Hz when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_samplerate: Option<u32>,
    /// Bit depth when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio_bitdepth: Option<u8>,
}

/// `internetRadioStations` wrapper.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InternetRadioStationsWire {
    /// Every station, ordered by name.
    pub internet_radio_station: Vec<InternetRadioStationWire>,
}

/// One internet radio station.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct InternetRadioStationWire {
    /// Opaque station id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Upstream stream URL.
    pub stream_url: String,
    /// Optional homepage URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub home_page_url: Option<String>,
}
