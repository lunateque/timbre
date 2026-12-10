//! Fuzzing entry points for HLS media-playlist parsing, URL parsing/resolution
//! and IP SSRF classification.

use crate::hls::{
    HlsParseOptions, HlsPlaylist, parse_media_playlist, parse_media_playlist_with_options,
};
use crate::url::ParsedUrl;
use std::net::IpAddr;
use timbre_kernel::Fallible;

/// Parse an untrusted HLS VOD media playlist against `manifest_url`.
///
/// # Errors
/// Returns `fetch.*` errors on invalid, master, live or encrypted playlists.
pub fn hls_parse(manifest_url: &str, body: &str) -> Fallible<HlsPlaylist> {
    parse_media_playlist(manifest_url, body)
}

/// Parse an untrusted HLS media playlist with `allow_live: true`.
///
/// # Errors
/// Returns `fetch.*` errors on invalid, master or encrypted playlists.
pub fn hls_parse_allow_live(manifest_url: &str, body: &str) -> Fallible<HlsPlaylist> {
    parse_media_playlist_with_options(manifest_url, body, HlsParseOptions { allow_live: true })
}

/// Parse an untrusted absolute URL and return its canonical serialization.
///
/// # Errors
/// Returns `fetch.invalid_url` or `fetch.scheme_forbidden` on malformed URLs.
pub fn parse_url(input: &str) -> Fallible<String> {
    ParsedUrl::parse(input).map(|u| u.to_url_string())
}

/// Resolve an untrusted URI reference against `base` and return the canonical URL.
///
/// # Errors
/// Returns `fetch.invalid_url` or `fetch.scheme_forbidden` if either input is invalid.
pub fn resolve_url(base: &str, reference: &str) -> Fallible<String> {
    ParsedUrl::parse(base)?
        .resolve(reference)
        .map(|u| u.to_url_string())
}

/// Return whether `ip` is rejected by the SSRF classifier.
pub fn is_forbidden_ip(ip: IpAddr) -> bool {
    crate::guard::is_forbidden_ip(ip)
}
