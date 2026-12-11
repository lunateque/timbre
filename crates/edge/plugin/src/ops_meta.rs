//! Lenient extraction of extended item metadata from the keys `WireItem` does
//! not type. A field with an unexpected JSON type is kept in `ext` instead of
//! failing the whole item, so one sloppy plugin field never hides a track.

use serde_json::{Map, Value};
use timbre_kernel::entity::{AudioFormat, EntityMeta, Loudness, MAX_META_LABELS, PreviewInfo};

const MAX_TEXT_BYTES: usize = 16 * 1024;
const MAX_FORMATS: usize = 16;
const MAX_EXT_BYTES: usize = 32 * 1024;

/// Metadata read from an item plus the names of keys the protocol does not define.
pub(crate) struct ExtractedMeta {
    pub(crate) meta: EntityMeta,
    /// Optional per-item `archivable` flag; anything but `true` reads as `false`.
    pub(crate) archivable: bool,
    pub(crate) unknown: Vec<String>,
}

/// Split `rest` (every key `WireItem` left untyped) into typed metadata and
/// an `ext` object holding the plugin's own `ext` plus anything unrecognized.
pub(crate) fn extract(mut rest: Map<String, Value>) -> ExtractedMeta {
    let mut ext = match rest.remove("ext") {
        Some(Value::Object(map)) => map,
        Some(other) => Map::from_iter([("ext".to_owned(), other)]),
        None => Map::new(),
    };
    let archivable = take_bool(&mut rest, &mut ext, "archivable").unwrap_or(false);
    let mut meta = EntityMeta {
        release_date: take_text(&mut rest, &mut ext, "release_date"),
        genres: take_labels(&mut rest, &mut ext, "genres"),
        tags: take_labels(&mut rest, &mut ext, "tags"),
        bpm: take_u64(&mut rest, &mut ext, "bpm").and_then(|v| u32::try_from(v).ok()),
        musical_key: take_text(&mut rest, &mut ext, "musical_key"),
        mbid: take_text(&mut rest, &mut ext, "mbid"),
        label: take_text(&mut rest, &mut ext, "label"),
        upc: take_text(&mut rest, &mut ext, "upc"),
        album_type: take_text(&mut rest, &mut ext, "album_type"),
        track_count: take_u64(&mut rest, &mut ext, "track_count")
            .and_then(|v| u32::try_from(v).ok()),
        permalink_url: take_text(&mut rest, &mut ext, "permalink_url"),
        description: take_text(&mut rest, &mut ext, "description"),
        play_count: take_u64(&mut rest, &mut ext, "play_count"),
        like_count: take_u64(&mut rest, &mut ext, "like_count"),
        loudness: take_loudness(&mut rest, &mut ext),
        preview: take_preview(&mut rest, &mut ext),
        formats: take_formats(&mut rest, &mut ext),
        has_lyrics: take_bool(&mut rest, &mut ext, "has_lyrics"),
        has_synced_lyrics: take_bool(&mut rest, &mut ext, "has_synced_lyrics"),
        ext: None,
    };
    let unknown: Vec<String> = rest.keys().cloned().collect();
    ext.extend(rest);
    if !ext.is_empty()
        && let Ok(text) = serde_json::to_string(&Value::Object(ext))
        && text.len() <= MAX_EXT_BYTES
    {
        meta.ext = Some(text);
    }
    ExtractedMeta {
        meta,
        archivable,
        unknown,
    }
}

fn misfit(ext: &mut Map<String, Value>, key: &str, value: Value) {
    if !value.is_null() {
        ext.insert(key.to_owned(), value);
    }
}

fn take_text(
    rest: &mut Map<String, Value>,
    ext: &mut Map<String, Value>,
    key: &str,
) -> Option<String> {
    match rest.remove(key)? {
        Value::String(s) if !s.trim().is_empty() && s.len() <= MAX_TEXT_BYTES => Some(s),
        Value::String(s) if s.trim().is_empty() => None,
        other => {
            misfit(ext, key, other);
            None
        }
    }
}

fn take_bool(
    rest: &mut Map<String, Value>,
    ext: &mut Map<String, Value>,
    key: &str,
) -> Option<bool> {
    match rest.remove(key)? {
        Value::Bool(b) => Some(b),
        other => {
            misfit(ext, key, other);
            None
        }
    }
}

fn take_u64(rest: &mut Map<String, Value>, ext: &mut Map<String, Value>, key: &str) -> Option<u64> {
    let value = rest.remove(key)?;
    let parsed = whole_number(&value);
    if parsed.is_none() {
        misfit(ext, key, value);
    }
    parsed
}

/// Accept integers and floats with no fractional part (`120.0` BPM).
fn whole_number(value: &Value) -> Option<u64> {
    let number = value.as_number()?;
    number.as_u64().or_else(|| {
        let f = number.as_f64()?;
        (f >= 0.0 && f.fract() == 0.0)
            .then(|| format!("{f:.0}").parse().ok())
            .flatten()
    })
}

fn take_labels(
    rest: &mut Map<String, Value>,
    ext: &mut Map<String, Value>,
    key: &str,
) -> Vec<String> {
    match rest.remove(key) {
        Some(Value::Array(items)) => items
            .into_iter()
            .filter_map(|v| match v {
                Value::String(s) if !s.trim().is_empty() && s.len() <= 256 => Some(s),
                _ => None,
            })
            .take(MAX_META_LABELS)
            .collect(),
        Some(Value::String(s)) if !s.trim().is_empty() => vec![s],
        Some(other) => {
            misfit(ext, key, other);
            Vec::new()
        }
        None => Vec::new(),
    }
}

fn take_loudness(rest: &mut Map<String, Value>, ext: &mut Map<String, Value>) -> Loudness {
    match rest.remove("loudness") {
        Some(Value::Object(map)) => Loudness {
            replay_gain_db: map.get("replay_gain_db").and_then(Value::as_f64),
            peak: map.get("peak").and_then(Value::as_f64),
            lufs: map.get("lufs").and_then(Value::as_f64),
        },
        Some(other) => {
            misfit(ext, "loudness", other);
            Loudness::default()
        }
        None => Loudness::default(),
    }
}

fn take_preview(
    rest: &mut Map<String, Value>,
    ext: &mut Map<String, Value>,
) -> Option<PreviewInfo> {
    match rest.remove("preview")? {
        Value::Object(map) => Some(PreviewInfo {
            is_preview: map
                .get("is_preview")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            full_duration_ms: map.get("full_duration_ms").and_then(whole_number),
        }),
        Value::Bool(is_preview) => Some(PreviewInfo {
            is_preview,
            full_duration_ms: None,
        }),
        other => {
            misfit(ext, "preview", other);
            None
        }
    }
}

fn take_formats(rest: &mut Map<String, Value>, ext: &mut Map<String, Value>) -> Vec<AudioFormat> {
    let Some(value) = rest.remove("formats") else {
        return Vec::new();
    };
    let Value::Array(items) = value else {
        misfit(ext, "formats", value);
        return Vec::new();
    };
    items
        .iter()
        .filter_map(|v| {
            let map = v.as_object()?;
            let codec = map.get("codec")?.as_str()?.trim();
            if codec.is_empty() {
                return None;
            }
            Some(AudioFormat {
                codec: codec.to_ascii_lowercase(),
                bitrate_kbps: small(map.get("bitrate_kbps")),
                sample_rate_hz: small(map.get("sample_rate_hz")),
                bit_depth: map
                    .get("bit_depth")
                    .and_then(whole_number)
                    .and_then(|v| u8::try_from(v).ok()),
                lossless: map.get("lossless").and_then(Value::as_bool),
            })
        })
        .take(MAX_FORMATS)
        .collect()
}

fn small(value: Option<&Value>) -> Option<u32> {
    value
        .and_then(whole_number)
        .and_then(|v| u32::try_from(v).ok())
}
