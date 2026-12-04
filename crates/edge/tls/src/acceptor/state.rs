//! Shared TLS runtime state: hot-swappable certificate slot, generation-guarded
//! ACME challenge registry, TTL-bounded session cache, and monotonic log limiter.

use rustls::server::{ClientHello, ResolvesServerCert, StoresServerSessions};
use rustls::sign::CertifiedKey;
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, Instant};

/// Maximum entries kept in each active ACME challenge map.
const MAX_ACTIVE_CHALLENGES: usize = 32;
/// Maximum wall-clock lifetime of a cached TLS session (6 hours).
const SESSION_TTL: Duration = Duration::from_hours(6);
/// Maximum cached TLS sessions held in memory.
const MAX_SESSIONS: usize = 256;

/// Hot-swappable holder for the live HTTPS certificate chain and private key.
#[derive(Debug)]
pub struct CertSlot {
    current: RwLock<Arc<CertifiedKey>>,
    sessions: RwLock<Option<Arc<TtlSessionStorage>>>,
}

impl CertSlot {
    /// Create a slot populated with `initial`.
    #[must_use]
    pub fn new(initial: Arc<CertifiedKey>) -> Self {
        Self {
            current: RwLock::new(initial),
            sessions: RwLock::new(None),
        }
    }

    /// Atomically replace the active certificate used by all subsequent TLS
    /// handshakes and clear any cached TLS sessions bound to the prior cert.
    pub fn swap(&self, next: Arc<CertifiedKey>) {
        let mut guard = self.current.write().unwrap_or_else(PoisonError::into_inner);
        *guard = next;
        drop(guard);
        if let Some(cache) = self
            .sessions
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
        {
            cache.clear();
        }
    }

    /// Snapshot the currently active certificate chain and signing key.
    #[must_use]
    pub fn current(&self) -> Arc<CertifiedKey> {
        let guard = self.current.read().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(&guard)
    }

    pub(super) fn attach_sessions(&self, cache: Arc<TtlSessionStorage>) {
        let mut guard = self
            .sessions
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        *guard = Some(cache);
    }
}

impl ResolvesServerCert for CertSlot {
    fn resolve(&self, _client_hello: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        let guard = self.current.read().unwrap_or_else(PoisonError::into_inner);
        Some(Arc::clone(&guard))
    }
}

/// Shared registry of in-flight ACME validation challenges (`tls-alpn-01` and
/// `http-01`). Empty outside active ACME orders.
#[derive(Default)]
pub struct ChallengeStore {
    next_gen: AtomicU64,
    alpn: RwLock<HashMap<String, (u64, Arc<CertifiedKey>)>>,
    http01: RwLock<HashMap<String, (u64, String)>>,
}

impl ChallengeStore {
    /// Register an ephemeral `tls-alpn-01` challenge certificate for `domain`.
    pub fn insert_alpn(self: &Arc<Self>, domain: &str, cert: Arc<CertifiedKey>) -> AlpnGuard {
        let key = normalize_domain(domain);
        let epoch = self.next_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let mut map = self.alpn.write().unwrap_or_else(PoisonError::into_inner);
        let inserted = if map.contains_key(&key) || map.len() < MAX_ACTIVE_CHALLENGES {
            map.insert(key.clone(), (epoch, cert));
            true
        } else {
            false
        };
        AlpnGuard {
            store: Arc::clone(self),
            domain: key,
            epoch,
            inserted,
        }
    }

    /// Look up an active `tls-alpn-01` certificate for `sni`.
    #[must_use]
    pub fn get_alpn(&self, sni: &str) -> Option<Arc<CertifiedKey>> {
        let map = self.alpn.read().unwrap_or_else(PoisonError::into_inner);
        map.get(&normalize_domain(sni)).map(|(_, c)| Arc::clone(c))
    }

    /// Register an ephemeral `http-01` challenge token and its key authorization.
    pub fn insert_http01(self: &Arc<Self>, token: String, key_auth: String) -> Http01Guard {
        let epoch = self.next_gen.fetch_add(1, Ordering::Relaxed) + 1;
        let mut map = self.http01.write().unwrap_or_else(PoisonError::into_inner);
        let inserted = if map.contains_key(&token) || map.len() < MAX_ACTIVE_CHALLENGES {
            map.insert(token.clone(), (epoch, key_auth));
            true
        } else {
            false
        };
        Http01Guard {
            store: Arc::clone(self),
            token,
            epoch,
            inserted,
        }
    }

    /// Look up the key authorization for an active `http-01` token.
    #[must_use]
    pub fn get_http01(&self, token: &str) -> Option<String> {
        let map = self.http01.read().unwrap_or_else(PoisonError::into_inner);
        map.get(token).map(|(_, v)| v.clone())
    }
}

fn normalize_domain(raw: &str) -> String {
    raw.trim_end_matches('.').to_ascii_lowercase()
}

/// RAII guard removing its specific `tls-alpn-01` challenge certificate on drop.
pub struct AlpnGuard {
    store: Arc<ChallengeStore>,
    domain: String,
    epoch: u64,
    inserted: bool,
}

impl Drop for AlpnGuard {
    fn drop(&mut self) {
        if !self.inserted {
            return;
        }
        let mut map = self
            .store
            .alpn
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if map.get(&self.domain).is_some_and(|(g, _)| *g == self.epoch) {
            map.remove(&self.domain);
        }
    }
}

/// RAII guard removing its specific `http-01` challenge token on drop.
pub struct Http01Guard {
    store: Arc<ChallengeStore>,
    token: String,
    epoch: u64,
    inserted: bool,
}

impl Drop for Http01Guard {
    fn drop(&mut self) {
        if !self.inserted {
            return;
        }
        let mut map = self
            .store
            .http01
            .write()
            .unwrap_or_else(PoisonError::into_inner);
        if map.get(&self.token).is_some_and(|(g, _)| *g == self.epoch) {
            map.remove(&self.token);
        }
    }
}

type SessionMap = HashMap<Vec<u8>, (Instant, Vec<u8>)>;

/// Bounded in-memory TLS session store enforcing a 6-hour monotonic TTL and
/// cleared whenever the active server certificate rotates.
#[derive(Debug, Default)]
pub(super) struct TtlSessionStorage {
    entries: Mutex<SessionMap>,
}

impl TtlSessionStorage {
    pub(super) fn clear(&self) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

impl StoresServerSessions for TtlSessionStorage {
    fn put(&self, key: Vec<u8>, value: Vec<u8>) -> bool {
        let now = Instant::now();
        let mut map = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        map.retain(|_, (ts, _)| now.saturating_duration_since(*ts) < SESSION_TTL);
        if map.len() >= MAX_SESSIONS
            && let Some(oldest) = map
                .iter()
                .min_by_key(|(_, (ts, _))| *ts)
                .map(|(k, _)| k.clone())
        {
            map.remove(&oldest);
        }
        map.insert(key, (now, value));
        true
    }

    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        let now = Instant::now();
        let mut map = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let (ts, val) = map.get(key)?;
        if now.saturating_duration_since(*ts) >= SESSION_TTL {
            map.remove(key);
            return None;
        }
        Some(val.clone())
    }

    fn take(&self, key: &[u8]) -> Option<Vec<u8>> {
        let now = Instant::now();
        let mut map = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        let (ts, val) = map.remove(key)?;
        (now.saturating_duration_since(ts) < SESSION_TTL).then_some(val)
    }

    fn can_cache(&self) -> bool {
        true
    }
}

/// Monotonic burst-then-interval limiter preventing repeated handshake/non-PQ log floods.
pub(super) struct LogRateLimiter {
    started: Instant,
    burst: u64,
    interval_secs: u64,
    seen: AtomicU64,
    last_secs: AtomicU64,
}

impl LogRateLimiter {
    pub(super) fn new(burst: u64, interval_secs: u64) -> Self {
        Self {
            started: Instant::now(),
            burst,
            interval_secs,
            seen: AtomicU64::new(0),
            last_secs: AtomicU64::new(0),
        }
    }

    /// Record one event and return `Some(total_seen)` if it should be logged.
    pub(super) fn record(&self) -> Option<u64> {
        let total = self.seen.fetch_add(1, Ordering::Relaxed) + 1;
        let now = self.started.elapsed().as_secs();
        if total <= self.burst {
            self.last_secs.store(now, Ordering::Relaxed);
            return Some(total);
        }
        let prev = self.last_secs.load(Ordering::Relaxed);
        if now.saturating_sub(prev) >= self.interval_secs
            && self
                .last_secs
                .compare_exchange(prev, now, Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            Some(total)
        } else {
            None
        }
    }
}
