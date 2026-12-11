//! Local source links of a canonical entity: manual link, unlink, override
//! reset (`/api/v1/entities/{id}/links/{track}`), archiving
//! (`POST /api/v1/entities/{id}/archive`) and the local track a remote id
//! currently plays from.

use crate::support::{ApiError, actor, blocking_response, path_param};
use timbre_edge_api::envelope::json_ok;
use timbre_edge_api::model_entities::{ArchiveWire, entity_wire};
use timbre_kernel::entities::{Entities, LinkOverride};
use timbre_kernel::entity::{EntityKind, Resolved};
use timbre_kernel::http::{Request, Response};
use timbre_kernel::{BoxFuture, Ctx, Fallible};

fn entities_port(ctx: &Ctx) -> Result<std::sync::Arc<dyn Entities>, ApiError> {
    ctx.ports()
        .get::<dyn Entities>()
        .ok_or_else(|| ApiError::unavailable("Entities service is not available."))
}

fn override_link(ctx: Ctx, req: Request, action: LinkOverride) -> BoxFuture<Fallible<Response>> {
    blocking_response(ctx, req, move |ctx, req| {
        let user = actor(ctx)?;
        let entities = entities_port(ctx)?;
        let id = path_param(req, "id")?;
        let track = path_param(req, "track")?;
        entities.set_local_link(ctx, &user, id, track, action)?;
        let resolved = entities.resolve_stored(ctx, &user, EntityKind::Track, &[id])?;
        match resolved.into_iter().next() {
            Some(Resolved::Present(entity)) => Ok(json_ok(&entity_wire(entity, None))),
            Some(Resolved::Unavailable { entity, reason }) => {
                Ok(json_ok(&entity_wire(entity, Some(reason))))
            }
            Some(Resolved::Unknown) | None => Err(ApiError::not_found("Entity not found.")),
        }
    })
}

/// `PUT /api/v1/entities/{id}/links/{track}`: link a local track by hand.
pub(crate) fn pin(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    override_link(ctx, req, LinkOverride::Pin)
}

/// `DELETE /api/v1/entities/{id}/links/{track}`: unlink and keep it unlinked.
pub(crate) fn reject(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    override_link(ctx, req, LinkOverride::Reject)
}

/// `DELETE /api/v1/entities/{id}/links/{track}/override`: forget the manual decision.
pub(crate) fn reset(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    override_link(ctx, req, LinkOverride::Reset)
}

/// `POST /api/v1/entities/{id}/archive`.
pub(crate) fn archive(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let outcome = async {
            let user = actor(&ctx)?;
            let entities = entities_port(&ctx)?;
            let id = path_param(&req, "id")?;
            let done = entities.archive(&ctx, &user, id).await?;
            Ok::<_, ApiError>(json_ok(&ArchiveWire {
                id: done.canonical_id,
                track_id: done.track_id,
                bytes: done.bytes,
                reused: done.reused,
            }))
        }
        .await;
        Ok(outcome.unwrap_or_else(|err| err.into_response(&ctx)))
    })
}

/// The local track remote `id` currently plays from for the caller, if any.
pub(crate) async fn linked_local(ctx: &Ctx, id: &str) -> Option<String> {
    let entities = ctx.ports().get::<dyn Entities>()?;
    let user = ctx.principal()?.user().clone();
    let work_ctx = ctx.clone();
    let id = id.to_owned();
    ctx.blocking(move || entities.local_source(&work_ctx, &user, &id))
        .await
        .ok()?
        .ok()?
}
