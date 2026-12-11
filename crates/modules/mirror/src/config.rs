//! Configuration for the `[mirror]` section.

use crate::failures::MirrorFailure;
use std::sync::Arc;
use std::time::Duration;
use timbre_edge_config::{Config, serde};
use timbre_edge_sqlite::SharedDatabase;
use timbre_kernel::identity::UserName;
use timbre_kernel::{Ctx, Fallible};

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(crate = "timbre_edge_config::serde", default, deny_unknown_fields)]
struct Section {
    enabled: bool,
    users: Option<Vec<String>>,
    max_tracks: usize,
    max_playlists: usize,
    max_playlist_tracks: usize,
    interval_minutes: u64,
    poll_secs: u64,
}

impl Default for Section {
    fn default() -> Self {
        Self {
            enabled: false,
            users: None,
            max_tracks: 2_000,
            max_playlists: 50,
            max_playlist_tracks: 500,
            interval_minutes: 360,
            poll_secs: 30,
        }
    }
}

/// Validated `[mirror]` settings.
#[derive(Clone, Debug)]
pub(crate) struct Settings {
    pub(crate) enabled: bool,
    /// `None` mirrors every user with a linked account.
    pub(crate) users: Option<Vec<UserName>>,
    pub(crate) max_tracks: usize,
    pub(crate) max_playlists: usize,
    pub(crate) max_playlist_tracks: usize,
    pub(crate) interval: Duration,
    pub(crate) poll: Duration,
}

fn check(ok: bool, message: &'static str) -> Fallible {
    if ok {
        Ok(())
    } else {
        Err(MirrorFailure::InvalidConfig(message).boxed())
    }
}

impl Settings {
    pub(crate) fn load(ctx: &Ctx) -> Fallible<Self> {
        let Some(config) = ctx.resource::<Config>() else {
            return Self::validate(Section::default());
        };
        Self::validate(config.section("mirror")?)
    }

    fn validate(section: Section) -> Fallible<Self> {
        check(
            (1..=10_000).contains(&section.max_tracks),
            "[mirror].max_tracks must be between 1 and 10000.",
        )?;
        check(
            section.max_playlists <= 500,
            "[mirror].max_playlists must be at most 500.",
        )?;
        check(
            (1..=5_000).contains(&section.max_playlist_tracks),
            "[mirror].max_playlist_tracks must be between 1 and 5000.",
        )?;
        check(
            (15..=10_080).contains(&section.interval_minutes),
            "[mirror].interval_minutes must be between 15 and 10080.",
        )?;
        check(
            (1..=3_600).contains(&section.poll_secs),
            "[mirror].poll_secs must be between 1 and 3600.",
        )?;
        let users = match section.users {
            Some(names) => Some(
                names
                    .iter()
                    .map(|name| UserName::normalize(name))
                    .collect::<Result<Vec<UserName>, _>>()
                    .map_err(|_| {
                        MirrorFailure::InvalidConfig("[mirror].users holds an invalid user name.")
                            .boxed()
                    })?,
            ),
            None => None,
        };
        Ok(Self {
            enabled: section.enabled,
            users,
            max_tracks: section.max_tracks,
            max_playlists: section.max_playlists,
            max_playlist_tracks: section.max_playlist_tracks,
            interval: Duration::from_secs(section.interval_minutes.saturating_mul(60)),
            poll: Duration::from_secs(section.poll_secs),
        })
    }
}

pub(crate) fn shared_db(ctx: &Ctx) -> Fallible<Arc<SharedDatabase>> {
    SharedDatabase::require(ctx, MirrorFailure::NotConfigured)
}
