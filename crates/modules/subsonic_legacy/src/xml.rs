//! Strict XML 1.0 serializer implementing `timbre_edge_subsonic::SubsonicXml`.

use crate::failures::LegacyFailure;
use crate::{xml_items, xml_lists, xml_ops};
use std::fmt::Write as _;
use timbre_edge_subsonic::SubsonicXml;
use timbre_edge_subsonic::model::{
    AlbumList2Wire, AlbumListLegacyWire, Envelope, ExtensionWire, LicenseWire, NowPlayingWire,
    Payload, ScanStatusWire, TokenInfoWire,
};
use timbre_kernel::{Fallible, Port};

/// Hard ceiling on rendered XML response size (16 MiB) so large lists cannot
/// allocate unbounded buffers.
const MAX_XML_BYTES: usize = 16 * 1024 * 1024;

/// `SubsonicXml` port implementation registered by `subsonic_legacy`.
pub(crate) struct XmlRenderer;

impl Port for XmlRenderer {}

impl SubsonicXml for XmlRenderer {
    fn render(&self, envelope: &Envelope) -> Fallible<Vec<u8>> {
        render_envelope(envelope)
    }
}

/// Whether `c` is a legal XML 1.0 character (W3C XML 1.0 section 2.2).
///
/// Strips C0 controls other than tab, LF and CR as well as U+FFFE and U+FFFF.
const fn is_xml_char(c: char) -> bool {
    matches!(
        c,
        '\u{09}'
            | '\u{0A}'
            | '\u{0D}'
            | '\u{20}'..='\u{D7FF}'
            | '\u{E000}'..='\u{FFFD}'
            | '\u{10000}'..='\u{10FFFF}'
    )
}

/// Escape an XML 1.0 attribute value (`&`, `<`, `>`, `"`, `'`) and strip
/// illegal XML 1.0 control characters.
#[cfg(any(test, feature = "fuzzing"))]
pub(crate) fn escape_attr(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    push_escaped_attr(&mut out, input);
    out
}

/// Escape XML 1.0 element text (`&`, `<`, `>`) and strip illegal XML 1.0
/// control characters.
#[cfg(any(test, feature = "fuzzing"))]
pub(crate) fn escape_text(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    push_escaped_text(&mut out, input);
    out
}

fn push_escaped_attr(out: &mut String, input: &str) {
    for c in input.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if is_xml_char(c) => out.push(c),
            _ => {}
        }
    }
}

fn push_escaped_text(out: &mut String, input: &str) {
    for c in input.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c if is_xml_char(c) => out.push(c),
            _ => {}
        }
    }
}

/// Minimal UTF-8 XML 1.0 builder that escapes all attribute and text values
/// and enforces [`MAX_XML_BYTES`].
pub(crate) struct XmlWriter {
    buf: String,
    overflowed: bool,
}

impl XmlWriter {
    fn new() -> Self {
        let mut buf = String::with_capacity(256);
        buf.push_str(r#"<?xml version="1.0" encoding="UTF-8"?>"#);
        Self {
            buf,
            overflowed: false,
        }
    }

    fn into_bytes(self) -> Fallible<Vec<u8>> {
        if self.overflowed || self.buf.len() > MAX_XML_BYTES {
            return Err(LegacyFailure::ResponseTooLarge.boxed());
        }
        Ok(self.buf.into_bytes())
    }

    fn check_cap(&mut self) -> bool {
        if self.overflowed {
            return false;
        }
        if self.buf.len() > MAX_XML_BYTES {
            self.overflowed = true;
            self.buf.clear();
            return false;
        }
        true
    }

    pub(crate) fn start(&mut self, tag: &str) {
        if !self.check_cap() {
            return;
        }
        self.buf.push('<');
        self.buf.push_str(tag);
    }

    pub(crate) fn attr(&mut self, name: &str, value: &str) {
        if !self.check_cap() {
            return;
        }
        self.buf.push(' ');
        self.buf.push_str(name);
        self.buf.push_str("=\"");
        push_escaped_attr(&mut self.buf, value);
        self.buf.push('"');
        let _ = self.check_cap();
    }

    pub(crate) fn attr_opt(&mut self, name: &str, value: Option<&str>) {
        if let Some(value) = value {
            self.attr(name, value);
        }
    }

    pub(crate) fn attr_bool(&mut self, name: &str, value: bool) {
        self.attr(name, if value { "true" } else { "false" });
    }

    pub(crate) fn attr_opt_bool(&mut self, name: &str, value: Option<bool>) {
        if let Some(value) = value {
            self.attr_bool(name, value);
        }
    }

    pub(crate) fn attr_num<T: std::fmt::Display>(&mut self, name: &str, value: T) {
        if !self.check_cap() {
            return;
        }
        self.buf.push(' ');
        self.buf.push_str(name);
        self.buf.push_str("=\"");
        let _ = write!(self.buf, "{value}");
        self.buf.push('"');
        let _ = self.check_cap();
    }

    pub(crate) fn attr_opt_num<T: std::fmt::Display>(&mut self, name: &str, value: Option<T>) {
        if let Some(value) = value {
            self.attr_num(name, value);
        }
    }

    pub(crate) fn attr_opt_f64(&mut self, name: &str, value: Option<f64>) {
        if let Some(value) = value
            && value.is_finite()
        {
            self.attr_num(name, value);
        }
    }

    pub(crate) fn open(&mut self) {
        if self.check_cap() {
            self.buf.push('>');
        }
    }

    pub(crate) fn empty(&mut self) {
        if self.check_cap() {
            self.buf.push_str("/>");
        }
    }

    pub(crate) fn end(&mut self, tag: &str) {
        if !self.check_cap() {
            return;
        }
        self.buf.push_str("</");
        self.buf.push_str(tag);
        self.buf.push('>');
    }

    pub(crate) fn text(&mut self, value: &str) {
        if !self.check_cap() {
            return;
        }
        push_escaped_text(&mut self.buf, value);
        let _ = self.check_cap();
    }

    pub(crate) fn text_elem(&mut self, tag: &str, value: &str) {
        self.start(tag);
        self.open();
        self.text(value);
        self.end(tag);
    }
}

/// Render an `OpenSubsonic` [`Envelope`] into a UTF-8 XML 1.0 document.
pub(crate) fn render_envelope(envelope: &Envelope) -> Fallible<Vec<u8>> {
    let Envelope {
        status,
        version,
        server_type,
        server_version,
        open_subsonic,
        error,
        payload,
    } = envelope;
    let mut w = XmlWriter::new();
    w.start("subsonic-response");
    w.attr("xmlns", "http://subsonic.org/restapi");
    w.attr("status", status);
    w.attr("version", version);
    w.attr("type", server_type);
    w.attr("serverVersion", server_version);
    w.attr_bool("openSubsonic", *open_subsonic);
    w.open();
    if let Some(err) = error {
        w.start("error");
        w.attr_num("code", err.code);
        w.attr("message", &err.message);
        w.empty();
    }
    if let Some(body) = payload {
        write_payload(&mut w, body);
    }
    w.end("subsonic-response");
    w.into_bytes()
}

fn write_payload(w: &mut XmlWriter, payload: &Payload) {
    match payload {
        Payload::Empty => {}
        Payload::License(LicenseWire { valid }) => {
            w.start("license");
            w.attr_bool("valid", *valid);
            w.empty();
        }
        Payload::OpenSubsonicExtensions(exts) => write_extensions(w, exts),
        Payload::TokenInfo(TokenInfoWire { username }) => {
            w.start("tokenInfo");
            w.attr("username", username);
            w.empty();
        }
        Payload::MusicFolders(folders) => xml_lists::write_music_folders(w, folders),
        Payload::Indexes(indexes) => xml_lists::write_indexes(w, indexes),
        Payload::Directory(dir) => xml_lists::write_directory(w, dir),
        Payload::Genres(genres) => xml_lists::write_genres(w, genres),
        Payload::Artists(artists) => xml_lists::write_artists(w, artists),
        Payload::Artist(artist) => xml_items::write_artist_with_albums(w, artist),
        Payload::Album(album) => xml_items::write_album_with_songs(w, album),
        Payload::Song(song) => xml_items::write_child(w, "song", song),
        Payload::ArtistInfo(info) => xml_lists::write_artist_info(w, "artistInfo", info),
        Payload::ArtistInfo2(info) => xml_lists::write_artist_info(w, "artistInfo2", info),
        Payload::AlbumInfo(info) => xml_lists::write_album_info(w, info),
        Payload::AlbumList2(AlbumList2Wire { album }) => {
            w.start("albumList2");
            w.open();
            for item in album {
                xml_items::write_album_id3(w, "album", item);
            }
            w.end("albumList2");
        }
        Payload::AlbumList(AlbumListLegacyWire { album }) => {
            w.start("albumList");
            w.open();
            for item in album {
                xml_items::write_child(w, "album", item);
            }
            w.end("albumList");
        }
        Payload::RandomSongs(songs) => xml_lists::write_songs(w, "randomSongs", songs),
        Payload::SongsByGenre(songs) => xml_lists::write_songs(w, "songsByGenre", songs),
        Payload::TopSongs(songs) => xml_lists::write_songs(w, "topSongs", songs),
        Payload::Starred2(starred) => xml_lists::write_starred2(w, starred),
        Payload::Starred(starred) => xml_lists::write_starred_legacy(w, starred),
        Payload::NowPlaying(NowPlayingWire { entry }) => {
            w.start("nowPlaying");
            w.open();
            for item in entry {
                xml_items::write_now_playing_entry(w, item);
            }
            w.end("nowPlaying");
        }
        Payload::SearchResult3(res) => xml_lists::write_search_result3(w, res),
        Payload::SearchResult2(res) => xml_lists::write_search_result2(w, res),
        Payload::Playlists(playlists) => xml_ops::write_playlists(w, playlists),
        Payload::Playlist(playlist) => xml_ops::write_playlist(w, playlist),
        Payload::Lyrics(lyrics) => xml_ops::write_lyrics(w, lyrics),
        Payload::LyricsList(list) => xml_ops::write_lyrics_list(w, list),
        Payload::PlayQueue(queue) => xml_ops::write_play_queue(w, queue),
        Payload::PlayQueueByIndex(queue) => xml_ops::write_play_queue_by_index(w, queue),
        Payload::Bookmarks(bookmarks) => xml_ops::write_bookmarks(w, bookmarks),
        Payload::User(user) => xml_ops::write_user(w, user),
        Payload::Users(users) => xml_ops::write_users(w, users),
        Payload::ScanStatus(status) => write_scan_status(w, status),
        Payload::TranscodeDecision(decision) => xml_ops::write_transcode_decision(w, decision),
        Payload::InternetRadioStations(stations) => {
            xml_ops::write_internet_radio_stations(w, stations);
        }
    }
}

fn write_extensions(w: &mut XmlWriter, exts: &[ExtensionWire]) {
    for ExtensionWire { name, versions } in exts {
        w.start("openSubsonicExtensions");
        w.attr("name", name);
        w.open();
        for version in versions {
            w.text_elem("versions", &version.to_string());
        }
        w.end("openSubsonicExtensions");
    }
}

fn write_scan_status(w: &mut XmlWriter, status: &ScanStatusWire) {
    let ScanStatusWire {
        scanning,
        count,
        folder_count,
        last_scan,
    } = status;
    w.start("scanStatus");
    w.attr_bool("scanning", *scanning);
    w.attr_num("count", *count);
    w.attr_num("folderCount", *folder_count);
    w.attr_opt("lastScan", last_scan.as_deref());
    w.empty();
}
