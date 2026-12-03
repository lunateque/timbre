//! OpenSubsonic browsing, directory, list, starred and search wrapper payloads.

use crate::model_media::{AlbumId3Wire, ArtistId3Wire, ChildWire, NowPlayingEntryWire};
use serde::Serialize;

/// `musicFolders` wrapper.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MusicFoldersWire {
    /// Configured music folders.
    pub music_folder: Vec<MusicFolderWire>,
}

/// One music folder entry.
#[derive(Clone, Debug, Serialize)]
pub struct MusicFolderWire {
    /// Numeric music folder id per OpenSubsonic JSON spec.
    pub id: i64,
    /// Display name (leaf directory name).
    pub name: String,
}

/// `indexes` payload for `getIndexes`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexesWire {
    /// Monotonic library tree version.
    pub last_modified: u64,
    /// Articles stripped when indexing.
    pub ignored_articles: String,
    /// Alphabetical index groups.
    pub index: Vec<FolderIndexWire>,
}

/// One letter group in `getIndexes`.
#[derive(Clone, Debug, Serialize)]
pub struct FolderIndexWire {
    /// Group initial (`"A"`..`"Z"` or `"#"`).
    pub name: String,
    /// Top-level directories under that initial.
    pub artist: Vec<IndexArtistWire>,
}

/// One directory entry in `getIndexes` or legacy `search2`/`getStarred`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct IndexArtistWire {
    /// Opaque id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Optional starred timestamp (RFC 3339).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub starred: Option<String>,
    /// Optional user rating (`1..=5`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_rating: Option<u8>,
    /// Optional average rating.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub average_rating: Option<f64>,
}

/// `directory` payload for `getMusicDirectory`.
#[derive(Clone, Debug, Serialize)]
pub struct DirectoryWire {
    /// Opaque folder id.
    pub id: String,
    /// Parent folder id when not at a root.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Directory name.
    pub name: String,
    /// Child directories and audio tracks.
    pub child: Vec<ChildWire>,
}

/// `genres` wrapper.
#[derive(Clone, Debug, Serialize)]
pub struct GenresWire {
    /// Ordered genres.
    pub genre: Vec<GenreWire>,
}

/// One genre entry.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GenreWire {
    /// Display genre name.
    pub value: String,
    /// Number of tracks carrying this genre.
    pub song_count: u64,
    /// Number of distinct albums carrying this genre.
    pub album_count: u64,
}

/// `artists` wrapper for `getArtists`.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtistsWire {
    /// Articles ignored during alphabetical sorting.
    pub ignored_articles: String,
    /// Alphabetical artist index groups.
    pub index: Vec<ArtistIndexWire>,
}

/// One letter group in `getArtists`.
#[derive(Clone, Debug, Serialize)]
pub struct ArtistIndexWire {
    /// Group initial (`"A"`..`"Z"` or `"#"`).
    pub name: String,
    /// Artists in this letter group.
    pub artist: Vec<ArtistId3Wire>,
}

/// `artist` payload with nested `album` list for `getArtist`.
#[derive(Clone, Debug, Serialize)]
pub struct ArtistWithAlbumsWire {
    /// Artist metadata.
    #[serde(flatten)]
    pub artist: ArtistId3Wire,
    /// Credited albums.
    pub album: Vec<AlbumId3Wire>,
}

/// `album` payload with nested `song` list for `getAlbum`.
#[derive(Clone, Debug, Serialize)]
pub struct AlbumWithSongsWire {
    /// Album metadata.
    #[serde(flatten)]
    pub album: AlbumId3Wire,
    /// Album tracks in disc/track order.
    pub song: Vec<ChildWire>,
}

/// `artistInfo2` local payload.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArtistInfo2Wire {
    /// Optional `MusicBrainz` artist id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub music_brainz_id: Option<String>,
    /// Similar artists (empty in phase 1).
    pub similar_artist: Vec<ArtistId3Wire>,
}

/// `albumInfo` local payload.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AlbumInfoWire {
    /// Optional `MusicBrainz` release id.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub music_brainz_id: Option<String>,
}

/// `albumList2` wrapper.
#[derive(Clone, Debug, Serialize)]
pub struct AlbumList2Wire {
    /// Ordered ID3 albums.
    pub album: Vec<AlbumId3Wire>,
}

/// Legacy `albumList` wrapper.
#[derive(Clone, Debug, Serialize)]
pub struct AlbumListLegacyWire {
    /// Ordered album children.
    pub album: Vec<ChildWire>,
}

/// Wrapper for `randomSongs`, `songsByGenre`, and `topSongs`.
#[derive(Clone, Debug, Serialize)]
pub struct SongsWire {
    /// Ordered tracks.
    pub song: Vec<ChildWire>,
}

/// `starred2` payload.
#[derive(Clone, Debug, Serialize)]
pub struct Starred2Wire {
    /// Starred artists.
    pub artist: Vec<ArtistId3Wire>,
    /// Starred albums.
    pub album: Vec<AlbumId3Wire>,
    /// Starred tracks.
    pub song: Vec<ChildWire>,
}

/// Legacy `starred` payload.
#[derive(Clone, Debug, Serialize)]
pub struct StarredLegacyWire {
    /// Starred artists.
    pub artist: Vec<IndexArtistWire>,
    /// Starred albums.
    pub album: Vec<ChildWire>,
    /// Starred tracks.
    pub song: Vec<ChildWire>,
}

/// `nowPlaying` wrapper.
#[derive(Clone, Debug, Serialize)]
pub struct NowPlayingWire {
    /// Active playback reports.
    pub entry: Vec<NowPlayingEntryWire>,
}

/// `searchResult3` payload.
#[derive(Clone, Debug, Serialize)]
pub struct SearchResult3Wire {
    /// Matching artists.
    pub artist: Vec<ArtistId3Wire>,
    /// Matching albums.
    pub album: Vec<AlbumId3Wire>,
    /// Matching tracks.
    pub song: Vec<ChildWire>,
}

/// Legacy `searchResult2` payload.
#[derive(Clone, Debug, Serialize)]
pub struct SearchResult2Wire {
    /// Matching artists.
    pub artist: Vec<IndexArtistWire>,
    /// Matching albums.
    pub album: Vec<ChildWire>,
    /// Matching tracks.
    pub song: Vec<ChildWire>,
}
