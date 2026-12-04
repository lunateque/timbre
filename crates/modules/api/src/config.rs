//! Optional `[api]` configuration settings.

use crate::failures::ApiFailure;
use timbre_edge_config::{Config, serde};
use timbre_kernel::directory::{StreamFormat, StreamProfile};
use timbre_kernel::{Ctx, Fallible};

/// Largest thumbnail long-edge accepted; matches `library` image decode bounds.
const COVER_ART_SIZE: std::ops::RangeInclusive<u32> = 1..=8192;
const DEFAULT_COVER_ART_SIZE: u32 = 2048;

/// Validated runtime settings under `[api]`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Settings {
    /// Maximum long-edge dimension served by `GET /api/v1/artwork/{id}`.
    pub(crate) max_cover_art_size: u32,
    /// Server-wide stream profile fallback after request parameters and device profile.
    pub(crate) default_stream: StreamProfile,
}

#[derive(Debug, serde::Deserialize)]
#[serde(crate = "timbre_edge_config::serde", default, deny_unknown_fields)]
struct Section {
    max_cover_art_size: u32,
    default_max_bitrate: Option<u32>,
    default_format: Option<String>,
}

impl Default for Section {
    fn default() -> Self {
        Self {
            max_cover_art_size: DEFAULT_COVER_ART_SIZE,
            default_max_bitrate: None,
            default_format: None,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_cover_art_size: DEFAULT_COVER_ART_SIZE,
            default_stream: StreamProfile::default(),
        }
    }
}

impl Settings {
    pub(crate) fn load(ctx: &Ctx) -> Fallible<Self> {
        let Some(config) = ctx.resource::<Config>() else {
            return Ok(Self::default());
        };
        Self::validate(&config.section("api")?)
    }

    fn validate(section: &Section) -> Fallible<Self> {
        let invalid = |msg| ApiFailure::InvalidConfig(msg).boxed();
        if !COVER_ART_SIZE.contains(&section.max_cover_art_size) {
            return Err(invalid("`[api].max_cover_art_size` must be 1 to 8192."));
        }
        if section
            .default_max_bitrate
            .is_some_and(|kbps| !StreamProfile::BITRATE_KBPS.contains(&kbps))
        {
            return Err(invalid("`[api].default_max_bitrate` must be 6 to 1411."));
        }
        let format =
            match section.default_format.as_deref() {
                Some(label) => Some(StreamFormat::parse(label).ok_or_else(|| {
                    invalid("`[api].default_format` must be opus, mp3, aac or raw.")
                })?),
                None => None,
            };
        Ok(Self {
            max_cover_art_size: section.max_cover_art_size,
            default_stream: StreamProfile {
                max_bitrate_kbps: section.default_max_bitrate,
                format,
            },
        })
    }
}
