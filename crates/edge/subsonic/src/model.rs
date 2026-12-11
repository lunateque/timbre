//! OpenSubsonic response envelope and top-level payload enum.

pub use crate::model_lists::*;
pub use crate::model_ops::*;

use crate::model_media::{ChildWire, LyricsWire};
use crate::{API_VERSION, SERVER_TYPE, SERVER_VERSION};
use serde::Serialize;

/// Outer JSON wrapper `{"subsonic-response": ...}`.
#[derive(Serialize)]
pub struct JsonWrapper<'a> {
    /// The single Subsonic envelope object.
    #[serde(rename = "subsonic-response")]
    pub subsonic_response: &'a Envelope,
}

/// Top-level Subsonic response envelope shared by JSON and XML renderers.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Envelope {
    /// `"ok"` or `"failed"`.
    pub status: &'static str,
    /// Subsonic REST API version (`"1.16.1"`).
    pub version: &'static str,
    /// Server implementation type (`"timbre"`).
    #[serde(rename = "type")]
    pub server_type: &'static str,
    /// Server version string.
    pub server_version: &'static str,
    /// Always `true` for OpenSubsonic responses.
    pub open_subsonic: bool,
    /// Present when `status == "failed"`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<ErrorWire>,
    /// Present when `status == "ok"` and the endpoint returns a body.
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Payload>,
}

impl Envelope {
    /// Build a successful envelope with `payload`.
    #[must_use]
    pub fn ok(payload: Payload) -> Self {
        let payload = matches!(payload, Payload::Empty)
            .then_some(None)
            .unwrap_or(Some(payload));
        Self {
            status: "ok",
            version: API_VERSION,
            server_type: SERVER_TYPE,
            server_version: SERVER_VERSION,
            open_subsonic: true,
            error: None,
            payload,
        }
    }

    /// Build a failed envelope carrying `code` and `message`.
    #[must_use]
    pub fn err(code: u16, message: &str) -> Self {
        Self {
            status: "failed",
            version: API_VERSION,
            server_type: SERVER_TYPE,
            server_version: SERVER_VERSION,
            open_subsonic: true,
            error: Some(ErrorWire {
                code,
                message: message.to_owned(),
            }),
            payload: None,
        }
    }

    /// Wrap this envelope for JSON serialization.
    #[must_use]
    pub const fn as_json_wrapper(&self) -> JsonWrapper<'_> {
        JsonWrapper {
            subsonic_response: self,
        }
    }
}

/// Subsonic wire error body.
#[derive(Clone, Debug, Serialize)]
pub struct ErrorWire {
    /// Numeric Subsonic error code.
    pub code: u16,
    /// User-safe error description.
    pub message: String,
}

/// Typed OpenSubsonic response body rendered into JSON or XML.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum Payload {
    /// Empty `status="ok"` body (`ping`, write endpoints).
    Empty,
    /// `getLicense`.
    License(LicenseWire),
    /// `getOpenSubsonicExtensions`.
    OpenSubsonicExtensions(Vec<ExtensionWire>),
    /// `tokenInfo`.
    TokenInfo(TokenInfoWire),
    /// `getMusicFolders`.
    MusicFolders(MusicFoldersWire),
    /// `getIndexes`.
    Indexes(IndexesWire),
    /// `getMusicDirectory`.
    Directory(DirectoryWire),
    /// `getGenres`.
    Genres(GenresWire),
    /// `getArtists`.
    Artists(ArtistsWire),
    /// `getArtist`.
    Artist(ArtistWithAlbumsWire),
    /// `getAlbum`.
    Album(Box<AlbumWithSongsWire>),
    /// `getSong`.
    Song(Box<ChildWire>),
    /// `getArtistInfo` (folder ids accepted).
    ArtistInfo(ArtistInfo2Wire),
    /// `getArtistInfo2`.
    ArtistInfo2(ArtistInfo2Wire),
    /// `getAlbumInfo` and `getAlbumInfo2`.
    AlbumInfo(AlbumInfoWire),
    /// `getAlbumList2`.
    AlbumList2(AlbumList2Wire),
    /// `getAlbumList` (legacy).
    AlbumList(AlbumListLegacyWire),
    /// `getRandomSongs`.
    RandomSongs(SongsWire),
    /// `getSongsByGenre`.
    SongsByGenre(SongsWire),
    /// `getStarred2`.
    Starred2(Starred2Wire),
    /// `getStarred` (legacy).
    Starred(StarredLegacyWire),
    /// `getNowPlaying`.
    NowPlaying(NowPlayingWire),
    /// `getTopSongs`.
    TopSongs(SongsWire),
    /// `search3`.
    SearchResult3(SearchResult3Wire),
    /// `search2` (legacy).
    SearchResult2(SearchResult2Wire),
    /// `getPlaylists`.
    Playlists(PlaylistsWire),
    /// `getPlaylist` and `createPlaylist`.
    Playlist(PlaylistWire),
    /// `getLyrics`.
    Lyrics(LyricsWire),
    /// `getLyricsBySongId`.
    LyricsList(LyricsListWire),
    /// `getPlayQueue`.
    PlayQueue(PlayQueueWire),
    /// `getPlayQueueByIndex`.
    PlayQueueByIndex(PlayQueueByIndexWire),
    /// `getBookmarks`.
    Bookmarks(BookmarksWire),
    /// `getUser`.
    User(UserWire),
    /// `getUsers`.
    Users(UsersWire),
    /// `getScanStatus` and `startScan`.
    ScanStatus(ScanStatusWire),
    /// `getTranscodeDecision`.
    TranscodeDecision(TranscodeDecisionWire),
    /// `getInternetRadioStations`.
    InternetRadioStations(InternetRadioStationsWire),
}
