//! Stored remote entity lookup endpoint (`GET /api/v1/entities?ids=...`) and
//! pre-write remote entity materialization helpers.

use crate::support::{ApiError, actor, blocking_response};
use std::collections::HashSet;
use timbre_edge_api::envelope::json_ok;
use timbre_edge_api::model_entities::{EntitiesBatchWire, entity_wire};
use timbre_edge_api::params;
use timbre_kernel::activity::ItemKind;
use timbre_kernel::clock::now_unix_millis;
use timbre_kernel::entities::Entities;
use timbre_kernel::entity::{EntityKind, EntityRef, Resolved, Retention};
use timbre_kernel::http::{Request, Response};
use timbre_kernel::identity::UserName;
use timbre_kernel::{BoxFuture, Ctx, Fallible, IdScope, MAX_PAGE_LIMIT};

/// Default retention window (30 days) for transient activity references.
const TRANSIENT_RETENTION_MS: u64 = 30 * 24 * 60 * 60 * 1_000;
/// Upper bound on distinct remote ids materialized in a single request.
const MAX_MATERIALIZE_REFS: usize = 10_000;

/// Compute a 30-day [`Retention::Transient`] policy anchored at the current clock.
pub(crate) fn transient_retention() -> Retention {
    let now_ms = u64::try_from(now_unix_millis().max(0)).unwrap_or(0);
    Retention::Transient {
        retain_until_ms: now_ms.saturating_add(TRANSIENT_RETENTION_MS),
    }
}

/// Map an activity [`ItemKind`] to the corresponding canonical [`EntityKind`].
pub(crate) const fn item_kind_to_entity_kind(kind: ItemKind) -> EntityKind {
    match kind {
        ItemKind::Track => EntityKind::Track,
        ItemKind::Album => EntityKind::Album,
        ItemKind::Artist => EntityKind::Artist,
    }
}

/// Materialize any remote (`<provider>~<native>`) wire ids in `ids` before a
/// blocking `activity` or `playlists` write.
///
/// Under [`IdScope::LocalOnly`] this is a no-op so downstream ports reject
/// remote ids without touching `entities`.
pub(crate) async fn materialize_remote_ids(
    ctx: &Ctx,
    user: &UserName,
    kind: EntityKind,
    ids: &[&str],
    retention: Retention,
) -> Result<(), ApiError> {
    if ctx.id_scope() != IdScope::Federated {
        return Ok(());
    }
    let mut seen: HashSet<&str> = HashSet::new();
    let mut refs: Vec<EntityRef> = Vec::new();
    for &raw in ids {
        if !raw.contains('~') || !seen.insert(raw) {
            continue;
        }
        let parsed = EntityRef::parse_wire(kind, raw)
            .map_err(|_| ApiError::invalid_param("Invalid remote entity identifier."))?;
        refs.push(parsed);
        if refs.len() > MAX_MATERIALIZE_REFS {
            return Err(ApiError::invalid_param(
                "Too many remote entity references in one request.",
            ));
        }
    }
    if refs.is_empty() {
        return Ok(());
    }
    let entities = ctx
        .ports()
        .get::<dyn Entities>()
        .ok_or_else(|| ApiError::unavailable("Entities service is not available."))?;
    for chunk in refs.chunks(MAX_PAGE_LIMIT) {
        entities
            .materialize(ctx, user, chunk.to_vec(), retention)
            .await?;
    }
    Ok(())
}

/// `GET /api/v1/entities?ids=id1,id2&kind=track`.
pub(crate) fn batch(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_response(ctx, req, |ctx, req| {
        let user = actor(ctx)?;
        let entities_port = ctx
            .ports()
            .get::<dyn Entities>()
            .ok_or_else(|| ApiError::unavailable("Entities service is not available."))?;

        let kind = match params::opt_str(req, "kind")? {
            None | Some("track") => EntityKind::Track,
            Some("album") => EntityKind::Album,
            Some("artist") => EntityKind::Artist,
            Some("playlist") => EntityKind::Playlist,
            Some(_) => {
                return Err(ApiError::invalid_param(
                    "Parameter `kind` must be `track`, `album`, `artist`, or `playlist`.",
                ));
            }
        };

        let raw_ids = params::unique_query(req, "ids")?
            .ok_or_else(|| ApiError::invalid_param("Query parameter `ids` is required."))?;
        let ids: Vec<&str> = raw_ids
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if ids.is_empty() {
            return Err(ApiError::invalid_param(
                "Query parameter `ids` must include at least one id.",
            ));
        }
        if ids.len() > MAX_PAGE_LIMIT {
            return Err(ApiError::invalid_param(
                "Query parameter `ids` exceeds the maximum page size.",
            ));
        }

        let resolved = entities_port.resolve_stored(ctx, &user, kind, &ids)?;
        let mut entities = Vec::new();
        let mut missing = Vec::new();
        for (input_id, outcome) in ids.into_iter().zip(resolved) {
            match outcome {
                Resolved::Present(entity) => entities.push(entity_wire(entity, None)),
                Resolved::Unavailable { entity, reason } => {
                    entities.push(entity_wire(entity, Some(reason)));
                }
                Resolved::Unknown => missing.push(input_id.to_owned()),
            }
        }
        Ok(json_ok(&EntitiesBatchWire { entities, missing }))
    })
}
