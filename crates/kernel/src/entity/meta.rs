//! Extended provider metadata carried on an [`EntitySnapshot`](super::EntitySnapshot)
//! beyond the core fields every source reports.

/// Upper bound on genre or tag labels kept per entity.
pub const MAX_META_LABELS: usize = 32;

/// Loudness normalization values reported by a provider.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Loudness {
    /// ReplayGain-style track gain in decibels.
    pub replay_gain_db: Option<f64>,
    /// Track peak amplitude ratio (`1.0` is full scale).
    pub peak: Option<f64>,
    /// Integrated loudness in LUFS.
    pub lufs: Option<f64>,
}

impl Loudness {
    /// Whether no value is known.
    pub fn is_empty(&self) -> bool {
        self.replay_gain_db.is_none() && self.peak.is_none() && self.lufs.is_none()
    }
}

/// Preview-only playback state for the requesting account.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PreviewInfo {
    /// Only a truncated preview is streamable; `duration_ms` is then the preview length.
    pub is_preview: bool,
    /// Full track length in milliseconds when the provider reports it.
    pub full_duration_ms: Option<u64>,
}

/// One audio rendition a provider can deliver.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioFormat {
    /// Canonical codec label (for example `"aac"`, `"flac"`, `"opus"`).
    pub codec: String,
    /// Nominal bitrate in kbit/s.
    pub bitrate_kbps: Option<u32>,
    /// Sample rate in Hz.
    pub sample_rate_hz: Option<u32>,
    /// Bits per sample for PCM-derived codecs.
    pub bit_depth: Option<u8>,
    /// Whether the rendition is lossless.
    pub lossless: Option<bool>,
}

/// Provider metadata that is optional for every entity kind.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EntityMeta {
    /// Release date as `YYYY`, `YYYY-MM` or `YYYY-MM-DD`.
    pub release_date: Option<String>,
    /// Genre labels.
    pub genres: Vec<String>,
    /// Free-form tags.
    pub tags: Vec<String>,
    /// Tempo in beats per minute.
    pub bpm: Option<u32>,
    /// Musical key label (for example `"C#m"`).
    pub musical_key: Option<String>,
    /// MusicBrainz identifier.
    pub mbid: Option<String>,
    /// Record label.
    pub label: Option<String>,
    /// Universal product code of the release.
    pub upc: Option<String>,
    /// Release type (`"album"`, `"single"`, `"ep"`, `"compilation"`, ...).
    pub album_type: Option<String>,
    /// Number of tracks on an album or playlist.
    pub track_count: Option<u32>,
    /// Public provider page.
    pub permalink_url: Option<String>,
    /// Description, liner notes or artist biography.
    pub description: Option<String>,
    /// Upstream play counter.
    pub play_count: Option<u64>,
    /// Upstream like counter.
    pub like_count: Option<u64>,
    /// Loudness normalization values.
    pub loudness: Loudness,
    /// Preview-only state, when the provider reports it.
    pub preview: Option<PreviewInfo>,
    /// Renditions the provider can deliver.
    pub formats: Vec<AudioFormat>,
    /// Whether any lyrics exist upstream.
    pub has_lyrics: Option<bool>,
    /// Whether time-synced lyrics exist upstream.
    pub has_synced_lyrics: Option<bool>,
    /// Provider fields Timbre has no typed slot for, as a JSON object text.
    pub ext: Option<String>,
}

impl EntityMeta {
    /// Whether nothing beyond the defaults is known.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }
}
