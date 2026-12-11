//! Per-user weighed LRU cache of ephemeral [`ProviderItem`] snapshots.
//!
//! Enforces three hard ceilings simultaneously:
//! - entry count cap (default 50,000),
//! - estimated heap byte cap (default 64 MiB),
//! - 24-hour TTL.
//!
//! Snapshots are strictly per-user (`(UserName, EntityRef)`) so account-scoped
//! fields never bleed across users and unlinking purges only that user's view.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use timbre_kernel::entity::{EntityRef, ProviderId};
use timbre_kernel::identity::UserName;
use timbre_kernel::providers::ProviderItem;

/// Time-to-live for cached ephemeral snapshots.
const SNAPSHOT_TTL: Duration = Duration::from_hours(24);
/// Fixed per-entry accounting overhead covering map buckets and struct headers.
const FIXED_ENTRY_BYTES: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct CacheKey {
    user: UserName,
    entity_ref: EntityRef,
}

struct CacheEntry {
    item: ProviderItem,
    weight: usize,
    inserted_at: Instant,
    tick: u64,
}

struct Inner {
    entries: HashMap<CacheKey, CacheEntry>,
    order: BTreeMap<u64, CacheKey>,
    total_bytes: usize,
    next_tick: u64,
}

/// Bounded per-user snapshot cache shared across provider search/fetch paths.
pub(crate) struct SnapshotCache {
    max_entries: usize,
    max_bytes: usize,
    inner: Mutex<Inner>,
}

impl SnapshotCache {
    /// Construct a new cache bounded by `max_entries` and `max_bytes`.
    pub(crate) fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            max_entries: max_entries.max(1),
            max_bytes: max_bytes.max(FIXED_ENTRY_BYTES),
            inner: Mutex::new(Inner {
                entries: HashMap::new(),
                order: BTreeMap::new(),
                total_bytes: 0,
                next_tick: 1,
            }),
        }
    }

    /// Insert or refresh one per-user snapshot, evicting oldest entries if
    /// either the entry or byte ceiling is exceeded.
    pub(crate) fn put(&self, user: &UserName, item: ProviderItem) {
        let weight = estimate_bytes(&item);
        if weight > self.max_bytes {
            return;
        }
        let key = CacheKey {
            user: user.clone(),
            entity_ref: item.entity_ref.clone(),
        };
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(prev) = inner.entries.remove(&key) {
            inner.order.remove(&prev.tick);
            inner.total_bytes = inner.total_bytes.saturating_sub(prev.weight);
        }
        let tick = inner.next_tick;
        inner.next_tick = inner.next_tick.saturating_add(1);
        inner.order.insert(tick, key.clone());
        inner.entries.insert(
            key,
            CacheEntry {
                item,
                weight,
                inserted_at: now,
                tick,
            },
        );
        inner.total_bytes = inner.total_bytes.saturating_add(weight);
        evict_to_caps(&mut inner, self.max_entries, self.max_bytes, now);
    }

    /// Look up a fresh cached snapshot for `(user, entity_ref)` and refresh its
    /// LRU position.
    pub(crate) fn get(&self, user: &UserName, entity_ref: &EntityRef) -> Option<ProviderItem> {
        let key = CacheKey {
            user: user.clone(),
            entity_ref: entity_ref.clone(),
        };
        let now = Instant::now();
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let expired = inner
            .entries
            .get(&key)
            .is_some_and(|e| now.duration_since(e.inserted_at) >= SNAPSHOT_TTL);
        if expired {
            if let Some(old) = inner.entries.remove(&key) {
                inner.order.remove(&old.tick);
                inner.total_bytes = inner.total_bytes.saturating_sub(old.weight);
            }
            return None;
        }
        let old_tick = inner.entries.get(&key)?.tick;
        let new_tick = inner.next_tick;
        inner.next_tick = inner.next_tick.saturating_add(1);
        inner.order.remove(&old_tick);
        inner.order.insert(new_tick, key.clone());
        let entry = inner.entries.get_mut(&key)?;
        entry.tick = new_tick;
        Some(entry.item.clone())
    }

    /// Drop every cached snapshot belonging to `(user, provider)` on unlink.
    pub(crate) fn invalidate_user_provider(&self, user: &UserName, provider: &ProviderId) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let doomed: Vec<CacheKey> = inner
            .entries
            .keys()
            .filter(|k| &k.user == user && k.entity_ref.source.provider() == Some(provider))
            .cloned()
            .collect();
        for key in doomed {
            if let Some(old) = inner.entries.remove(&key) {
                inner.order.remove(&old.tick);
                inner.total_bytes = inner.total_bytes.saturating_sub(old.weight);
            }
        }
    }

    /// Drop every cached snapshot belonging to `user` on `UserRemoved`.
    pub(crate) fn invalidate_user(&self, user: &UserName) {
        let mut inner = self.inner.lock().unwrap_or_else(PoisonError::into_inner);
        let doomed: Vec<CacheKey> = inner
            .entries
            .keys()
            .filter(|k| &k.user == user)
            .cloned()
            .collect();
        for key in doomed {
            if let Some(old) = inner.entries.remove(&key) {
                inner.order.remove(&old.tick);
                inner.total_bytes = inner.total_bytes.saturating_sub(old.weight);
            }
        }
    }
}

fn evict_to_caps(inner: &mut Inner, max_entries: usize, max_bytes: usize, now: Instant) {
    while inner.entries.len() > max_entries || inner.total_bytes > max_bytes {
        let Some((&oldest_tick, _)) = inner.order.iter().next() else {
            break;
        };
        let Some(oldest_key) = inner.order.remove(&oldest_tick) else {
            break;
        };
        if let Some(old) = inner.entries.remove(&oldest_key) {
            inner.total_bytes = inner.total_bytes.saturating_sub(old.weight);
        }
    }
    // Opportunistically evict expired heads while at the front of the LRU.
    while let Some((&oldest_tick, oldest_key)) = inner.order.iter().next() {
        let is_expired = inner
            .entries
            .get(oldest_key)
            .is_some_and(|e| now.duration_since(e.inserted_at) >= SNAPSHOT_TTL);
        if !is_expired {
            break;
        }
        if let Some(key) = inner.order.remove(&oldest_tick)
            && let Some(old) = inner.entries.remove(&key)
        {
            inner.total_bytes = inner.total_bytes.saturating_sub(old.weight);
        }
    }
}

fn estimate_bytes(item: &ProviderItem) -> usize {
    let s = &item.snapshot;
    let artists: usize = s
        .artists
        .iter()
        .map(|a| a.id.len().saturating_add(a.name.len()).saturating_add(48))
        .sum();
    let formats: usize = s
        .playable_formats
        .iter()
        .map(|f| f.len().saturating_add(24))
        .sum();
    FIXED_ENTRY_BYTES
        .saturating_add(item.entity_ref.native.as_str().len())
        .saturating_add(s.title.len())
        .saturating_add(artists)
        .saturating_add(s.album_ref.as_ref().map_or(0, String::len))
        .saturating_add(s.album_name.as_ref().map_or(0, String::len))
        .saturating_add(s.isrc.as_ref().map_or(0, String::len))
        .saturating_add(s.art_id.as_ref().map_or(0, String::len))
        .saturating_add(s.region.as_ref().map_or(0, String::len))
        .saturating_add(formats)
        .saturating_add(item.art_key.as_ref().map_or(0, String::len))
        .saturating_add(item.art_url.as_ref().map_or(0, |u| u.expose().len()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use timbre_kernel::entity::{Delivery, EntityKind, EntitySnapshot, SnapshotScope};

    fn item(provider: &ProviderId, native: &str, title: &str) -> ProviderItem {
        ProviderItem {
            entity_ref: EntityRef::remote(provider.clone(), EntityKind::Track, native).unwrap(),
            snapshot: EntitySnapshot {
                title: title.to_owned(),
                ..EntitySnapshot::default()
            },
            delivery: Delivery::Bytes,
            scope: SnapshotScope::Public,
            art_key: None,
            art_url: None,
            art_url_expires_at_ms: None,
            unknown_fields: Vec::new(),
        }
    }

    #[test]
    fn enforces_byte_cap_and_per_user_isolation() {
        let p = ProviderId::parse("fixture").unwrap();
        let alice = UserName::parse_canonical("alice").unwrap();
        let bob = UserName::parse_canonical("bob").unwrap();
        // Enough room for roughly two small entries (~300 B each), not three.
        let cache = SnapshotCache::new(100, 700);
        let t1 = item(&p, "t1", "Alpha");
        let t2 = item(&p, "t2", "Beta");
        let t3 = item(&p, "t3", "Gamma");

        cache.put(&alice, t1.clone());
        cache.put(&alice, t2.clone());
        assert!(cache.get(&bob, &t1.entity_ref).is_none());
        // Touch t1 so t2 becomes LRU, then insert t3.
        assert!(cache.get(&alice, &t1.entity_ref).is_some());
        cache.put(&alice, t3.clone());
        assert!(cache.get(&alice, &t2.entity_ref).is_none());
        assert!(cache.get(&alice, &t1.entity_ref).is_some());
        assert!(cache.get(&alice, &t3.entity_ref).is_some());

        cache.invalidate_user_provider(&alice, &p);
        assert!(cache.get(&alice, &t1.entity_ref).is_none());
    }
}
