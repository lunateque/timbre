//! Remote provider tracks under `[subsonic].federated`: id scoping, stored
//! entity hydration and materialization before writes.

use crate::config::Remote;
use crate::support::{SubsonicError, settings};
use std::collections::HashMap;
use timbre_edge_subsonic::convert_remote::remote_track_to_child;
use timbre_edge_subsonic::enrich::Enrichment;
use timbre_edge_subsonic::ids::{self, TrackId};
use timbre_edge_subsonic::model_media::ChildWire;
use timbre_kernel::entities::Entities;
use timbre_kernel::entity::{EntityKind, EntityRef, EntitySnapshot, Retention};
use timbre_kernel::identity::UserName;
use timbre_kernel::providers::Providers;
use timbre_kernel::{Ctx, Fallible, IdScope, MAX_PAGE_LIMIT, block_on};

/// `ctx` widened to remote ids when `[subsonic].federated` is on.
pub(crate) fn scoped(ctx: Ctx) -> Ctx {
    if settings(&ctx).remote == Remote::Off {
        ctx
    } else {
        ctx.with_id_scope(IdScope::Federated)
    }
}

pub(crate) fn federated(ctx: &Ctx) -> bool {
    ctx.id_scope() == IdScope::Federated
}

/// The id the domain ports know a wire track id by: the catalog id of
/// `tr-<raw>`, or the remote wire id itself when remote ids are in scope.
pub(crate) fn track_raw<'a>(ctx: &Ctx, wire: &'a str) -> Option<&'a str> {
    match ids::parse_track_id(wire)? {
        TrackId::Local(raw) => Some(raw),
        TrackId::Remote(remote) => federated(ctx).then_some(remote),
    }
}

pub(crate) fn is_remote_raw(raw: &str) -> bool {
    raw.contains('~')
}

/// Songs for the stored remote entities among `ids`, keyed by id; unknown
/// ids are left out.
///
/// # Errors
/// Propagates storage failures from `Entities`.
pub(crate) fn stored_children(
    ctx: &Ctx,
    user: &UserName,
    ids: &[&str],
    enrich: &Enrichment,
) -> Fallible<HashMap<String, ChildWire>> {
    let mut out = HashMap::new();
    if ids.is_empty() || !federated(ctx) {
        return Ok(out);
    }
    let Some(entities) = ctx.ports().get::<dyn Entities>() else {
        return Ok(out);
    };
    for chunk in ids.chunks(MAX_PAGE_LIMIT) {
        let outcomes = entities.resolve_stored(ctx, user, EntityKind::Track, chunk)?;
        for (&id, outcome) in chunk.iter().zip(outcomes) {
            if let Some(entity) = outcome.entity() {
                out.insert(
                    id.to_owned(),
                    remote_track_to_child(id, &entity.snapshot, enrich),
                );
            }
        }
    }
    Ok(out)
}

/// The snapshot of one remote track: stored first, then the providers'
/// in-memory cache filled by recent searches. Never touches the network.
pub(crate) fn snapshot(ctx: &Ctx, user: &UserName, raw: &str) -> Option<EntitySnapshot> {
    if !federated(ctx) {
        return None;
    }
    if let Some(entities) = ctx.ports().get::<dyn Entities>()
        && let Ok(mut outcomes) = entities.resolve_stored(ctx, user, EntityKind::Track, &[raw])
        && let Some(entity) = outcomes.pop().and_then(|o| o.entity().cloned())
    {
        return Some(entity.snapshot);
    }
    let parsed = EntityRef::parse_wire(EntityKind::Track, raw).ok()?;
    let providers = ctx.ports().get::<dyn Providers>()?;
    providers
        .cached_snapshot(user, &parsed)
        .map(|item| item.snapshot)
}

/// Store the remote tracks among `raw_ids` for `user` before a star,
/// queue or playlist write, so later listings can render them.
///
/// # Errors
/// `Entities` absent or a failed materialization.
pub(crate) fn materialize_tracks(
    ctx: &Ctx,
    user: &UserName,
    raw_ids: &[&str],
) -> Result<(), SubsonicError> {
    let mut refs: Vec<EntityRef> = Vec::new();
    for &raw in raw_ids.iter().filter(|raw| is_remote_raw(raw)) {
        let parsed = EntityRef::parse_wire(EntityKind::Track, raw)
            .map_err(|_| SubsonicError::not_found())?;
        if !refs.contains(&parsed) {
            refs.push(parsed);
        }
    }
    if refs.is_empty() {
        return Ok(());
    }
    let entities = ctx
        .ports()
        .get::<dyn Entities>()
        .ok_or_else(SubsonicError::unavailable)?;
    for chunk in refs.chunks(MAX_PAGE_LIMIT) {
        block_on(entities.materialize(ctx, user, chunk.to_vec(), Retention::Durable))?;
    }
    Ok(())
}
