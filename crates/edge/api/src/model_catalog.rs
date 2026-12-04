//! Catalog, lyrics, search, and folder wire DTOs for `/api/v1`.

use crate::model::PageWire;
use serde::Serialize;

/// Credited artist entry on an album or track.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CreditWire {
    /// Linked opaque artist id.
    pub artist_id: String,
    /// Credited display name.
    pub artist_name: String,
    /// Credit role (`"artist"`, `"albumartist"`, `"composer"`, ...).
    pub role: String,
    /// Instrument or role specialization, when tagged.
    pub sub_role: Option<String>,
    /// Verbatim join separator between this credit and the next.
    pub join_phrase: String,
}

/// Full or partial release date.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct ItemDateWire {
    /// Year of release.
    pub year: u32,
    /// Month of release (1..=12), when known.
    pub month: Option<u8>,
    /// Day of release (1..=31), when known.
    pub day: Option<u8>,
}

/// Disc subtitle and optional disc artwork id.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DiscTitleWire {
    /// Disc number.
    pub disc: u32,
    /// Disc subtitle.
    pub title: String,
    /// Artwork id for this disc, when available.
    pub cover_art_id: Option<String>,
}

/// Named movement in a classical work.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MovementWire {
    /// Movement title, when tagged.
    pub name: Option<String>,
    /// Movement index within the work.
    pub number: Option<u32>,
    /// Total movements in the work.
    pub total: Option<u32>,
}

/// ReplayGain metadata for a track.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize)]
pub struct ReplayGainWire {
    /// Track gain in decibels.
    pub track_gain: Option<f64>,
    /// Track peak amplitude ratio.
    pub track_peak: Option<f64>,
    /// Album gain in decibels.
    pub album_gain: Option<f64>,
    /// Album peak amplitude ratio.
    pub album_peak: Option<f64>,
}

/// Scanned artist wire representation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ArtistWire {
    /// Opaque artist id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Tagged sort name, when supplied.
    pub sort_name: Option<String>,
    /// Normalized browse order name.
    pub order_name: String,
    /// `MusicBrainz` artist id, when tagged.
    pub musicbrainz_id: Option<String>,
    /// Credit roles held by this artist.
    pub roles: Vec<String>,
    /// Number of albums credited to this artist.
    pub album_count: u64,
    /// Artwork id, when available.
    pub cover_art_id: Option<String>,
}

/// Scanned album wire representation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AlbumWire {
    /// Opaque album id.
    pub id: String,
    /// Display title.
    pub name: String,
    /// Tagged sort name, when supplied.
    pub sort_name: Option<String>,
    /// Normalized browse order name.
    pub order_name: String,
    /// Display album artist text.
    pub display_artist: String,
    /// Ordered credits on the album.
    pub credits: Vec<CreditWire>,
    /// `MusicBrainz` release id.
    pub musicbrainz_id: Option<String>,
    /// `MusicBrainz` release-group id.
    pub release_group_id: Option<String>,
    /// Tagged release edition/version.
    pub version: Option<String>,
    /// Tagged release types.
    pub release_types: Vec<String>,
    /// Compilation provenance (`"tag"`, `"derived"`, or `null`).
    pub compilation: Option<&'static str>,
    /// Tagged release year.
    pub year: Option<u32>,
    /// Original release date.
    pub original_release_date: Option<ItemDateWire>,
    /// Date of this release.
    pub release_date: Option<ItemDateWire>,
    /// Disc subtitles in disc order.
    pub disc_titles: Vec<DiscTitleWire>,
    /// Release record labels.
    pub record_labels: Vec<String>,
    /// Tagged moods.
    pub moods: Vec<String>,
    /// Genre display names.
    pub genres: Vec<String>,
    /// Content advisory (`"none"`, `"explicit"`, `"clean"`, or `null`).
    pub explicit_status: Option<&'static str>,
    /// Selected artwork id, when available.
    pub cover_art_id: Option<String>,
    /// Number of tracks on the album.
    pub song_count: u64,
    /// Combined duration in milliseconds.
    pub duration_ms: u64,
    /// First-indexed timestamp in Unix milliseconds.
    pub created_at_ms: u64,
}

/// Scanned track wire representation.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct TrackWire {
    /// Opaque track id.
    pub id: String,
    /// Track title.
    pub title: String,
    /// Tagged sort title, when supplied.
    pub sort_name: Option<String>,
    /// Containing album id.
    pub album_id: String,
    /// Containing album display name.
    pub album: String,
    /// Display artist text.
    pub display_artist: String,
    /// Display album artist text.
    pub display_album_artist: String,
    /// Display composer text.
    pub display_composer: String,
    /// Ordered artist and contributor credits.
    pub credits: Vec<CreditWire>,
    /// Track number within disc.
    pub track_number: Option<u32>,
    /// Disc number.
    pub disc_number: Option<u32>,
    /// Release year.
    pub year: Option<u32>,
    /// Genre display names.
    pub genres: Vec<String>,
    /// `MusicBrainz` recording id.
    pub musicbrainz_id: Option<String>,
    /// Tagged ISRCs.
    pub isrc: Vec<String>,
    /// Tagged moods.
    pub moods: Vec<String>,
    /// Tempo in BPM.
    pub bpm: Option<u32>,
    /// Tagged comment.
    pub comment: Option<String>,
    /// Media type, when known.
    pub media_type: Option<String>,
    /// Content advisory (`"none"`, `"explicit"`, `"clean"`, or `null`).
    pub explicit_status: Option<&'static str>,
    /// Classical movement entries.
    pub movements: Vec<MovementWire>,
    /// Tagged groupings.
    pub groupings: Vec<String>,
    /// Tagged work titles.
    pub works: Vec<String>,
    /// Whether tags prefer showing movement metadata over title.
    pub show_movement: Option<bool>,
    /// ReplayGain tags.
    pub replay_gain: ReplayGainWire,
    /// Selected artwork id, when available.
    pub cover_art_id: Option<String>,
    /// Duration in milliseconds.
    pub duration_ms: u64,
    /// Encoded file size in bytes.
    pub size: u64,
    /// Audio bitrate in kbps.
    pub bitrate_kbps: Option<u32>,
    /// Sample rate in Hz.
    pub sample_rate: Option<u32>,
    /// Audio channel count.
    pub channels: Option<u8>,
    /// Bits per sample, when applicable.
    pub bit_depth: Option<u8>,
    /// Lowercase source file extension.
    pub suffix: String,
    /// Canonical file container identifier (e.g. `"flac"`, `"mp4"`, `"ogg"`), when known.
    pub container: Option<String>,
    /// Canonical audio codec identifier (e.g. `"flac"`, `"aac"`, `"alac"`, `"opus"`), when known.
    pub codec: Option<String>,
    /// Deterministic catalog file validator derived from `(mtime, size)`.
    pub validator: Option<String>,
    /// First-indexed timestamp in Unix milliseconds.
    pub created_at_ms: u64,
}

/// Artist detail paired with a page of albums.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ArtistDetailWire {
    /// Artist metadata.
    pub artist: ArtistWire,
    /// Page of credited albums.
    pub albums: PageWire<AlbumWire>,
}

/// Album detail paired with a page of tracks.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct AlbumDetailWire {
    /// Album metadata.
    pub album: AlbumWire,
    /// Page of tracks in disc and track number order.
    pub tracks: PageWire<TrackWire>,
}

/// One timed word or fragment within a lyric line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct WordCueWire {
    /// Display offset from track start in milliseconds.
    pub start_ms: u64,
    /// Fragment text.
    pub text: String,
}

/// One timed or untimed line in a lyrics track.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LyricLineWire {
    /// Display offset from track start in milliseconds, when timed.
    pub start_ms: Option<u64>,
    /// Full line text.
    pub text: String,
    /// Inline word cues in text order.
    pub words: Vec<WordCueWire>,
}

/// One lyrics track (language/variant).
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LyricsWire {
    /// Language label, when known.
    pub language: Option<String>,
    /// Tag description, when present.
    pub description: Option<String>,
    /// Whether lines carry timestamps.
    pub synced: bool,
    /// Lines in display order.
    pub lines: Vec<LyricLineWire>,
}

/// Response payload for `GET /api/v1/tracks/{id}/lyrics`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LyricsListWire {
    /// All lyrics tracks available for the requested track.
    pub lyrics: Vec<LyricsWire>,
}

/// Genre summary with album and track counts.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct GenreWire {
    /// Display name.
    pub name: String,
    /// Distinct album count.
    pub album_count: u64,
    /// Track count.
    pub track_count: u64,
}

/// Multi-category search result (`GET /api/v1/search`).
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct SearchWire {
    /// Matching artists.
    pub artists: PageWire<ArtistWire>,
    /// Matching albums.
    pub albums: PageWire<AlbumWire>,
    /// Matching tracks.
    pub tracks: PageWire<TrackWire>,
}

/// Configured music root without leaking its host filesystem path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LibraryRootWire {
    /// Opaque root id.
    pub id: String,
    /// Opaque folder id of the root directory.
    pub folder_id: String,
    /// Display leaf name of the root directory.
    pub name: String,
}

/// One direct child of a scanned folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FolderEntryWire {
    /// A visible subdirectory.
    Folder {
        /// Opaque folder id.
        id: String,
        /// Directory name.
        name: String,
    },
    /// An indexed audio file.
    Audio {
        /// File name.
        name: String,
        /// Linked catalog track id.
        track_id: String,
    },
    /// A recognized image file.
    Image {
        /// File name.
        name: String,
    },
    /// A lyrics sidecar file.
    Lyrics {
        /// File name.
        name: String,
    },
}

/// One scanned folder and a page of its visible children.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FolderWire {
    /// Opaque folder id.
    pub id: String,
    /// Containing music root id.
    pub root_id: String,
    /// Parent folder id, or `null` at a root.
    pub parent_id: Option<String>,
    /// Directory name.
    pub name: String,
    /// Forward-slash path relative to the music root.
    pub relative_path: String,
    /// Library tree version observed when reading this folder.
    pub version: u64,
    /// Page of visible children.
    pub children: PageWire<FolderEntryWire>,
}
