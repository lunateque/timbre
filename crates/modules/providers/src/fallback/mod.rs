//! Playback fallback for remote tracks whose own source cannot deliver full
//! audio, with a per-user memory of what was resolved.
//!
//! Players send a decision, a `HEAD` and many range requests for one track;
//! the first of them resolves and the rest reuse the answer, so every
//! request of one playback reads the same bytes.

mod matching;
mod resolve;

use crate::failures::{TRACK_UNAVAILABLE, UNAVAILABLE, UPSTREAM_ERROR};
use crate::flight::SingleFlight;
use crate::service::{ProvidersCore, ProvidersService};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use timbre_edge_fetch::failures as fetch;
use timbre_edge_plugin::failures as plugin;
use timbre_kernel::entity::EntityRef;
use timbre_kernel::identity::UserName;
use timbre_kernel::providers::{PlaybackFallback, ResolvedFallback};
use timbre_kernel::{BoxFuture, Ctx, Failure, FailureCode, Fallible};

/// How long a found fallback is reused.
const FOUND_TTL: Duration = Duration::from_mins(30);
/// How long a miss stops new searches for the same track.
const MISS_TTL: Duration = Duration::from_secs(60);
const MAX_ENTRIES: usize = 4_096;

/// Failures of a track's own source, raised before audio is sent, that a
/// copy from elsewhere can answer.
const FALLBACK_CODES: &[FailureCode] = &[
    TRACK_UNAVAILABLE,
    UNAVAILABLE,
    UPSTREAM_ERROR,
    plugin::UNAVAILABLE,
    plugin::FAILED,
    plugin::TIMEOUT,
    plugin::IO_ERROR,
    fetch::CONNECT_FAILED,
    fetch::DNS_FAILED,
    fetch::TLS_FAILED,
    fetch::TIMEOUT,
    fetch::UPSTREAM_ERROR,
    fetch::DRM_ENCRYPTED,
    fetch::UNSUPPORTED_CONTAINER,
    fetch::UNSUPPORTED_CODEC,
];

type Key = (UserName, EntityRef);

/// A remembered answer; `None` inside is a remembered miss.
struct Recalled(Option<ResolvedFallback>);

struct Remembered {
    found: Option<ResolvedFallback>,
    until: Instant,
}

/// Remembered fallbacks and the searches in flight.
#[derive(Default)]
pub(crate) struct Fallbacks {
    remembered: Mutex<HashMap<Key, Remembered>>,
    flight: SingleFlight<Key, Option<ResolvedFallback>>,
}

impl Fallbacks {
    /// The fresh answer for `key`, hit or miss.
    fn recall(&self, key: &Key) -> Option<Recalled> {
        let guard = self
            .remembered
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        guard
            .get(key)
            .filter(|entry| Instant::now() < entry.until)
            .map(|entry| Recalled(entry.found.clone()))
    }

    fn remember(&self, key: Key, found: Option<ResolvedFallback>) {
        let now = Instant::now();
        let ttl = if found.is_some() { FOUND_TTL } else { MISS_TTL };
        let mut guard = self
            .remembered
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if guard.len() >= MAX_ENTRIES {
            guard.retain(|_, entry| now < entry.until);
        }
        if guard.len() >= MAX_ENTRIES {
            guard.clear();
        }
        guard.insert(
            key,
            Remembered {
                found,
                until: now.checked_add(ttl).unwrap_or(now),
            },
        );
    }

    fn forget(&self, key: &Key) {
        self.remembered
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(key);
    }

    /// Forget every answer of `user`.
    pub(crate) fn forget_user(&self, user: &UserName) {
        self.remembered
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|(owner, _), _| owner != user);
    }
}

fn enabled(core: &ProvidersCore) -> bool {
    core.settings()
        .is_ok_and(|settings| settings.fallback_enabled)
}

impl PlaybackFallback for ProvidersService {
    fn applies_to(&self, failure: &dyn Failure) -> bool {
        if !enabled(&self.core) {
            return false;
        }
        let code = failure.code();
        // Unknown plugin errors on `locate` arrive as `502`; the rest of
        // `rpc_error` is the caller's fault.
        FALLBACK_CODES.contains(&code) || (code == plugin::RPC_ERROR && failure.status() >= 500)
    }

    fn cached(&self, user: &UserName, track: &EntityRef) -> Option<ResolvedFallback> {
        if !enabled(&self.core) {
            return None;
        }
        self.core
            .fallbacks
            .recall(&(user.clone(), track.clone()))
            .and_then(|Recalled(found)| found)
    }

    fn resolve(
        &self,
        ctx: &Ctx,
        user: &UserName,
        track: &EntityRef,
    ) -> BoxFuture<Fallible<Option<ResolvedFallback>>> {
        let core = Arc::clone(&self.core);
        let ctx = ctx.clone();
        let key = (user.clone(), track.clone());
        Box::pin(async move {
            if !enabled(&core) {
                return Ok(None);
            }
            if let Some(Recalled(found)) = core.fallbacks.recall(&key) {
                return Ok(found);
            }
            let leader_core = Arc::clone(&core);
            let leader_ctx = ctx.clone();
            let leader_key = key.clone();
            core.fallbacks
                .flight
                .run(&ctx, key, move || {
                    Box::pin(async move {
                        let (user, track) = &leader_key;
                        let found =
                            resolve::resolve(&leader_core, &leader_ctx, user, track).await?;
                        leader_core
                            .fallbacks
                            .remember(leader_key.clone(), found.clone());
                        Ok(found)
                    })
                })
                .await
        })
    }

    fn forget(&self, user: &UserName, track: &EntityRef) {
        self.core.fallbacks.forget(&(user.clone(), track.clone()));
    }
}
