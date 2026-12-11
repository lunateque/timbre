//! `[subsonic]` configuration settings.

use crate::failures::SubsonicFailure;
use timbre_edge_config::{Config, serde};
use timbre_kernel::directory::{StreamFormat, StreamProfile};
use timbre_kernel::{Ctx, Fallible};

/// The largest image the library decodes, so a larger cover-art cap could
/// never be served.
const COVER_ART_SIZE: std::ops::RangeInclusive<u32> = 1..=8192;
const DEFAULT_COVER_ART_SIZE: u32 = 2048;

/// Runtime settings under `[subsonic]`, validated.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Settings {
    /// When `false` (default), `getNowPlaying` returns only the caller's own
    /// active playback. When `true`, all users see everyone's active playback.
    pub(crate) share_now_playing: bool,
    /// When `true`, append ` (<version>)` to album titles for clients that
    /// ignore the separate OpenSubsonic `version` field.
    pub(crate) append_album_version: bool,
    /// The longest edge `getCoverArt` serves; a larger `size` is clamped.
    pub(crate) max_cover_art_size: u32,
    /// What `stream` falls back to after the client and its device.
    pub(crate) default_stream: StreamProfile,
    /// Whether remote provider tracks show up at all, and whether `search3`
    /// searches the providers live.
    pub(crate) remote: Remote,
}

/// How far `/rest` reaches beyond the local library.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum Remote {
    /// Local catalog ids only.
    #[default]
    Off,
    /// Remote `<provider>~<native>` ids are accepted and stored remote
    /// entities are listed next to the library.
    Stored,
    /// As `Stored`, and a non-empty `search3` query also searches the
    /// caller's providers.
    Live,
}

impl Remote {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Stored => "stored",
            Self::Live => "live",
        }
    }
}

#[derive(Debug, serde::Deserialize)]
#[serde(crate = "timbre_edge_config::serde", default, deny_unknown_fields)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "one field per `[subsonic]` key, as the file spells them"
)]
struct Section {
    share_now_playing: bool,
    append_album_version: bool,
    max_cover_art_size: u32,
    default_max_bitrate: Option<u32>,
    default_format: Option<String>,
    federated: bool,
    live_search: bool,
}

impl Default for Section {
    fn default() -> Self {
        Self {
            share_now_playing: false,
            append_album_version: false,
            max_cover_art_size: DEFAULT_COVER_ART_SIZE,
            default_max_bitrate: None,
            default_format: None,
            federated: false,
            live_search: false,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            share_now_playing: false,
            append_album_version: false,
            max_cover_art_size: DEFAULT_COVER_ART_SIZE,
            default_stream: StreamProfile::default(),
            remote: Remote::Off,
        }
    }
}

impl Settings {
    pub(crate) fn load(ctx: &Ctx) -> Fallible<Self> {
        let Some(config) = ctx.resource::<Config>() else {
            return Ok(Self::default());
        };
        Self::validate(&config.section("subsonic")?)
    }

    fn validate(section: &Section) -> Fallible<Self> {
        let invalid = |message| SubsonicFailure::InvalidConfig(message).boxed();
        if !COVER_ART_SIZE.contains(&section.max_cover_art_size) {
            return Err(invalid(
                "`[subsonic].max_cover_art_size` must be 1 to 8192.",
            ));
        }
        if section
            .default_max_bitrate
            .is_some_and(|kbps| !StreamProfile::BITRATE_KBPS.contains(&kbps))
        {
            return Err(invalid(
                "`[subsonic].default_max_bitrate` must be 6 to 1411.",
            ));
        }
        if section.live_search && !section.federated {
            return Err(invalid(
                "`[subsonic].live_search` needs `[subsonic].federated = true`.",
            ));
        }
        let format = match section.default_format.as_deref() {
            Some(label) => Some(StreamFormat::parse(label).ok_or_else(|| {
                invalid("`[subsonic].default_format` must be opus, mp3, aac or raw.")
            })?),
            None => None,
        };
        Ok(Self {
            share_now_playing: section.share_now_playing,
            append_album_version: section.append_album_version,
            max_cover_art_size: section.max_cover_art_size,
            default_stream: StreamProfile {
                max_bitrate_kbps: section.default_max_bitrate,
                format,
            },
            remote: match (section.federated, section.live_search) {
                (false, _) => Remote::Off,
                (true, false) => Remote::Stored,
                (true, true) => Remote::Live,
            },
        })
    }
}
