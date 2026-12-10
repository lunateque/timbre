//! Stored remote entity lookup endpoint (`GET /api/v1/entities?ids=...`).

use crate::support::{ApiError, actor, blocking_response};
use timbre_edge_api::envelope::json_ok;
use timbre_edge_api::model_entities::{EntitiesBatchWire, entity_wire};
use timbre_edge_api::params;
use timbre_kernel::entities::Entities;
use timbre_kernel::entity::{EntityKind, Resolved};
use timbre_kernel::http::{Request, Response};
use timbre_kernel::{BoxFuture, Ctx, Fallible, MAX_PAGE_LIMIT};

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
