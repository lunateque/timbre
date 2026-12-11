//! Configuration for the `[radio]` section and the test fetch-policy hook.

use crate::failures::RadioFailure;
use std::sync::Arc;
use std::time::Duration;
use timbre_edge_config::{Config, serde};
use timbre_edge_fetch::FetchPolicy;
use timbre_edge_sqlite::SharedDatabase;
use timbre_kernel::{Ctx, Fallible};

/// Connect, DNS, TLS and response-header timeout per upstream hop.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// Longest silence tolerated between two upstream chunks.
const IDLE_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_ALLOWED_PORTS: usize = 32;

/// Test-only kernel resource replacing the outbound [`FetchPolicy`] for
/// station upstreams, so integration tests can reach a loopback server.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct RadioFetchPolicyOverride(pub FetchPolicy);

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(crate = "timbre_edge_config::serde", default, deny_unknown_fields)]
pub(crate) struct Settings {
    pub(crate) max_stations: usize,
    pub(crate) max_active_stations: usize,
    pub(crate) max_listeners_per_station: usize,
    pub(crate) max_total_listeners: usize,
    pub(crate) listener_buffer_kb: usize,
    pub(crate) linger_ms: u64,
    pub(crate) allow_http: bool,
    pub(crate) allowed_ports: Vec<u16>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            max_stations: 500,
            max_active_stations: 16,
            max_listeners_per_station: 64,
            max_total_listeners: 256,
            listener_buffer_kb: 512,
            linger_ms: 5_000,
            allow_http: true,
            allowed_ports: vec![8000, 8080],
        }
    }
}

fn check(ok: bool, message: &'static str) -> Fallible {
    if ok {
        Ok(())
    } else {
        Err(RadioFailure::InvalidConfig(message).boxed())
    }
}

impl Settings {
    pub(crate) fn load(ctx: &Ctx) -> Fallible<Self> {
        let Some(config) = ctx.resource::<Config>() else {
            return Ok(Self::default());
        };
        let settings: Self = config.section("radio")?;
        check(
            (1..=10_000).contains(&settings.max_stations),
            "[radio].max_stations must be between 1 and 10000.",
        )?;
        check(
            (1..=1024).contains(&settings.max_active_stations),
            "[radio].max_active_stations must be between 1 and 1024.",
        )?;
        check(
            (1..=4096).contains(&settings.max_listeners_per_station),
            "[radio].max_listeners_per_station must be between 1 and 4096.",
        )?;
        check(
            (1..=16_384).contains(&settings.max_total_listeners),
            "[radio].max_total_listeners must be between 1 and 16384.",
        )?;
        check(
            (16..=16_384).contains(&settings.listener_buffer_kb),
            "[radio].listener_buffer_kb must be between 16 and 16384.",
        )?;
        check(
            settings.linger_ms <= 600_000,
            "[radio].linger_ms must be at most 600000.",
        )?;
        check(
            settings.allowed_ports.len() <= MAX_ALLOWED_PORTS
                && !settings.allowed_ports.contains(&0),
            "[radio].allowed_ports takes at most 32 ports, none of them 0.",
        )?;
        Ok(settings)
    }

    pub(crate) fn buffer_bytes(&self) -> usize {
        self.listener_buffer_kb.saturating_mul(1024)
    }

    pub(crate) fn linger(&self) -> Duration {
        Duration::from_millis(self.linger_ms)
    }

    /// Station URLs come from administrators, so any public host is accepted;
    /// the address, port and scheme checks of `edge/fetch` still apply to
    /// every hop and every playlist entry.
    pub(crate) fn fetch_policy(&self, ctx: &Ctx) -> FetchPolicy {
        if let Some(policy) = ctx.resource::<RadioFetchPolicyOverride>() {
            return policy.0.clone();
        }
        FetchPolicy {
            allow_http: self.allow_http,
            any_public_host: true,
            allowed_ports: self.allowed_ports.clone(),
            timeout: CONNECT_TIMEOUT,
            idle_timeout: IDLE_TIMEOUT,
            max_stream_bytes: None,
            ..FetchPolicy::default()
        }
    }
}

pub(crate) fn shared_db(ctx: &Ctx) -> Fallible<Arc<SharedDatabase>> {
    SharedDatabase::require(ctx, RadioFailure::NotConfigured)
}
