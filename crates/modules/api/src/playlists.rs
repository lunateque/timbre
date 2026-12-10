//! Playlist CRUD and optimistic-concurrency PATCH endpoints.

use crate::entities::materialize_remote_ids;
use crate::support::{
    ApiError, actor, async_scoped_response, cursor_for_offset, path_param, run_blocking,
    scoped_blocking_response,
};
use timbre_edge_api::convert::{page_wire, playlist_summary_wire};
use timbre_edge_api::envelope::{PatchField, json_created, json_ok, no_content, parse_json_body};
use timbre_edge_api::model_activity::{
    CreatePlaylistRequest, PlaylistDetailWire, UpdatePlaylistRequest,
};
use timbre_edge_api::params;
use timbre_edge_api::time::from_unix_ms;
use timbre_kernel::entity::{EntityKind, Retention};
use timbre_kernel::http::{Request, Response};
use timbre_kernel::identity::UserName;
use timbre_kernel::playlists::{CreatePlaylist, Playlists, UpdatePlaylist};
use timbre_kernel::{BoxFuture, Ctx, Fallible, MAX_PAGE_LIMIT, PageRequest};

/// `GET /api/v1/playlists`.
pub(crate) fn list(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    scoped_blocking_response(ctx, req, true, |ctx, req| {
        let user = actor(ctx)?;
        let playlists = ctx
            .ports()
            .get::<dyn Playlists>()
            .ok_or_else(|| ApiError::unavailable("Playlists service is not available."))?;
        let (offset, limit) = params::page_params(req, MAX_PAGE_LIMIT)?;
        let owner = match params::opt_str(req, "owner")? {
            Some(raw) => Some(
                UserName::normalize(raw)
                    .map_err(|_| ApiError::invalid_param("Invalid `owner` username."))?,
            ),
            None => None,
        };
        let cursor = cursor_for_offset(offset);
        let page = playlists.list(
            ctx,
            &user,
            owner.as_ref(),
            PageRequest {
                limit,
                cursor: cursor.as_ref(),
            },
        )?;
        Ok(json_ok(&page_wire(
            page,
            offset,
            limit,
            playlist_summary_wire,
        )))
    })
}

/// `POST /api/v1/playlists`.
pub(crate) fn create(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    async_scoped_response(ctx, req, false, |ctx, req| async move {
        let user = actor(&ctx)?;
        let playlists = ctx
            .ports()
            .get::<dyn Playlists>()
            .ok_or_else(|| ApiError::unavailable("Playlists service is not available."))?;
        let body: CreatePlaylistRequest = parse_json_body(&req)?;
        let refs: Vec<&str> = body.track_ids.iter().map(String::as_str).collect();
        materialize_remote_ids(&ctx, &user, EntityKind::Track, &refs, Retention::Durable).await?;
        let work_ctx = ctx.clone();
        run_blocking(&ctx, move || {
            let tracks: Vec<&str> = body.track_ids.iter().map(String::as_str).collect();
            let created = playlists.create(
                &work_ctx,
                &user,
                &CreatePlaylist {
                    name: &body.name,
                    comment: body.comment.as_deref(),
                    public: body.public,
                    tracks: &tracks,
                },
            )?;
            Ok(json_created(&playlist_summary_wire(created)))
        })
        .await
    })
}

/// `GET /api/v1/playlists/{id}`.
pub(crate) fn get(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    scoped_blocking_response(ctx, req, true, |ctx, req| {
        let user = actor(ctx)?;
        let playlists = ctx
            .ports()
            .get::<dyn Playlists>()
            .ok_or_else(|| ApiError::unavailable("Playlists service is not available."))?;
        let id = path_param(req, "id")?;
        let (offset, limit) = params::page_params(req, MAX_PAGE_LIMIT)?;
        let cursor = cursor_for_offset(offset);
        let detail = playlists.get(
            ctx,
            &user,
            id,
            PageRequest {
                limit,
                cursor: cursor.as_ref(),
            },
        )?;
        Ok(json_ok(&PlaylistDetailWire {
            playlist: playlist_summary_wire(detail.summary),
            track_ids: page_wire(detail.entries, offset, limit, |id| id),
        }))
    })
}

/// `PATCH /api/v1/playlists/{id}`.
pub(crate) fn update(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    async_scoped_response(ctx, req, false, |ctx, req| async move {
        let user = actor(&ctx)?;
        let playlists = ctx
            .ports()
            .get::<dyn Playlists>()
            .ok_or_else(|| ApiError::unavailable("Playlists service is not available."))?;
        let id = path_param(&req, "id")?.to_owned();
        let body: UpdatePlaylistRequest = parse_json_body(&req)?;
        if body.replace_track_ids.is_some()
            && (body.add_track_ids.is_some() || body.remove_indices.is_some())
        {
            return Err(ApiError::invalid_param(
                "Field `replace_track_ids` cannot be combined with `add_track_ids` or `remove_indices`.",
            ));
        }
        let expected_updated_at = match body.expected_updated_at_ms {
            Some(ms) => Some(from_unix_ms(ms).ok_or_else(|| {
                ApiError::invalid_param("Invalid `expected_updated_at_ms` timestamp.")
            })?),
            None => None,
        };
        let to_materialize: Vec<&str> = body
            .replace_track_ids
            .as_deref()
            .or(body.add_track_ids.as_deref())
            .map_or_default(|list| list.iter().map(String::as_str).collect());
        if !to_materialize.is_empty() {
            materialize_remote_ids(
                &ctx,
                &user,
                EntityKind::Track,
                &to_materialize,
                Retention::Durable,
            )
            .await?;
        }
        let work_ctx = ctx.clone();
        run_blocking(&ctx, move || {
            let comment = match &body.comment {
                PatchField::Unchanged => None,
                PatchField::Clear => Some(None),
                PatchField::Set(text) => Some(Some(text.as_str())),
            };
            let replace_refs: Option<Vec<&str>> = body
                .replace_track_ids
                .as_ref()
                .map(|list| list.iter().map(String::as_str).collect());
            let add_refs: Vec<&str> = body
                .add_track_ids
                .as_ref()
                .map_or_default(|list| list.iter().map(String::as_str).collect());
            let remove_indices = body.remove_indices.as_deref().unwrap_or(&[]);
            let updated = playlists.update(
                &work_ctx,
                &user,
                &id,
                &UpdatePlaylist {
                    name: body.name.as_deref(),
                    comment,
                    public: body.public,
                    replace_tracks: replace_refs.as_deref(),
                    add_tracks: &add_refs,
                    remove_indices,
                    expected_updated_at,
                },
            )?;
            Ok(json_ok(&playlist_summary_wire(updated)))
        })
        .await
    })
}

/// `DELETE /api/v1/playlists/{id}`.
pub(crate) fn delete(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    scoped_blocking_response(ctx, req, false, |ctx, req| {
        let user = actor(ctx)?;
        let playlists = ctx
            .ports()
            .get::<dyn Playlists>()
            .ok_or_else(|| ApiError::unavailable("Playlists service is not available."))?;
        let id = path_param(req, "id")?;
        playlists.delete(ctx, &user, id)?;
        Ok(no_content())
    })
}
