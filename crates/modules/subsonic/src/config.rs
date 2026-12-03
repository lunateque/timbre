//! `[subsonic]` configuration settings.

use timbre_edge_config::{Config, serde};
use timbre_kernel::{Ctx, Fallible};

/// Runtime settings under `[subsonic]`.
#[derive(Clone, Copy, Debug, Default, serde::Deserialize)]
#[serde(crate = "timbre_edge_config::serde", default, deny_unknown_fields)]
pub(crate) struct Settings {
    /// When `false` (default), `getNowPlaying` returns only the caller's own
    /// active playback. When `true`, all users see everyone's active playback.
    pub(crate) share_now_playing: bool,
    /// When `true`, append ` (<version>)` to album titles for clients that
    /// ignore the separate OpenSubsonic `version` field.
    pub(crate) append_album_version: bool,
}

impl Settings {
    pub(crate) fn load(ctx: &Ctx) -> Fallible<Self> {
        let Some(config) = ctx.resource::<Config>() else {
            return Ok(Self::default());
        };
        config.section("subsonic")
    }
}
