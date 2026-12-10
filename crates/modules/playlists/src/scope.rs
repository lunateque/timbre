//! Federated entity scoping for playlist reads, duration tallies, and writes.

use crate::failures::PlaylistsFailure;
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use timbre_kernel::catalog::Catalog;
use timbre_kernel::entities::Entities;
use timbre_kernel::entity::{EntityKind, EntityRef, Resolved};
use timbre_kernel::identity::UserName;
use timbre_kernel::page::MAX_PAGE_LIMIT;
use timbre_kernel::{Ctx, Fallible, IdScope};

/// Returns `true` when `id` carries the `<provider>~<native>` remote separator.
pub(crate) fn is_remote_id(id: &str) -> bool {
    id.contains('~')
}

/// Remote playlist entries are visible strictly to the playlist owner under
/// [`IdScope::Federated`]; non-owners viewing public playlists never see remote
/// tracks and never query their own `Entities` snapshots.
pub(crate) fn can_see_remote(ctx: &Ctx, owner: &str, actor: &UserName) -> bool {
    ctx.id_scope() == IdScope::Federated && owner == actor.as_str()
}

/// Validate a track id written to a playlist against `ctx.id_scope()`.
pub(crate) fn validate_write_track(ctx: &Ctx, track: &str) -> Fallible {
    if !is_remote_id(track) {
        return Ok(());
    }
    if ctx.id_scope() != IdScope::Federated {
        return Err(PlaylistsFailure::Federated.boxed());
    }
    if EntityRef::parse_wire(EntityKind::Track, track).is_err() {
        return Err(PlaylistsFailure::InvalidInput("Expected a valid track id.").boxed());
    }
    Ok(())
}

/// Batch-resolved local (`Catalog`) and per-owner remote (`Entities`) track
/// durations used to filter entries and compute summaries without N+1 queries.
pub(crate) struct ResolvedTracks {
    local: Option<HashMap<String, Duration>>,
    remote: HashMap<String, Duration>,
}

impl ResolvedTracks {
    /// Resolve local track ids via `Catalog` (if registered) and remote track
    /// ids via `actor`'s `Entities` store (only when `ctx.id_scope()` is
    /// [`IdScope::Federated`]).
    pub(crate) fn resolve(
        ctx: &Ctx,
        actor: &UserName,
        local_ids: &[&str],
        remote_ids: &[&str],
    ) -> Fallible<Self> {
        let local = if let Some(catalog) = ctx.ports().get::<dyn Catalog>() {
            let unique = dedup(local_ids);
            let mut map = HashMap::with_capacity(unique.len());
            for chunk in unique.chunks(MAX_PAGE_LIMIT) {
                for (id, dur) in catalog.track_durations(ctx, chunk)? {
                    map.insert(id, dur);
                }
            }
            Some(map)
        } else {
            None
        };

        let mut remote = HashMap::new();
        if ctx.id_scope() == IdScope::Federated
            && !remote_ids.is_empty()
            && let Some(entities) = ctx.ports().get::<dyn Entities>()
        {
            let unique = dedup(remote_ids);
            for chunk in unique.chunks(MAX_PAGE_LIMIT) {
                let outcomes = entities.resolve_stored(ctx, actor, EntityKind::Track, chunk)?;
                for (&id, outcome) in chunk.iter().zip(outcomes) {
                    if matches!(outcome, Resolved::Present(_) | Resolved::Unavailable { .. }) {
                        let dur = Duration::from_millis(outcome.duration_ms().unwrap_or(0));
                        remote.insert(id.to_owned(), dur);
                    }
                }
            }
        }

        Ok(Self { local, remote })
    }

    /// Resolve a single entry slice for one playlist owned by `owner`.
    pub(crate) fn resolve_single(
        ctx: &Ctx,
        actor: &UserName,
        owner: &str,
        ids: &[&str],
    ) -> Fallible<(Self, bool)> {
        let allow_remote = can_see_remote(ctx, owner, actor);
        let mut local_refs = Vec::new();
        let mut remote_refs = Vec::new();
        for &id in ids {
            if is_remote_id(id) {
                if allow_remote {
                    remote_refs.push(id);
                }
            } else {
                local_refs.push(id);
            }
        }
        Ok((
            Self::resolve(ctx, actor, &local_refs, &remote_refs)?,
            allow_remote,
        ))
    }

    fn duration_of(&self, id: &str, allow_remote: bool) -> Option<Duration> {
        if is_remote_id(id) {
            if allow_remote {
                self.remote.get(id).copied()
            } else {
                None
            }
        } else if let Some(ref map) = self.local {
            map.get(id).copied()
        } else {
            Some(Duration::ZERO)
        }
    }

    /// Tally visible `(song_count, duration)` from `(track_id, occurrences)` pairs.
    pub(crate) fn tally(&self, counts: &[(String, u64)], allow_remote: bool) -> (u64, Duration) {
        let mut live_count = 0u64;
        let mut total = Duration::ZERO;
        for (id, occurrences) in counts {
            if let Some(dur) = self.duration_of(id, allow_remote) {
                live_count = live_count.saturating_add(*occurrences);
                let repeats = u32::try_from(*occurrences).unwrap_or(u32::MAX);
                total = total.saturating_add(dur.saturating_mul(repeats));
            }
        }
        (live_count, total)
    }

    /// Filter ordered raw entries, returning visible entries, count, and duration.
    pub(crate) fn filter_entries(
        &self,
        raw: Vec<String>,
        allow_remote: bool,
    ) -> (Vec<String>, u64, Duration) {
        let mut kept = Vec::with_capacity(raw.len());
        let mut total = Duration::ZERO;
        for id in raw {
            if let Some(dur) = self.duration_of(&id, allow_remote) {
                total = total.saturating_add(dur);
                kept.push(id);
            }
        }
        let count = u64::try_from(kept.len()).unwrap_or(u64::MAX);
        (kept, count, total)
    }

    /// Build the live track-id set used to align index-based removals during edits.
    pub(crate) fn live_set(&self, raw: &[String], allow_remote: bool) -> Option<HashSet<String>> {
        if !allow_remote && self.local.is_none() && !raw.iter().any(|id| is_remote_id(id)) {
            return None;
        }
        let set = raw
            .iter()
            .filter(|id| self.duration_of(id, allow_remote).is_some())
            .cloned()
            .collect();
        Some(set)
    }
}

fn dedup<'a>(ids: &[&'a str]) -> Vec<&'a str> {
    let mut unique = Vec::with_capacity(ids.len());
    let mut seen = HashSet::with_capacity(ids.len());
    for &id in ids {
        if seen.insert(id) {
            unique.push(id);
        }
    }
    unique
}
