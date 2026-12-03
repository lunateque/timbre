//! Configuration for the `[subsonic_legacy]` section.

use crate::failures::LegacyFailure;
use std::path::PathBuf;
use std::sync::Arc;
use timbre_edge_config::{Config, ServerSection, serde};
use timbre_edge_sqlite::SharedDatabase;
use timbre_kernel::{Ctx, Fallible};

/// Default key file name inside `[server].data_dir`.
pub(crate) const DEFAULT_KEY_FILENAME: &str = "subsonic_legacy.key";

#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(crate = "timbre_edge_config::serde", default, deny_unknown_fields)]
struct RawSection {
    key_file: Option<String>,
}

/// Optional display flag read from `[subsonic]` so legacy album endpoints
/// follow the same title convention when both modules share a config file.
#[derive(Clone, Copy, Debug, Default, serde::Deserialize)]
#[serde(crate = "timbre_edge_config::serde", default)]
struct SubsonicDisplaySection {
    append_album_version: bool,
}

/// Resolved runtime settings for `subsonic_legacy`.
#[derive(Clone, Debug)]
pub(crate) struct Settings {
    pub(crate) key_file: PathBuf,
    pub(crate) append_album_version: bool,
}

impl Settings {
    /// Load and validate `[subsonic_legacy]` from `ctx`.
    ///
    /// When `Config` is absent (for example in minimal unit tests), the key
    /// defaults to a sibling of the shared database file when available, or
    /// `<default data_dir>/subsonic_legacy.key` otherwise.
    pub(crate) fn load(ctx: &Ctx) -> Fallible<Self> {
        let Some(config) = ctx.resource::<Config>() else {
            let key_file = ctx
                .resource::<SharedDatabase>()
                .and_then(|shared| {
                    shared
                        .path()
                        .parent()
                        .filter(|parent| !parent.as_os_str().is_empty())
                        .map(|parent| parent.join(DEFAULT_KEY_FILENAME))
                })
                .unwrap_or_else(|| {
                    PathBuf::from(ServerSection::default().data_dir).join(DEFAULT_KEY_FILENAME)
                });
            return Ok(Self {
                key_file,
                append_album_version: false,
            });
        };

        let raw: RawSection = config.section("subsonic_legacy")?;
        let key_file = if let Some(path) = raw.key_file {
            if path.trim().is_empty() {
                return Err(LegacyFailure::InvalidConfig(
                    "[subsonic_legacy].key_file must not be empty.",
                )
                .boxed());
            }
            PathBuf::from(path)
        } else {
            let server: ServerSection = config.section("server")?;
            PathBuf::from(&server.data_dir).join(DEFAULT_KEY_FILENAME)
        };

        let append_album_version = config
            .section::<SubsonicDisplaySection>("subsonic")
            .is_ok_and(|section| section.append_album_version);

        Ok(Self {
            key_file,
            append_album_version,
        })
    }
}

pub(crate) fn shared_db(ctx: &Ctx) -> Fallible<Arc<SharedDatabase>> {
    SharedDatabase::require(ctx, LegacyFailure::NotConfigured)
}
