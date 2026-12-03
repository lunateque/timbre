//! OpenSubsonic media item wire models: `Child`, `AlbumID3`, `ArtistID3`,
//! `NowPlayingEntry`, credits, ReplayGain, dates and lyrics.

use serde::Serialize;

/// Short artist reference (`{ id, name }`).
#[derive(Clone, Debug, Serialize)]
pub struct ArtistRefWire {
    /// Opaque artist id.
    pub id: String,
    /// Credited display name.
    pub name: String,
}

/// Genre item `{ name }` inside OpenSubsonic `genres` arrays.
#[derive(Clone, Debug, Serialize)]
pub struct ItemGenreWire {
    /// Genre display name.
    pub name: String,
}

/// Record label item `{ name }` inside OpenSubsonic `recordLabels` arrays.
#[derive(Clone, Debug, Serialize)]
pub struct RecordLabelWire {
    /// Label display name.
    pub name: String,
}

/// Contributor credit (`{ role, subRole?, artist }`).
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContributorWire {
    /// Credit role (`"composer"`, `"performer"`, ...).
    pub role: String,
    /// Optional instrument or specialization.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_role: Option<String>,
    /// Linked artist.
    pub artist: ArtistRefWire,
}

/// Partial or full calendar date (`{ year, month?, day? }`).
#[derive(Clone, Debug, Serialize)]
pub struct ItemDateWire {
    /// Release year.
    pub year: u32,
    /// Release month (`1..=12`), when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub month: Option<u8>,
    /// Release day (`1..=31`), when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub day: Option<u8>,
}

/// Disc subtitle entry inside `AlbumID3.discTitles`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscTitleWire {
    /// Disc number.
    pub disc: u32,
    /// Disc subtitle.
    pub title: String,
    /// Optional disc artwork id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_art: Option<String>,
}

/// ReplayGain metadata inside `Child.replayGain`.
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReplayGainWire {
    /// Track gain in dB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_gain: Option<f64>,
    /// Track peak amplitude ratio.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_peak: Option<f64>,
    /// Album gain in dB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_gain: Option<f64>,
    /// Album peak amplitude ratio.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_peak: Option<f64>,
}

/// OpenSubsonic `ArtistID3` wire representation.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtistId3Wire {
    /// Opaque artist id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Optional artwork id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_art: Option<String>,
    /// Number of credited albums.
    pub album_count: u64,
    /// Optional starred timestamp (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub starred: Option<String>,
    /// Optional `MusicBrainz` artist id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub music_brainz_id: Option<String>,
    /// Optional sort name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_name: Option<String>,
    /// Roles in which this artist is credited.
    pub roles: Vec<String>,
    /// Optional user rating (`1..=5`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_rating: Option<u8>,
    /// Optional average rating.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub average_rating: Option<f64>,
}

/// OpenSubsonic `AlbumID3` wire representation.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumId3Wire {
    /// Opaque album id.
    pub id: String,
    /// Display album name (with optional version suffix if configured).
    pub name: String,
    /// Display album artist string.
    pub artist: String,
    /// Primary album artist id, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist_id: Option<String>,
    /// Optional artwork id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_art: Option<String>,
    /// Number of tracks on the album.
    pub song_count: u64,
    /// Combined duration in whole seconds.
    pub duration: u64,
    /// Optional user play count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub play_count: Option<u64>,
    /// Indexed timestamp (RFC 3339).
    pub created: String,
    /// Optional starred timestamp (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub starred: Option<String>,
    /// Optional release year.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<u32>,
    /// Primary genre string, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    /// Optional most recent play timestamp (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub played: Option<String>,
    /// Optional user rating (`1..=5`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_rating: Option<u8>,
    /// Optional average rating.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub average_rating: Option<f64>,
    /// Optional `MusicBrainz` release id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub music_brainz_id: Option<String>,
    /// All album genres.
    pub genres: Vec<ItemGenreWire>,
    /// Ordered album artist links.
    pub artists: Vec<ArtistRefWire>,
    /// Formatted display artist text.
    pub display_artist: String,
    /// Release types (including `"compilation"`).
    pub release_types: Vec<String>,
    /// Tagged moods.
    pub moods: Vec<String>,
    /// Optional sort name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_name: Option<String>,
    /// Optional original release date.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub original_release_date: Option<ItemDateWire>,
    /// Optional release date.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub release_date: Option<ItemDateWire>,
    /// Whether this album is a compilation.
    pub is_compilation: bool,
    /// Explicit advisory (`""`, `"explicit"`, or `"clean"`).
    pub explicit_status: String,
    /// Disc subtitles.
    pub disc_titles: Vec<DiscTitleWire>,
    /// Record labels.
    pub record_labels: Vec<RecordLabelWire>,
    /// Optional release edition/version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// OpenSubsonic `Child` wire representation (songs, directories, legacy album entries).
#[derive(Clone, Debug, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChildWire {
    /// Opaque item id.
    pub id: String,
    /// Parent album or directory id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// `true` for directories and legacy album children, `false` for tracks.
    pub is_dir: bool,
    /// Track or folder title.
    pub title: String,
    /// Album title.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    /// Display artist name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    /// Track number within disc.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track: Option<u32>,
    /// Release year.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<u32>,
    /// Primary genre string.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genre: Option<String>,
    /// Optional artwork id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cover_art: Option<String>,
    /// Encoded file size in bytes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<u64>,
    /// MIME content type.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// Filename extension.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub suffix: Option<String>,
    /// Duration in whole seconds.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration: Option<u64>,
    /// Bitrate in kbps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bit_rate: Option<u32>,
    /// Disc number.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disc_number: Option<u32>,
    /// Indexed timestamp (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub created: Option<String>,
    /// Containing album id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_id: Option<String>,
    /// Primary artist id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist_id: Option<String>,
    /// Media category (`"music"` for songs).
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub item_type: Option<String>,
    /// Always `false` for audio tracks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub is_video: Option<bool>,
    /// Tempo in BPM.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bpm: Option<u32>,
    /// Track comment tag.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub comment: Option<String>,
    /// Optional sort name.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort_name: Option<String>,
    /// Media type (`"song"` or `"album"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
    /// `MusicBrainz` recording or release id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub music_brainz_id: Option<String>,
    /// ISRC identifiers.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub isrc: Option<Vec<String>>,
    /// All genres.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub genres: Option<Vec<ItemGenreWire>>,
    /// Track artist links.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artists: Option<Vec<ArtistRefWire>>,
    /// Formatted display artist string.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_artist: Option<String>,
    /// Album artist links.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_artists: Option<Vec<ArtistRefWire>>,
    /// Formatted display album artist string.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_album_artist: Option<String>,
    /// Contributor credits.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub contributors: Option<Vec<ContributorWire>>,
    /// Formatted composer display string.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_composer: Option<String>,
    /// Tagged moods.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moods: Option<Vec<String>>,
    /// ReplayGain values.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub replay_gain: Option<ReplayGainWire>,
    /// Channel count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel_count: Option<u8>,
    /// Sample rate in Hz.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sampling_rate: Option<u32>,
    /// Bit depth.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bit_depth: Option<u8>,
    /// Explicit status (`""`, `"explicit"`, or `"clean"`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explicit_status: Option<String>,
    /// Optional starred timestamp (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub starred: Option<String>,
    /// Optional user rating (`1..=5`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_rating: Option<u8>,
    /// Optional average rating.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub average_rating: Option<f64>,
    /// Optional user play count.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub play_count: Option<u64>,
    /// Optional last played timestamp (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub played: Option<String>,
}

/// Active playback entry inside `nowPlaying`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NowPlayingEntryWire {
    /// Track metadata.
    #[serde(flatten)]
    pub child: ChildWire,
    /// Canonical username playing the track.
    pub username: String,
    /// Whole minutes since the last now-playing report.
    pub minutes_ago: u64,
    /// Numeric player identifier.
    pub player_id: u64,
    /// Client application label.
    pub player_name: String,
}

/// Legacy `lyrics` response payload.
#[derive(Clone, Debug, Serialize)]
pub struct LyricsWire {
    /// Artist name, if known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artist: Option<String>,
    /// Track title, if known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Plain-text lyrics body.
    pub value: String,
}

/// OpenSubsonic `StructuredLyrics` entry inside `lyricsList`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StructuredLyricsWire {
    /// Track artist display text.
    pub display_artist: String,
    /// Track title display text.
    pub display_title: String,
    /// ISO language code (`"xxx"` when untagged).
    pub lang: String,
    /// Synchronization offset in milliseconds.
    pub offset: i64,
    /// Whether line timestamps are present.
    pub synced: bool,
    /// Ordered lyric lines.
    pub line: Vec<LyricsLineWire>,
}

/// One lyric line inside `StructuredLyrics`.
#[derive(Clone, Debug, Serialize)]
pub struct LyricsLineWire {
    /// Start timestamp in milliseconds, when synced.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<u64>,
    /// Line text.
    pub value: String,
}
