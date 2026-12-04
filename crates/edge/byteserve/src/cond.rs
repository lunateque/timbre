//! RFC 9110 conditional-request evaluation (`If-None-Match`, `If-Modified-Since`,
//! `If-Range`) and strong `ETag` formatting.

use crate::date::parse_http_date;
use crate::range::trim_ows;
use std::time::{SystemTime, UNIX_EPOCH};
use timbre_kernel::media::AssetValidator;

const MAX_COND_BYTES: usize = 4096;

/// Format an opaque validator as a strong quoted HTTP `ETag`.
#[must_use]
pub fn format_strong_etag(validator: &AssetValidator) -> String {
    format!("\"{}\"", validator.as_str())
}

/// Whether the request carries at least one `If-None-Match` header.
#[must_use]
pub fn has_if_none_match(headers: &[(String, Vec<u8>)]) -> bool {
    headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("if-none-match"))
}

/// Evaluate `If-None-Match` using RFC 9110 weak comparison (`W/"x"` matches `"x"`)
/// against an unquoted opaque entity tag value.
///
/// Only a single `If-None-Match: *` header matches unconditionally; a wildcard
/// combined with other tags (such as `"wrong", *`) or across multiple headers
/// does not match.
#[must_use]
pub fn if_none_match_etag(headers: &[(String, Vec<u8>)], etag: &str) -> bool {
    let mut total = 0usize;
    let mut count = 0usize;
    let mut single_star = false;
    for (name, value) in headers {
        if !name.eq_ignore_ascii_case("if-none-match") {
            continue;
        }
        count += 1;
        total = total.saturating_add(value.len());
        if total > MAX_COND_BYTES {
            return false;
        }
        if count == 1 && trim_ows_bytes(value) == b"*" {
            single_star = true;
        }
    }
    if count == 1 && single_star {
        return true;
    }
    let expected = etag.as_bytes();
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("if-none-match") && matches_etag_list(value, expected) {
            return true;
        }
    }
    false
}

/// Evaluate `If-None-Match` using RFC 9110 weak comparison (`W/"x"` matches `"x"`).
#[must_use]
pub fn if_none_match(headers: &[(String, Vec<u8>)], validator: &AssetValidator) -> bool {
    if_none_match_etag(headers, validator.as_str())
}

/// Evaluate `If-Modified-Since` (caller checks `If-None-Match` is absent first).
/// Returns `true` when the representation is not modified since the header date.
#[must_use]
pub fn if_modified_since(headers: &[(String, Vec<u8>)], modified: SystemTime) -> bool {
    let mut found: Option<&[u8]> = None;
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("if-modified-since") {
            if found.is_some() {
                return false;
            }
            found = Some(value.as_slice());
        }
    }
    let Some(raw) = found else {
        return false;
    };
    let Some(ims_secs) = parse_http_date(raw) else {
        return false;
    };
    let mod_secs = modified
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
        .min(crate::date::MAX_IMF_SECS);
    mod_secs <= ims_secs
}

/// Whether `If-Range` permits a `206 Partial Content` answer.
///
/// Only a single strong `ETag` matching `validator` permits partial delivery.
/// Any HTTP-date `If-Range` returns `false` (serve full 200) because HTTP dates
/// have 1-second resolution and can splice two writes within the same second.
#[must_use]
pub fn if_range_allows_partial(headers: &[(String, Vec<u8>)], validator: &AssetValidator) -> bool {
    let mut found: Option<&[u8]> = None;
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("if-range") {
            if found.is_some() {
                return false;
            }
            found = Some(value.as_slice());
        }
    }
    let Some(raw) = found else {
        return true;
    };
    if raw.len() > MAX_COND_BYTES {
        return false;
    }
    let Ok(text) = std::str::from_utf8(raw) else {
        return false;
    };
    let trimmed = trim_ows(text);
    // Reject weak tags (`W/"..."`), dates, and anything not a single quoted strong tag.
    let Some(inner) = trimmed.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
        return false;
    };
    inner == validator.as_str()
}

/// Weak entity-tag list matcher over one header value.
pub(crate) fn matches_etag_list(raw: &[u8], expected_token: &[u8]) -> bool {
    let bytes = trim_ows_bytes(raw);
    let mut i = 0usize;
    while i < bytes.len() {
        while bytes
            .get(i)
            .is_some_and(|&b| b == b' ' || b == b'\t' || b == b',')
        {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        // Optional weak prefix `W/`.
        if bytes.get(i..i + 2) == Some(b"W/") {
            i += 2;
        }
        if bytes.get(i) != Some(&b'"') {
            while bytes.get(i).is_some_and(|&b| b != b',') {
                i += 1;
            }
            continue;
        }
        i += 1;
        let start = i;
        while bytes.get(i).is_some_and(|&b| b != b'"') {
            i += 1;
        }
        if bytes.get(i) != Some(&b'"') {
            return false;
        }
        let end = i;
        i += 1;
        while bytes.get(i).is_some_and(|&b| b == b' ' || b == b'\t') {
            i += 1;
        }
        if i < bytes.len() && bytes.get(i) != Some(&b',') {
            while bytes.get(i).is_some_and(|&b| b != b',') {
                i += 1;
            }
            continue;
        }
        if bytes.get(start..end) == Some(expected_token) {
            return true;
        }
    }
    false
}

fn trim_ows_bytes(mut bytes: &[u8]) -> &[u8] {
    while let Some((&first, rest)) = bytes.split_first() {
        if first == b' ' || first == b'\t' {
            bytes = rest;
        } else {
            break;
        }
    }
    while let Some((&last, rest)) = bytes.split_last() {
        if last == b' ' || last == b'\t' {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::if_none_match_etag;

    fn hdrs(pairs: &[(&str, &str)]) -> Vec<(String, Vec<u8>)> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.as_bytes().to_vec()))
            .collect()
    }

    #[test]
    fn if_none_match_etag_requires_standalone_wildcard_and_caps_total_bytes() {
        assert!(if_none_match_etag(&hdrs(&[("If-None-Match", "*")]), "abc"));
        assert!(if_none_match_etag(
            &hdrs(&[("If-None-Match", " \t * \t ")]),
            "abc"
        ));
        assert!(!if_none_match_etag(
            &hdrs(&[("If-None-Match", r#""wrong", *"#)]),
            "abc"
        ));
        assert!(!if_none_match_etag(
            &hdrs(&[("If-None-Match", "*"), ("If-None-Match", r#""wrong""#)]),
            "abc"
        ));
        assert!(if_none_match_etag(
            &hdrs(&[
                ("If-None-Match", r#""wrong""#),
                ("If-None-Match", r#"W/"abc""#)
            ]),
            "abc"
        ));
        let huge = format!("\"{}\", \"abc\"", "x".repeat(4100));
        assert!(!if_none_match_etag(
            &hdrs(&[("If-None-Match", &huge)]),
            "abc"
        ));
    }
}
