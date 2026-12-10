//! Multi-domain delta sync endpoint (`GET /api/v1/sync`).

use crate::support::{ApiError, actor, scoped_blocking_response};
use timbre_edge_api::convert::{activity_sync_wire, catalog_sync_wire, playlist_sync_wire};
use timbre_edge_api::envelope::json_ok;
use timbre_edge_api::model_entities::entity_sync_wire;
use timbre_edge_api::model_sync::SyncResponseWire;
use timbre_edge_api::params;
use timbre_kernel::activity::Activity;
use timbre_kernel::catalog::Catalog;
use timbre_kernel::entities::Entities;
use timbre_kernel::http::{Request, Response};
use timbre_kernel::playlists::Playlists;
use timbre_kernel::{BoxFuture, Ctx, Fallible, IdScope, MAX_PAGE_LIMIT, SyncCursor};

/// `GET /api/v1/sync`.
///
/// When none of `catalog_since`, `playlists_since`, or `activity_since` are
/// supplied, syncs every registered domain from [`SyncCursor::START`] (`"0"`).
/// When any subset is supplied, syncs only the requested domains and returns
/// `501 api.unavailable` if an explicitly requested domain's port is not
/// registered.
pub(crate) fn sync(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    scoped_blocking_response(ctx, req, true, |ctx, req| {
        let user = actor(ctx)?;
        let catalog_since = params::opt_sync_cursor(req, "catalog_since")?;
        let playlists_since = params::opt_sync_cursor(req, "playlists_since")?;
        let activity_since = params::opt_sync_cursor(req, "activity_since")?;
        let entities_since = params::opt_sync_cursor(req, "entities_since")?;
        let limit = params::opt_usize(req, "limit")?.unwrap_or(MAX_PAGE_LIMIT);
        if limit == 0 || limit > MAX_PAGE_LIMIT {
            return Err(ApiError::invalid_param(
                "Query parameter `limit` must be between 1 and the maximum page size.",
            ));
        }

        let explicit = catalog_since.is_some()
            || playlists_since.is_some()
            || activity_since.is_some()
            || entities_since.is_some();

        let catalog = match (catalog_since, ctx.ports().get::<dyn Catalog>()) {
            (Some(cursor), Some(port)) => {
                Some(catalog_sync_wire(port.sync_since(ctx, cursor, limit)?))
            }
            (Some(_), None) => {
                return Err(ApiError::unavailable("Catalog service is not available."));
            }
            (None, Some(port)) if !explicit => Some(catalog_sync_wire(port.sync_since(
                ctx,
                SyncCursor::START,
                limit,
            )?)),
            (None, _) => None,
        };

        let playlists = match (playlists_since, ctx.ports().get::<dyn Playlists>()) {
            (Some(cursor), Some(port)) => Some(playlist_sync_wire(
                port.sync_since(ctx, &user, cursor, limit)?,
            )),
            (Some(_), None) => {
                return Err(ApiError::unavailable("Playlists service is not available."));
            }
            (None, Some(port)) if !explicit => Some(playlist_sync_wire(port.sync_since(
                ctx,
                &user,
                SyncCursor::START,
                limit,
            )?)),
            (None, _) => None,
        };

        let activity = match (activity_since, ctx.ports().get::<dyn Activity>()) {
            (Some(cursor), Some(port)) => Some(activity_sync_wire(
                port.sync_since(ctx, &user, cursor, limit)?,
            )),
            (Some(_), None) => {
                return Err(ApiError::unavailable("Activity service is not available."));
            }
            (None, Some(port)) if !explicit => Some(activity_sync_wire(port.sync_since(
                ctx,
                &user,
                SyncCursor::START,
                limit,
            )?)),
            (None, _) => None,
        };

        let entities = match (entities_since, ctx.ports().get::<dyn Entities>()) {
            (Some(cursor), Some(port)) => Some(entity_sync_wire(
                port.sync_since(ctx, &user, cursor, limit)?,
            )),
            (Some(_), None) => {
                return Err(ApiError::unavailable("Entities service is not available."));
            }
            (None, Some(port)) if !explicit && ctx.id_scope() == IdScope::Federated => Some(
                entity_sync_wire(port.sync_since(ctx, &user, SyncCursor::START, limit)?),
            ),
            (None, _) => None,
        };

        Ok(json_ok(&SyncResponseWire {
            catalog,
            playlists,
            activity,
            entities,
        }))
    })
}
