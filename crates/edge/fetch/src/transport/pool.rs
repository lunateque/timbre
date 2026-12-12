//! Process-wide pool of warm direct connections.
//!
//! A connection is keyed by scheme, host, port and the peer address it was
//! opened to. Every request still resolves and validates its destination
//! first and only reuses a connection whose peer is among the addresses
//! that passed the guard this time.

use super::conn::Sender;
use crate::url::{ParsedUrl, Scheme};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;
use tokio::sync::Mutex as AsyncMutex;
use tokio::time::Instant;

/// Unused connections are closed after this long.
const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Idle HTTP/1.1 connections kept per peer.
const MAX_IDLE_PER_PEER: usize = 8;
/// Distinct peers remembered at once.
const MAX_PEERS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(super) struct PoolKey {
    scheme: Scheme,
    host: String,
    port: u16,
    peer: SocketAddr,
}

impl PoolKey {
    pub(super) fn new(url: &ParsedUrl, peer: SocketAddr) -> Self {
        Self {
            scheme: url.scheme,
            host: url.host_str(),
            port: url.port,
            peer,
        }
    }
}

struct Idle {
    sender: Sender,
    since: Instant,
}

/// A host, whatever address it resolves to.
type Origin = (Scheme, String, u16);

#[derive(Default)]
pub(super) struct Pool {
    peers: Mutex<HashMap<PoolKey, Vec<Idle>>>,
    gates: Mutex<HashMap<Origin, Arc<AsyncMutex<()>>>>,
    /// Hosts that answered with HTTP/1.1, which cannot share a connection.
    one_at_a_time: Mutex<HashSet<Origin>>,
}

fn origin(url: &ParsedUrl) -> Origin {
    (url.scheme, url.host_str(), url.port)
}

/// The pool shared by every fetcher in the process.
pub(super) fn global() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    POOL.get_or_init(Pool::default)
}

impl Pool {
    /// A ready connection to `url` on one of `peers`, tried in order.
    pub(super) fn checkout(
        &self,
        url: &ParsedUrl,
        peers: &[SocketAddr],
    ) -> Option<(PoolKey, Sender)> {
        let now = Instant::now();
        let mut map = self.peers.lock().unwrap_or_else(PoisonError::into_inner);
        for &peer in peers {
            let key = PoolKey::new(url, peer);
            let Some(idle) = map.get_mut(&key) else {
                continue;
            };
            idle.retain(|entry| fresh(entry, now));
            let Some(index) = idle.iter().position(|entry| entry.sender.is_ready()) else {
                continue;
            };
            let found = idle.get_mut(index).and_then(|entry| {
                entry.since = now;
                entry.sender.share()
            });
            let sender = match found {
                Some(shared) => shared,
                None => idle.swap_remove(index).sender,
            };
            return Some((key, sender));
        }
        None
    }

    /// Keep `sender` for later requests. A multiplexed connection already
    /// held for `key` is kept and the new handle dropped.
    pub(super) fn checkin(&self, key: PoolKey, sender: Sender) {
        let now = Instant::now();
        let mut map = self.peers.lock().unwrap_or_else(PoisonError::into_inner);
        if !map.contains_key(&key) && map.len() >= MAX_PEERS {
            map.retain(|_, idle| {
                idle.retain(|entry| fresh(entry, now));
                !idle.is_empty()
            });
            if map.len() >= MAX_PEERS {
                return;
            }
        }
        let idle = map.entry(key).or_default();
        idle.retain(|entry| fresh(entry, now));
        if sender.share().is_some() {
            if let Some(held) = idle.iter_mut().find(|entry| entry.sender.share().is_some()) {
                held.since = now;
                return;
            }
        } else if idle.len() >= MAX_IDLE_PER_PEER {
            return;
        }
        idle.push(Idle { sender, since: now });
    }
}

impl Pool {
    /// The gate cold connections to `url`'s host pass one at a time while
    /// its protocol is unknown or HTTP/2, so a burst of requests waits for
    /// one handshake and shares the connection; `None` for HTTP/1.1 hosts.
    pub(super) fn gate(&self, url: &ParsedUrl) -> Option<Arc<AsyncMutex<()>>> {
        let origin = origin(url);
        if self
            .one_at_a_time
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&origin)
        {
            return None;
        }
        let mut gates = self.gates.lock().unwrap_or_else(PoisonError::into_inner);
        if gates.len() >= MAX_PEERS {
            gates.retain(|_, gate| Arc::strong_count(gate) > 1);
        }
        Some(Arc::clone(gates.entry(origin).or_default()))
    }

    /// Remember whether `url`'s host multiplexes.
    pub(super) fn note_protocol(&self, url: &ParsedUrl, h2: bool) {
        let mut hosts = self
            .one_at_a_time
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if h2 {
            hosts.remove(&origin(url));
        } else if hosts.len() < MAX_PEERS {
            hosts.insert(origin(url));
        }
    }
}

fn fresh(entry: &Idle, now: Instant) -> bool {
    !entry.sender.is_closed() && now.saturating_duration_since(entry.since) < IDLE_TIMEOUT
}
