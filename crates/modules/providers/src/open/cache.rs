//! Short-lived per-`(user, track)` locator cache respecting signed URL expiry,
//! negative unavailability caching, and resolved HTTP byte sizes / `ETag`s.

use std::collections::HashMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use timbre_edge_plugin::{LocateOutcome, UnavailableReason};
use timbre_kernel::entity::{EntityRef, ProviderId};
use timbre_kernel::identity::UserName;

/// Default TTL for cached positive `locate` responses (`HEAD` + `GET` reuse).
const LOCATOR_TTL: Duration = Duration::from_secs(300);
/// TTL for cached closed `UnavailableReason` responses to prevent retry storms.
const UNAVAILABLE_TTL: Duration = Duration::from_secs(600);
/// Safety margin subtracted from upstream signed-URL `expires_at_ms`.
const EXPIRY_MARGIN: Duration = Duration::from_secs(30);
/// Maximum entries kept in the in-memory locator cache.
const LOCATOR_CACHE_CAP: usize = 2_048;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct LocatorKey {
    user: UserName,
    track: EntityRef,
}

/// Probed byte size and optional `ETag` pinned for a `Locator::Http` track.
#[derive(Clone, Debug)]
pub(crate) struct ResolvedHttpMeta {
    pub(crate) size: u64,
    pub(crate) etag: Option<String>,
}

#[derive(Clone)]
struct LocatorEntry {
    outcome: LocateOutcome,
    expires_at: Instant,
    http_meta: Option<ResolvedHttpMeta>,
}

/// Short-lived per-`(user, track)` cache of plugin `locate` responses.
#[derive(Default)]
pub(crate) struct LocatorCache {
    entries: Mutex<HashMap<LocatorKey, LocatorEntry>>,
}

impl LocatorCache {
    /// Look up a fresh cached locator and optional probed HTTP size/`ETag`.
    pub(crate) fn get(
        &self,
        user: &UserName,
        track: &EntityRef,
    ) -> Option<(LocateOutcome, Option<ResolvedHttpMeta>)> {
        let key = LocatorKey {
            user: user.clone(),
            track: track.clone(),
        };
        let now = Instant::now();
        let mut guard = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = guard.get(&key) {
            if now < entry.expires_at {
                return Some((entry.outcome.clone(), entry.http_meta.clone()));
            }
            guard.remove(&key);
        }
        None
    }

    /// Insert a `locate` outcome with a bounded expiry timestamp.
    pub(crate) fn put(&self, user: &UserName, track: &EntityRef, outcome: LocateOutcome) {
        let now = Instant::now();
        let Some(ttl) = effective_ttl(&outcome) else {
            return;
        };
        let expires_at = now + ttl;
        let mut guard = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        evict_if_full(&mut guard, now);
        guard.insert(
            LocatorKey {
                user: user.clone(),
                track: track.clone(),
            },
            LocatorEntry {
                outcome,
                expires_at,
                http_meta: None,
            },
        );
    }

    /// Cache a closed unavailability classification for [`UNAVAILABLE_TTL`].
    pub(crate) fn put_unavailable(
        &self,
        user: &UserName,
        track: &EntityRef,
        reason: UnavailableReason,
    ) {
        self.put(user, track, LocateOutcome::Unavailable(reason));
    }

    /// Record probed HTTP `size` and optional `ETag` onto an existing cache entry.
    pub(crate) fn set_http_meta(&self, user: &UserName, track: &EntityRef, meta: ResolvedHttpMeta) {
        let key = LocatorKey {
            user: user.clone(),
            track: track.clone(),
        };
        let mut guard = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = guard.get_mut(&key) {
            entry.http_meta = Some(meta);
        }
    }

    /// Remove one `(user, track)` entry (for example after an upstream `401`/`403`/`410`).
    pub(crate) fn invalidate_track(&self, user: &UserName, track: &EntityRef) {
        let key = LocatorKey {
            user: user.clone(),
            track: track.clone(),
        };
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&key);
    }

    pub(crate) fn invalidate_user_provider(&self, user: &UserName, provider: &ProviderId) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|k, _| !(&k.user == user && k.track.source.provider() == Some(provider)));
    }

    /// Drop every locator of `provider`, whose plugin was restarted with
    /// other settings.
    pub(crate) fn invalidate_provider(&self, provider: &ProviderId) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|k, _| k.track.source.provider() != Some(provider));
    }

    pub(crate) fn invalidate_user(&self, user: &UserName) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|k, _| &k.user != user);
    }
}

fn evict_if_full(guard: &mut HashMap<LocatorKey, LocatorEntry>, now: Instant) {
    if guard.len() < LOCATOR_CACHE_CAP {
        return;
    }
    guard.retain(|_, v| now < v.expires_at);
    if guard.len() >= LOCATOR_CACHE_CAP
        && let Some(first) = guard.keys().next().cloned()
    {
        guard.remove(&first);
    }
}

fn effective_ttl(outcome: &LocateOutcome) -> Option<Duration> {
    match outcome {
        LocateOutcome::Unavailable(_) => Some(UNAVAILABLE_TTL),
        LocateOutcome::Http(h) => bounded_url_ttl(h.expires_at_ms),
        LocateOutcome::Hls(h) => bounded_url_ttl(h.expires_at_ms),
        LocateOutcome::Proxied(_) | LocateOutcome::Timed(_) | LocateOutcome::ClientDrm(_) => {
            Some(LOCATOR_TTL)
        }
    }
}

fn bounded_url_ttl(expires_at_ms: Option<u64>) -> Option<Duration> {
    let Some(exp_ms) = expires_at_ms else {
        return Some(LOCATOR_TTL);
    };
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| u64::try_from(d.as_millis()).ok())
        .unwrap_or(0);
    let remaining_ms = exp_ms.checked_sub(now_ms)?;
    let remaining = Duration::from_millis(remaining_ms);
    let usable = remaining.checked_sub(EXPIRY_MARGIN)?;
    (!usable.is_zero()).then_some(usable.min(LOCATOR_TTL))
}
