//! External music provider endpoints (`/api/v1/providers/...`).

use crate::providers_discovery::{kind_param, remote_ref};
use crate::support::{ApiError, actor, cursor_for_offset, path_param};
use std::sync::Arc;
use timbre_edge_api::envelope::{
    json_ok, no_content, parse_json_body, parse_optional_json_mutation,
};
use timbre_edge_api::model::PageWire;
use timbre_edge_api::model_providers::{
    BeginLinkRequest, CompleteLinkRequest, ProviderItemWire, ProviderSearchWire, ProvidersListWire,
    link_start_wire, provider_item_wire, provider_status_wire,
};
use timbre_edge_api::params;
use timbre_kernel::entity::{EntityKind, ProviderId};
use timbre_kernel::http::{Request, Response};
use timbre_kernel::providers::{CollectionKind, Providers, SearchQuery};
use timbre_kernel::{BoxFuture, Ctx, Fallible, PageRequest};

const DEFAULT_PROVIDER_PAGE: usize = 50;

/// `?kind=track,album` as a list; absent means every kind.
fn search_kinds(req: &Request) -> Result<Vec<EntityKind>, ApiError> {
    let Some(raw) = params::bounded_str(req, "kind")? else {
        return Ok(Vec::new());
    };
    raw.split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| {
            EntityKind::from_label(part)
                .ok_or_else(|| ApiError::invalid_param("Unknown entity kind."))
        })
        .collect()
}

fn require_providers(ctx: &Ctx) -> Result<Arc<dyn Providers>, ApiError> {
    ctx.ports()
        .get::<dyn Providers>()
        .ok_or_else(|| ApiError::unavailable("External providers service is not available."))
}

fn parse_provider_param(req: &Request) -> Result<ProviderId, ApiError> {
    let raw = path_param(req, "provider")?;
    ProviderId::parse(raw).map_err(|_| ApiError::invalid_param("Invalid provider identifier."))
}

/// `GET /api/v1/providers`.
pub(crate) fn list(ctx: Ctx, _req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let user = match actor(&ctx) {
            Ok(user) => user,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let providers = match require_providers(&ctx) {
            Ok(p) => p,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        match providers.status(&ctx, &user).await {
            Ok(list) => {
                let mut entries: Vec<_> = list.into_iter().map(provider_status_wire).collect();
                crate::providers_setup::merge_setup(&ctx, &mut entries).await;
                Ok(json_ok(&ProvidersListWire { providers: entries }))
            }
            Err(err) => Ok(ApiError::Domain(err).into_response(&ctx)),
        }
    })
}

/// `POST /api/v1/providers/{provider}/link` (also `/auth/start`).
pub(crate) fn begin_link(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let user = match actor(&ctx) {
            Ok(user) => user,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let provider = match parse_provider_param(&req) {
            Ok(p) => p,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let body: BeginLinkRequest = match parse_optional_json_mutation(&req) {
            Ok(body) => body,
            Err(err) => return Ok(ApiError::from(err).into_response(&ctx)),
        };
        let providers = match require_providers(&ctx) {
            Ok(p) => p,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        match providers
            .begin_link(
                &ctx,
                &user,
                &provider,
                body.method.as_deref(),
                body.redirect_uri.as_deref(),
            )
            .await
        {
            Ok(start) => Ok(json_ok(&link_start_wire(start))),
            Err(err) => Ok(ApiError::Domain(err).into_response(&ctx)),
        }
    })
}

/// `POST /api/v1/providers/{provider}/link/complete` (also `/auth/complete`).
///
/// A device flow that is still waiting answers `409` `plugin.auth_pending`
/// or `plugin.auth_slow_down` with `error.retry_after_secs`.
pub(crate) fn complete_link(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let user = match actor(&ctx) {
            Ok(user) => user,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let provider = match parse_provider_param(&req) {
            Ok(p) => p,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let body: CompleteLinkRequest = match parse_json_body(&req) {
            Ok(body) => body,
            Err(err) => return Ok(ApiError::from(err).into_response(&ctx)),
        };
        if body.secret.is_empty() {
            return Ok(
                ApiError::invalid_param("Field `secret` must not be empty.").into_response(&ctx)
            );
        }
        let providers = match require_providers(&ctx) {
            Ok(p) => p,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        match providers
            .complete_link(&ctx, &user, &provider, body.into_kernel())
            .await
        {
            Ok(status) => Ok(json_ok(&provider_status_wire(status))),
            Err(err) => {
                match crate::providers_setup::pending_link_response(&ctx, &provider, &*err).await {
                    Some(pending) => Ok(pending),
                    None => Ok(ApiError::Domain(err).into_response(&ctx)),
                }
            }
        }
    })
}

/// `DELETE /api/v1/providers/{provider}`.
pub(crate) fn unlink(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let user = match actor(&ctx) {
            Ok(user) => user,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let provider = match parse_provider_param(&req) {
            Ok(p) => p,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let providers = match require_providers(&ctx) {
            Ok(p) => p,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        match providers.unlink(&ctx, &user, &provider).await {
            Ok(()) => Ok(no_content()),
            Err(err) => Ok(ApiError::Domain(err).into_response(&ctx)),
        }
    })
}

/// `GET /api/v1/providers/{provider}/search`.
pub(crate) fn search(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let user = match actor(&ctx) {
            Ok(user) => user,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let provider = match parse_provider_param(&req) {
            Ok(p) => p,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let query = match params::bounded_str(&req, "q") {
            Ok(Some(q)) if !q.trim().is_empty() => q.to_owned(),
            Ok(_) => {
                return Ok(
                    ApiError::invalid_param("Query parameter `q` is required.").into_response(&ctx)
                );
            }
            Err(err) => return Ok(ApiError::from(err).into_response(&ctx)),
        };
        let kinds = match search_kinds(&req) {
            Ok(k) => k,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let (offset, limit) = match params::page_params(&req, DEFAULT_PROVIDER_PAGE) {
            Ok(p) => p,
            Err(err) => return Ok(ApiError::from(err).into_response(&ctx)),
        };
        let providers = match require_providers(&ctx) {
            Ok(p) => p,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let query = SearchQuery { text: query, kinds };
        match providers
            .search(&ctx, &user, &provider, query, limit, offset)
            .await
        {
            Ok(page) => {
                let next_cursor = page.items.next.map(|c| c.as_str().to_owned());
                let has_more = next_cursor.is_some();
                Ok(json_ok(&ProviderSearchWire {
                    items: page
                        .items
                        .items
                        .into_iter()
                        .map(provider_item_wire)
                        .collect(),
                    offset,
                    limit,
                    has_more,
                    next_cursor,
                    degraded: page.degraded,
                }))
            }
            Err(err) => Ok(ApiError::Domain(err).into_response(&ctx)),
        }
    })
}

/// `GET /api/v1/providers/{provider}/collections`.
pub(crate) fn collections(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let user = match actor(&ctx) {
            Ok(user) => user,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let provider = match parse_provider_param(&req) {
            Ok(p) => p,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let (offset, limit) = match params::page_params(&req, DEFAULT_PROVIDER_PAGE) {
            Ok(p) => p,
            Err(err) => return Ok(ApiError::from(err).into_response(&ctx)),
        };
        let providers = match require_providers(&ctx) {
            Ok(p) => p,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let kind = match params::bounded_str(&req, "kind") {
            Ok(None) => CollectionKind::Playlists,
            Ok(Some(raw)) => match CollectionKind::parse(raw) {
                Some(kind) => kind,
                None => {
                    return Ok(
                        ApiError::invalid_param("Unknown collection kind.").into_response(&ctx)
                    );
                }
            },
            Err(err) => return Ok(ApiError::from(err).into_response(&ctx)),
        };
        let cursor = cursor_for_offset(offset);
        let page_req = PageRequest {
            limit,
            cursor: cursor.as_ref(),
        };
        match providers
            .collections(&ctx, &user, &provider, kind, page_req)
            .await
        {
            Ok(page) => Ok(render_page(page, offset, limit)),
            Err(err) => Ok(ApiError::Domain(err).into_response(&ctx)),
        }
    })
}

/// `GET /api/v1/providers/{provider}/collections/{id}/items`.
pub(crate) fn collection_items(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let user = match actor(&ctx) {
            Ok(user) => user,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let provider = match parse_provider_param(&req) {
            Ok(p) => p,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let raw_id = match path_param(&req, "id") {
            Ok(id) => id,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let collection = match kind_param(&req, EntityKind::Playlist).and_then(|kind| {
            if matches!(kind, EntityKind::Playlist | EntityKind::Album) {
                remote_ref(&provider, raw_id, kind)
            } else {
                Err(ApiError::invalid_param(
                    "Collections are playlists or albums.",
                ))
            }
        }) {
            Ok(r) => r,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let (offset, limit) = match params::page_params(&req, DEFAULT_PROVIDER_PAGE) {
            Ok(p) => p,
            Err(err) => return Ok(ApiError::from(err).into_response(&ctx)),
        };
        let providers = match require_providers(&ctx) {
            Ok(p) => p,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let cursor = cursor_for_offset(offset);
        let page_req = PageRequest {
            limit,
            cursor: cursor.as_ref(),
        };
        match providers
            .collection_items(&ctx, &user, collection, page_req)
            .await
        {
            Ok(page) => Ok(render_page(page, offset, limit)),
            Err(err) => Ok(ApiError::Domain(err).into_response(&ctx)),
        }
    })
}

fn render_page(
    page: timbre_kernel::Page<timbre_kernel::providers::ProviderItem>,
    offset: usize,
    limit: usize,
) -> Response {
    let next_cursor = page.next.map(|c| c.as_str().to_owned());
    let has_more = next_cursor.is_some();
    let items: Vec<ProviderItemWire> = page.items.into_iter().map(provider_item_wire).collect();
    json_ok(&PageWire {
        items,
        offset,
        limit,
        has_more,
        next_cursor,
    })
}
