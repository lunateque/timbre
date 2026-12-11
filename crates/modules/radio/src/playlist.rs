//! PLS and M3U station playlists: deciding whether an upstream response is a
//! playlist, and picking the stream it points to.

/// Largest playlist body read from an upstream.
pub(crate) const MAX_PLAYLIST_BYTES: usize = 64 * 1024;

/// Most entries considered in one playlist.
const MAX_ENTRIES: usize = 256;

/// What a playlist body holds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Parsed {
    /// Absolute `http(s)` stream URLs in playlist order.
    Streams(Vec<String>),
    /// An HLS playlist; the shared upstream only relays continuous streams.
    Hls,
}

/// Whether a response with this `Content-Type` and URL path is a playlist
/// to resolve, not audio to relay.
pub(crate) fn is_playlist(content_type: Option<&str>, path: &str) -> bool {
    let essence = content_type
        .and_then(|value| value.split(';').next())
        .map_or_else(String::new, |value| value.trim().to_ascii_lowercase());
    match essence.as_str() {
        "audio/x-scpls" | "application/pls+xml" => true,
        // Every M3U type, vendor trees included, ends in `mpegurl`.
        other if other.ends_with("mpegurl") => true,
        other
            if other.starts_with("audio/")
                || other.starts_with("video/")
                || other == "application/ogg" =>
        {
            false
        }
        other => other.starts_with("text/") || has_playlist_extension(path),
    }
}

fn has_playlist_extension(path: &str) -> bool {
    let path = path.split(['?', '#']).next().unwrap_or_default();
    let name = path.rsplit('/').next().unwrap_or_default();
    let Some((_, extension)) = name.rsplit_once('.') else {
        return false;
    };
    ["pls", "m3u", "m3u8"]
        .iter()
        .any(|known| extension.eq_ignore_ascii_case(known))
}

/// Parse a PLS or M3U body. Lines are read as lossy UTF-8; entries that are
/// not absolute `http://` or `https://` URLs are skipped.
pub(crate) fn parse(body: &[u8]) -> Parsed {
    let body = body.get(..MAX_PLAYLIST_BYTES).unwrap_or(body);
    let text = String::from_utf8_lossy(body);
    let text = text.trim_start_matches('\u{feff}');
    let lines = text.lines().map(str::trim).filter(|line| !line.is_empty());
    let first = lines.clone().next().unwrap_or_default();
    if first.eq_ignore_ascii_case("[playlist]") || looks_like_pls(lines.clone()) {
        return Parsed::Streams(pls_entries(lines));
    }
    let mut streams = Vec::new();
    for line in lines {
        if let Some(tag) = line.strip_prefix('#') {
            if tag
                .get(..6)
                .is_some_and(|t| t.eq_ignore_ascii_case("EXT-X-"))
            {
                return Parsed::Hls;
            }
            continue;
        }
        if streams.len() < MAX_ENTRIES && is_stream_url(line) {
            streams.push(line.to_owned());
        }
    }
    Parsed::Streams(streams)
}

fn looks_like_pls<'a>(mut lines: impl Iterator<Item = &'a str>) -> bool {
    lines.any(|line| pls_file_entry(line).is_some())
}

/// `FileN=<url>` with its index.
fn pls_file_entry(line: &str) -> Option<(u32, &str)> {
    let (key, value) = line.split_once('=')?;
    let key = key.trim();
    let index = key
        .get(..4)
        .filter(|prefix| prefix.eq_ignore_ascii_case("file"))
        .and_then(|_| key.get(4..))?;
    if index.is_empty() || !index.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((index.parse().ok()?, value.trim()))
}

fn pls_entries<'a>(lines: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut entries: Vec<(u32, &str)> = lines
        .filter_map(pls_file_entry)
        .filter(|(_, url)| is_stream_url(url))
        .take(MAX_ENTRIES)
        .collect();
    entries.sort_by_key(|(index, _)| *index);
    entries.into_iter().map(|(_, url)| url.to_owned()).collect()
}

/// An absolute `http://` or `https://` URL with a host and no whitespace or
/// control characters.
pub(crate) fn is_stream_url(text: &str) -> bool {
    let has_prefix = |prefix: &str| {
        text.get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    let rest = if has_prefix("https://") {
        text.get(8..)
    } else if has_prefix("http://") {
        text.get(7..)
    } else {
        None
    };
    rest.is_some_and(|rest| {
        let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
        !host.is_empty()
            && !host.starts_with(':')
            && text.chars().all(|c| !c.is_whitespace() && !c.is_control())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn streams(body: &str) -> Vec<String> {
        match parse(body.as_bytes()) {
            Parsed::Streams(list) => list,
            Parsed::Hls => panic!("unexpected HLS"),
        }
    }

    #[test]
    fn pls_entries_follow_their_index() {
        let body = "[playlist]\r\nNumberOfEntries=3\r\nFile2=http://b.example:8000/live\r\nTitle2=B\r\nfile1=https://a.example/stream\r\nFile3=relative/path\r\nVersion=2\r\n";
        assert_eq!(
            streams(body),
            ["https://a.example/stream", "http://b.example:8000/live"]
        );
    }

    #[test]
    fn pls_without_header_is_recognized() {
        assert_eq!(
            streams("\u{feff}File1=http://a.example/x\n"),
            ["http://a.example/x"]
        );
    }

    #[test]
    fn extended_m3u_skips_comments_and_local_paths() {
        let body = "#EXTM3U\n#EXTINF:-1,Station\nC:\\music\\a.mp3\n/var/a.mp3\nhttp://a.example/live\n\nhttps://b.example/live\n";
        assert_eq!(
            streams(body),
            ["http://a.example/live", "https://b.example/live"]
        );
    }

    #[test]
    fn hls_master_and_media_playlists_are_flagged() {
        let master = "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=128000\nhttp://a.example/low.m3u8\n";
        assert_eq!(parse(master.as_bytes()), Parsed::Hls);
        let media = "#EXTM3U\n#EXT-X-TARGETDURATION:10\n#EXTINF:10,\nhttp://a.example/1.aac\n";
        assert_eq!(parse(media.as_bytes()), Parsed::Hls);
    }

    #[test]
    fn junk_yields_no_streams() {
        assert_eq!(
            streams("<html><body>not a playlist</body></html>"),
            Vec::<String>::new()
        );
        assert_eq!(parse(&[0xff, 0xfe, 0x00]), Parsed::Streams(Vec::new()));
    }

    #[test]
    fn stream_url_shape() {
        assert!(is_stream_url("HTTP://a.example"));
        assert!(is_stream_url("https://a.example:8443/x?y=1"));
        assert!(!is_stream_url("ftp://a.example/x"));
        assert!(!is_stream_url("http://"));
        assert!(!is_stream_url("http://:80/x"));
        assert!(!is_stream_url("http://a.example/a b"));
    }

    #[test]
    fn playlist_detection_by_type_and_extension() {
        assert!(is_playlist(Some("audio/x-scpls"), "/listen"));
        assert!(is_playlist(Some("Audio/X-MpegURL; charset=utf-8"), "/x"));
        assert!(is_playlist(Some("application/vnd.example.mpegurl"), "/x"));
        assert!(is_playlist(None, "/station.PLS"));
        assert!(is_playlist(
            Some("application/octet-stream"),
            "/a.m3u?sid=1"
        ));
        assert!(is_playlist(Some("text/plain"), "/listen"));
        assert!(!is_playlist(Some("audio/mpeg"), "/stream.m3u"));
        assert!(!is_playlist(Some("application/ogg"), "/x.pls"));
        assert!(!is_playlist(None, "/stream"));
    }
}
