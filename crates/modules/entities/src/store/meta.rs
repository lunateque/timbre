//! JSON column form of [`EntityMeta`] (`entities_item.meta_json`).

use timbre_edge_config::serde;
use timbre_edge_sqlite::json;
use timbre_kernel::Fallible;
use timbre_kernel::entity::{AudioFormat, EntityMeta, Loudness, PreviewInfo};

#[derive(Default, serde::Serialize, serde::Deserialize)]
#[serde(crate = "timbre_edge_config::serde", default)]
struct StoredMeta {
    #[serde(skip_serializing_if = "Option::is_none")]
    release_date: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    genres: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    bpm: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    musical_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mbid: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    upc: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    album_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    track_count: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    permalink_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    play_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    like_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    replay_gain_db: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    peak: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lufs: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    preview: Option<StoredPreview>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    formats: Vec<StoredFormat>,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_lyrics: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    has_synced_lyrics: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ext: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(crate = "timbre_edge_config::serde")]
struct StoredPreview {
    is_preview: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    full_duration_ms: Option<u64>,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(crate = "timbre_edge_config::serde")]
struct StoredFormat {
    codec: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bitrate_kbps: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sample_rate_hz: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bit_depth: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    lossless: Option<bool>,
}

/// Encode `meta` for the `meta_json` column; `None` when nothing is known.
pub(crate) fn encode(meta: &EntityMeta) -> Fallible<Option<String>> {
    if meta.is_empty() {
        return Ok(None);
    }
    let m = meta.clone();
    let stored = StoredMeta {
        release_date: m.release_date,
        genres: m.genres,
        tags: m.tags,
        bpm: m.bpm,
        musical_key: m.musical_key,
        mbid: m.mbid,
        label: m.label,
        upc: m.upc,
        album_type: m.album_type,
        track_count: m.track_count,
        permalink_url: m.permalink_url,
        description: m.description,
        play_count: m.play_count,
        like_count: m.like_count,
        replay_gain_db: m.loudness.replay_gain_db,
        peak: m.loudness.peak,
        lufs: m.loudness.lufs,
        preview: m.preview.map(|p| StoredPreview {
            is_preview: p.is_preview,
            full_duration_ms: p.full_duration_ms,
        }),
        formats: m
            .formats
            .into_iter()
            .map(|f| StoredFormat {
                codec: f.codec,
                bitrate_kbps: f.bitrate_kbps,
                sample_rate_hz: f.sample_rate_hz,
                bit_depth: f.bit_depth,
                lossless: f.lossless,
            })
            .collect(),
        has_lyrics: m.has_lyrics,
        has_synced_lyrics: m.has_synced_lyrics,
        ext: m.ext,
    };
    json::encode(&stored).map(Some)
}

/// Decode a `meta_json` column; rows written before the column existed are `NULL`.
pub(crate) fn decode(raw: Option<&str>) -> Fallible<EntityMeta> {
    let Some(raw) = raw else {
        return Ok(EntityMeta::default());
    };
    let s: StoredMeta = json::decode(raw)?;
    Ok(EntityMeta {
        release_date: s.release_date,
        genres: s.genres,
        tags: s.tags,
        bpm: s.bpm,
        musical_key: s.musical_key,
        mbid: s.mbid,
        label: s.label,
        upc: s.upc,
        album_type: s.album_type,
        track_count: s.track_count,
        permalink_url: s.permalink_url,
        description: s.description,
        play_count: s.play_count,
        like_count: s.like_count,
        loudness: Loudness {
            replay_gain_db: s.replay_gain_db,
            peak: s.peak,
            lufs: s.lufs,
        },
        preview: s.preview.map(|p| PreviewInfo {
            is_preview: p.is_preview,
            full_duration_ms: p.full_duration_ms,
        }),
        formats: s
            .formats
            .into_iter()
            .map(|f| AudioFormat {
                codec: f.codec,
                bitrate_kbps: f.bitrate_kbps,
                sample_rate_hz: f.sample_rate_hz,
                bit_depth: f.bit_depth,
                lossless: f.lossless,
            })
            .collect(),
        has_lyrics: s.has_lyrics,
        has_synced_lyrics: s.has_synced_lyrics,
        ext: s.ext,
    })
}
