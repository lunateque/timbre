//! Folder-tree browsing endpoints (`GET /api/v1/folders`, `/api/v1/folders/{id}`).

use crate::support::{ApiError, blocking_response, cursor_for_offset, path_param};
use timbre_edge_api::convert::{folder_wire, library_root_wire, page_wire};
use timbre_edge_api::envelope::json_ok;
use timbre_edge_api::params;
use timbre_kernel::folders::{Folders, Versioned};
use timbre_kernel::http::{Request, Response};
use timbre_kernel::{BoxFuture, Ctx, Fallible, MAX_PAGE_LIMIT, PageRequest};

/// `GET /api/v1/folders`.
pub(crate) fn roots(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_response(ctx, req, |ctx, req| {
        let folders = ctx
            .ports()
            .get::<dyn Folders>()
            .ok_or_else(|| ApiError::unavailable("Folders service is not available."))?;
        let (offset, limit) = params::page_params(req, MAX_PAGE_LIMIT)?;
        let cursor = cursor_for_offset(offset);
        let page = folders.roots(
            ctx,
            PageRequest {
                limit,
                cursor: cursor.as_ref(),
            },
        )?;
        Ok(json_ok(&page_wire(page, offset, limit, library_root_wire)))
    })
}

/// `GET /api/v1/folders/{id}`.
pub(crate) fn folder(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_response(ctx, req, |ctx, req| {
        let folders = ctx
            .ports()
            .get::<dyn Folders>()
            .ok_or_else(|| ApiError::unavailable("Folders service is not available."))?;
        let id = path_param(req, "id")?;
        let (offset, limit) = params::page_params(req, MAX_PAGE_LIMIT)?;
        let if_modified_since = params::opt_u64(req, "if_modified_since")?;
        let cursor = cursor_for_offset(offset);
        match folders.folder(
            ctx,
            id,
            if_modified_since,
            PageRequest {
                limit,
                cursor: cursor.as_ref(),
            },
        )? {
            Versioned::NotModified => Ok(Response::new(304)
                .with_header("cache-control", b"no-store")
                .with_header("x-content-type-options", b"nosniff")),
            Versioned::Changed { version, value } => {
                Ok(json_ok(&folder_wire(value, version, offset, limit)))
            }
        }
    })
}
