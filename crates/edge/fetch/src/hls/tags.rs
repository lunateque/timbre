//! HLS tag-attribute, `#EXTINF`, `#EXT-X-BYTERANGE` and container helpers.

use super::HlsContainer;
use crate::failures::FetchFailure;
use crate::url::ParsedUrl;
use std::time::Duration;
use timbre_kernel::Fallible;
use timbre_kernel::media::ByteSpan;

/// Maximum single segment duration accepted (24 hours), preventing sum overflow.
const MAX_SEGMENT_SECS: u64 = 86_400;

pub(super) fn check_encryption_tag(attrs_raw: &str) -> Fallible {
    let attrs = parse_attr_list(attrs_raw)?;
    let method = attrs
        .iter()
        .find(|(k, _)| *k == "METHOD")
        .map_or("", |(_, v)| *v);
    if method == "NONE" {
        return Ok(());
    }
    let label = if method.is_empty() { "UNKNOWN" } else { method };
    Err(FetchFailure::DrmEncrypted {
        method: label.to_owned(),
    }
    .boxed())
}

pub(super) fn parse_map_tag(
    base: &ParsedUrl,
    attrs_raw: &str,
) -> Fallible<(String, Option<ByteSpan>)> {
    let attrs = parse_attr_list(attrs_raw)?;
    let Some((_, uri_raw)) = attrs.iter().find(|(k, _)| *k == "URI") else {
        return Err(playlist_invalid(
            "`#EXT-X-MAP` is missing required `URI` attribute",
        ));
    };
    if uri_raw.is_empty() {
        return Err(playlist_invalid("`#EXT-X-MAP` `URI` attribute is empty"));
    }
    let resolved = base.resolve(uri_raw)?;
    let byte_range = match attrs.iter().find(|(k, _)| *k == "BYTERANGE") {
        Some((_, br)) => Some(parse_byte_range(br, Some(0))?),
        None => None,
    };
    Ok((resolved.to_url_string(), byte_range))
}

pub(super) fn parse_byte_range(spec: &str, default_offset: Option<u64>) -> Fallible<ByteSpan> {
    let (len_str, offset) = if let Some((len_part, off_part)) = spec.split_once('@') {
        let off = off_part
            .parse::<u64>()
            .map_err(|_| playlist_invalid("invalid `#EXT-X-BYTERANGE` offset"))?;
        (len_part, off)
    } else {
        let Some(off) = default_offset else {
            return Err(playlist_invalid(
                "`#EXT-X-BYTERANGE` omitted offset without a preceding sub-range",
            ));
        };
        (spec, off)
    };
    let length = len_str
        .parse::<u64>()
        .map_err(|_| playlist_invalid("invalid `#EXT-X-BYTERANGE` length"))?;
    if length == 0 {
        return Err(playlist_invalid(
            "`#EXT-X-BYTERANGE` length must be positive",
        ));
    }
    let end = offset
        .checked_add(length - 1)
        .ok_or_else(|| playlist_invalid("`#EXT-X-BYTERANGE` end overflows u64"))?;
    ByteSpan::new(offset, end)
        .ok_or_else(|| playlist_invalid("`#EXT-X-BYTERANGE` bounds are invalid"))
}

pub(super) fn parse_extinf_duration(text: &str) -> Fallible<Duration> {
    if text.is_empty() {
        return Err(playlist_invalid("`#EXTINF` duration is empty"));
    }
    let (whole_str, frac_str) = match text.split_once('.') {
        Some((w, f)) => (w, Some(f)),
        None => (text, None),
    };
    if whole_str.is_empty() && frac_str.is_none_or(str::is_empty) {
        return Err(playlist_invalid("`#EXTINF` duration has no digits"));
    }
    if !whole_str.bytes().all(|b| b.is_ascii_digit()) {
        return Err(playlist_invalid(
            "`#EXTINF` duration contains non-digit characters",
        ));
    }
    let secs: u64 = if whole_str.is_empty() {
        0
    } else {
        whole_str
            .parse::<u64>()
            .map_err(|_| playlist_invalid("`#EXTINF` seconds value overflows"))?
    };
    if secs > MAX_SEGMENT_SECS {
        return Err(playlist_invalid(
            "`#EXTINF` duration exceeds maximum segment length",
        ));
    }
    let nanos: u32 = match frac_str {
        None | Some("") => 0,
        Some(frac) => {
            if !frac.bytes().all(|b| b.is_ascii_digit()) {
                return Err(playlist_invalid(
                    "`#EXTINF` fractional duration is not digits",
                ));
            }
            let mut acc: u32 = 0;
            let mut scale: u32 = 100_000_000;
            for byte in frac.bytes().take(9) {
                let digit = u32::from(byte - b'0');
                acc = acc.saturating_add(digit.saturating_mul(scale));
                scale /= 10;
            }
            acc
        }
    };
    Ok(Duration::new(secs, nanos))
}

fn parse_attr_list(input: &str) -> Fallible<Vec<(&str, &str)>> {
    let bytes = input.as_bytes();
    let mut pos: usize = 0;
    let mut out = Vec::new();
    while pos < bytes.len() {
        while bytes
            .get(pos)
            .is_some_and(|b| matches!(b, b' ' | b'\t' | b','))
        {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let key_start = pos;
        while bytes.get(pos).is_some_and(|b| *b != b'=' && *b != b',') {
            pos += 1;
        }
        let key = input.get(key_start..pos).unwrap_or("").trim();
        if key.is_empty() || bytes.get(pos) != Some(&b'=') {
            return Err(playlist_invalid("malformed HLS attribute list entry"));
        }
        pos += 1;
        let val = if bytes.get(pos) == Some(&b'"') {
            pos += 1;
            let val_start = pos;
            while bytes.get(pos).is_some_and(|b| *b != b'"') {
                pos += 1;
            }
            if bytes.get(pos) != Some(&b'"') {
                return Err(playlist_invalid(
                    "unterminated quoted string in HLS attribute list",
                ));
            }
            let slice = input.get(val_start..pos).unwrap_or("");
            pos += 1;
            slice
        } else {
            let val_start = pos;
            while bytes.get(pos).is_some_and(|b| *b != b',') {
                pos += 1;
            }
            input.get(val_start..pos).unwrap_or("").trim()
        };
        out.push((key, val));
    }
    Ok(out)
}

pub(super) fn detect_container(urls: &[ParsedUrl], has_init_map: bool) -> HlsContainer {
    let mut detected: Option<HlsContainer> = None;
    let mut saw_unrecognized = false;
    for url in urls {
        match (detected, url.path_extension().and_then(container_from_ext)) {
            (_, None) => saw_unrecognized = true,
            (None, Some(kind)) => detected = Some(kind),
            (Some(prev), Some(kind)) if prev != kind => return HlsContainer::Unknown,
            (Some(_), Some(_)) => {}
        }
    }
    match (detected, saw_unrecognized, has_init_map) {
        (Some(kind), false, _) => kind,
        (None | Some(HlsContainer::Fmp4), true, true) => HlsContainer::Fmp4,
        _ => HlsContainer::Unknown,
    }
}

fn container_from_ext(ext: &str) -> Option<HlsContainer> {
    if ext.eq_ignore_ascii_case("mp3") {
        Some(HlsContainer::Mp3)
    } else if ext.eq_ignore_ascii_case("aac") || ext.eq_ignore_ascii_case("adts") {
        Some(HlsContainer::Adts)
    } else if ext.eq_ignore_ascii_case("m4s")
        || ext.eq_ignore_ascii_case("mp4")
        || ext.eq_ignore_ascii_case("m4a")
        || ext.eq_ignore_ascii_case("cmfa")
    {
        Some(HlsContainer::Fmp4)
    } else if ext.eq_ignore_ascii_case("ts") || ext.eq_ignore_ascii_case("m2ts") {
        Some(HlsContainer::MpegTs)
    } else {
        None
    }
}

pub(super) fn playlist_invalid(reason: impl Into<String>) -> Box<dyn timbre_kernel::Failure> {
    FetchFailure::PlaylistInvalid {
        reason: reason.into(),
    }
    .boxed()
}
