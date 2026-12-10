//! Configuration for the `[entities]` section.

use crate::failures::EntitiesFailure;
use std::sync::Arc;
use timbre_edge_config::{Config, serde};
use timbre_edge_sqlite::SharedDatabase;
use timbre_kernel::{Ctx, Fallible};

/// Default sweep cadence (1 hour).
const DEFAULT_SWEEP_INTERVAL_SECS: u64 = 3_600;
/// Default retention for unreferenced transient entities (30 days).
const DEFAULT_TRANSIENT_TTL_DAYS: u64 = 30;
/// Default cap on transient entities kept per user.
const DEFAULT_MAX_TRANSIENT_PER_USER: usize = 10_000;
/// Default grace window protecting recently touched items from sweep demotion/eviction (24 hours).
const DEFAULT_GRACE_HOURS: u64 = 24;

#[derive(Clone, Debug, Default, serde::Deserialize)]
#[serde(crate = "timbre_edge_config::serde", default, deny_unknown_fields)]
struct RawSection {
    sweep_interval_secs: Option<u64>,
    transient_ttl_days: Option<u64>,
    max_transient_per_user: Option<usize>,
    grace_hours: Option<u64>,
}

/// Validated runtime settings for `timbre-entities`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Settings {
    pub(crate) sweep_interval_secs: u64,
    pub(crate) transient_ttl_ms: u64,
    pub(crate) max_transient_per_user: usize,
    pub(crate) grace_ms: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            sweep_interval_secs: DEFAULT_SWEEP_INTERVAL_SECS,
            transient_ttl_ms: DEFAULT_TRANSIENT_TTL_DAYS * 86_400_000,
            max_transient_per_user: DEFAULT_MAX_TRANSIENT_PER_USER,
            grace_ms: DEFAULT_GRACE_HOURS * 3_600_000,
        }
    }
}

impl Settings {
    pub(crate) fn load(ctx: &Ctx) -> Fallible<Self> {
        let Some(config) = ctx.resource::<Config>() else {
            return Ok(Self::default());
        };
        let raw: RawSection = config.section("entities")?;
        let sweep_interval_secs = raw
            .sweep_interval_secs
            .unwrap_or(DEFAULT_SWEEP_INTERVAL_SECS);
        let transient_ttl_days = raw.transient_ttl_days.unwrap_or(DEFAULT_TRANSIENT_TTL_DAYS);
        let max_transient_per_user = raw
            .max_transient_per_user
            .unwrap_or(DEFAULT_MAX_TRANSIENT_PER_USER);
        let grace_hours = raw.grace_hours.unwrap_or(DEFAULT_GRACE_HOURS);
        if sweep_interval_secs == 0 || transient_ttl_days == 0 || max_transient_per_user == 0 {
            return Err(EntitiesFailure::InvalidConfig(
                "[entities] sweep_interval_secs, transient_ttl_days, and max_transient_per_user must be positive.",
            )
            .boxed());
        }
        Ok(Self {
            sweep_interval_secs,
            transient_ttl_ms: transient_ttl_days.saturating_mul(86_400_000),
            max_transient_per_user,
            grace_ms: grace_hours.saturating_mul(3_600_000),
        })
    }
}

pub(crate) fn shared_db(ctx: &Ctx) -> Fallible<Arc<SharedDatabase>> {
    SharedDatabase::require(ctx, EntitiesFailure::NotConfigured)
}
