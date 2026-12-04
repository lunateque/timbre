//! Legacy Subsonic HTTP routes: `search2`, `getAlbumList`, and `getStarred`.

use crate::album_list::get_album_list;
use crate::log_events;
use timbre_edge_subsonic::convert::{album_to_legacy_child, artist_to_legacy, track_to_child};
use timbre_edge_subsonic::enrich::Enrichment;
use timbre_edge_subsonic::format::{respond, respond_error};
use timbre_edge_subsonic::model::{Payload, SearchResult2Wire, StarredLegacyWire};
use timbre_edge_subsonic::{LISTEN, auth, error, params};
use timbre_kernel::activity::{Activity, ItemKind};
use timbre_kernel::catalog::{Album, Artist, Catalog, SearchWindow, SearchWindows, Track};
use timbre_kernel::guard::Guard;
use timbre_kernel::http::{Method, Request, Response};
use timbre_kernel::identity::UserName;
use timbre_kernel::{
    BoxFuture, Ctx, Cursor, Fallible, MAX_PAGE_LIMIT, PageRequest, Registry, RouteHandler, log,
};

/// Default result count per category in `search2`.
const DEFAULT_SEARCH_COUNT: usize = 20;
/// Upper bound on cursor pages walked when listing a user's starred items
/// (40 * 500 = 20,000 items, aligned with `subsonic`).
const MAX_STARRED_PAGES: usize = 40;

const fn legacy_guard() -> Guard {
    Guard::Requires {
        permission: LISTEN,
        extract: auth::extract_credential,
        deny: auth::deny,
        form_credentials: true,
    }
}

/// Register the legacy `search2`, `getAlbumList`, and `getStarred` routes.
pub(crate) fn register(registry: &mut Registry) -> Fallible {
    let routes: [(&'static str, RouteHandler); 6] = [
        ("/rest/search2", search2),
        ("/rest/search2.view", search2),
        ("/rest/getAlbumList", get_album_list),
        ("/rest/getAlbumList.view", get_album_list),
        ("/rest/getStarred", get_starred),
        ("/rest/getStarred.view", get_starred),
    ];
    for (pattern, handler) in routes {
        registry.route(Method::Get, pattern, legacy_guard(), handler)?;
        registry.route(Method::Post, pattern, legacy_guard(), handler)?;
    }
    Ok(())
}

fn search2(ctx: Ctx, request: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let Some(user) = ctx.principal().map(|principal| principal.user().clone()) else {
            return Ok(forbidden(&ctx, &request));
        };
        let Ok(query) = params::bounded_query(&request, "query") else {
            return Ok(invalid_param(&ctx, &request, "query"));
        };
        let query = query.unwrap_or("").to_owned();
        let Ok(artist_count) = params::clamped_size(&request, "artistCount", DEFAULT_SEARCH_COUNT)
        else {
            return Ok(invalid_param(&ctx, &request, "artistCount"));
        };
        let Ok(artist_offset) = params::bounded_offset(&request, "artistOffset") else {
            return Ok(invalid_param(&ctx, &request, "artistOffset"));
        };
        let Ok(album_count) = params::clamped_size(&request, "albumCount", DEFAULT_SEARCH_COUNT)
        else {
            return Ok(invalid_param(&ctx, &request, "albumCount"));
        };
        let Ok(album_offset) = params::bounded_offset(&request, "albumOffset") else {
            return Ok(invalid_param(&ctx, &request, "albumOffset"));
        };
        let Ok(song_count) = params::clamped_size(&request, "songCount", DEFAULT_SEARCH_COUNT)
        else {
            return Ok(invalid_param(&ctx, &request, "songCount"));
        };
        let Ok(song_offset) = params::bounded_offset(&request, "songOffset") else {
            return Ok(invalid_param(&ctx, &request, "songOffset"));
        };
        let Some(catalog) = ctx.ports().get::<dyn Catalog>() else {
            return Ok(not_available(&ctx, &request));
        };
        let append_version = append_album_version(&ctx);
        let windows = SearchWindows {
            artists: SearchWindow {
                count: artist_count,
                offset: artist_offset,
            },
            albums: SearchWindow {
                count: album_count,
                offset: album_offset,
            },
            tracks: SearchWindow {
                count: song_count,
                offset: song_offset,
            },
        };
        let worker = ctx.clone();
        let outcome = ctx
            .blocking(move || -> Fallible<Payload> {
                let results = catalog.search(&worker, &query, windows)?;
                let artist_ids: Vec<&str> = results
                    .artists
                    .items
                    .iter()
                    .map(|artist| artist.id.as_str())
                    .collect();
                let album_ids: Vec<&str> = results
                    .albums
                    .items
                    .iter()
                    .map(|album| album.id.as_str())
                    .collect();
                let track_ids: Vec<&str> = results
                    .tracks
                    .items
                    .iter()
                    .map(|track| track.id.as_str())
                    .collect();
                let artist_enrich = Enrichment::for_artists(&worker, &user, &artist_ids)?;
                let album_enrich = Enrichment::for_albums(&worker, &user, &album_ids)?;
                let track_enrich = Enrichment::for_tracks(&worker, &user, &track_ids)?;
                let artist = results
                    .artists
                    .items
                    .iter()
                    .map(|item| artist_to_legacy(item, &artist_enrich))
                    .collect();
                let album = results
                    .albums
                    .items
                    .iter()
                    .map(|item| album_to_legacy_child(item, &album_enrich, append_version))
                    .collect();
                let song = results
                    .tracks
                    .items
                    .iter()
                    .map(|item| track_to_child(item, &track_enrich))
                    .collect();
                Ok(Payload::SearchResult2(SearchResult2Wire {
                    artist,
                    album,
                    song,
                }))
            })
            .await;
        Ok(finish_payload(&ctx, &request, outcome))
    })
}

fn get_starred(ctx: Ctx, request: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let Some(user) = ctx.principal().map(|principal| principal.user().clone()) else {
            return Ok(forbidden(&ctx, &request));
        };
        let Some(catalog) = ctx.ports().get::<dyn Catalog>() else {
            return Ok(not_available(&ctx, &request));
        };
        let append_version = append_album_version(&ctx);
        let worker = ctx.clone();
        let outcome = ctx
            .blocking(move || -> Fallible<Payload> {
                let Some(activity) = worker.ports().get::<dyn Activity>() else {
                    return Ok(Payload::Starred(StarredLegacyWire {
                        artist: Vec::new(),
                        album: Vec::new(),
                        song: Vec::new(),
                    }));
                };
                let artist_ids =
                    collect_starred_ids(&worker, activity.as_ref(), &user, ItemKind::Artist)?;
                let album_ids =
                    collect_starred_ids(&worker, activity.as_ref(), &user, ItemKind::Album)?;
                let track_ids =
                    collect_starred_ids(&worker, activity.as_ref(), &user, ItemKind::Track)?;
                let artists = hydrate_artists(&worker, catalog.as_ref(), &artist_ids)?;
                let albums = hydrate_albums(&worker, catalog.as_ref(), &album_ids)?;
                let tracks = hydrate_tracks(&worker, catalog.as_ref(), &track_ids)?;
                let live_artist_ids: Vec<&str> = artists.iter().map(|a| a.id.as_str()).collect();
                let live_album_ids: Vec<&str> = albums.iter().map(|a| a.id.as_str()).collect();
                let live_track_ids: Vec<&str> = tracks.iter().map(|t| t.id.as_str()).collect();
                let artist_enrich = Enrichment::for_artists(&worker, &user, &live_artist_ids)?;
                let album_enrich = Enrichment::for_albums(&worker, &user, &live_album_ids)?;
                let track_enrich = Enrichment::for_tracks(&worker, &user, &live_track_ids)?;
                let artist = artists
                    .iter()
                    .map(|item| artist_to_legacy(item, &artist_enrich))
                    .collect();
                let album = albums
                    .iter()
                    .map(|item| album_to_legacy_child(item, &album_enrich, append_version))
                    .collect();
                let song = tracks
                    .iter()
                    .map(|item| track_to_child(item, &track_enrich))
                    .collect();
                Ok(Payload::Starred(StarredLegacyWire {
                    artist,
                    album,
                    song,
                }))
            })
            .await;
        Ok(finish_payload(&ctx, &request, outcome))
    })
}

fn collect_starred_ids(
    ctx: &Ctx,
    activity: &dyn Activity,
    user: &UserName,
    kind: ItemKind,
) -> Fallible<Vec<String>> {
    let mut out = Vec::new();
    let mut cursor: Option<Cursor> = None;
    for _ in 0..MAX_STARRED_PAGES {
        let page = activity.starred(
            ctx,
            user,
            kind,
            PageRequest {
                limit: MAX_PAGE_LIMIT,
                cursor: cursor.as_ref(),
            },
        )?;
        out.extend(page.items.into_iter().map(|item| item.id));
        match page.next {
            Some(next) => cursor = Some(next),
            None => break,
        }
    }
    Ok(out)
}

fn hydrate_artists(ctx: &Ctx, catalog: &dyn Catalog, ids: &[String]) -> Fallible<Vec<Artist>> {
    let mut out = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(MAX_PAGE_LIMIT) {
        let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
        let page = catalog.artists_by_ids(
            ctx,
            &refs,
            PageRequest {
                limit: MAX_PAGE_LIMIT,
                cursor: None,
            },
        )?;
        out.extend(page.items);
    }
    Ok(out)
}

pub(crate) fn hydrate_albums(
    ctx: &Ctx,
    catalog: &dyn Catalog,
    ids: &[String],
) -> Fallible<Vec<Album>> {
    let mut out = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(MAX_PAGE_LIMIT) {
        let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
        let page = catalog.albums_by_ids(
            ctx,
            &refs,
            PageRequest {
                limit: MAX_PAGE_LIMIT,
                cursor: None,
            },
        )?;
        out.extend(page.items);
    }
    Ok(out)
}

fn hydrate_tracks(ctx: &Ctx, catalog: &dyn Catalog, ids: &[String]) -> Fallible<Vec<Track>> {
    let mut out = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(MAX_PAGE_LIMIT) {
        let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
        let page = catalog.tracks(
            ctx,
            &refs,
            PageRequest {
                limit: MAX_PAGE_LIMIT,
                cursor: None,
            },
        )?;
        out.extend(page.items);
    }
    Ok(out)
}

pub(crate) fn append_album_version(ctx: &Ctx) -> bool {
    crate::state(ctx).is_ok_and(|holder| holder.module().append_album_version())
}

pub(crate) fn forbidden(ctx: &Ctx, request: &Request) -> Response {
    respond_error(
        ctx,
        request,
        error::FORBIDDEN,
        "User is not authorized for the given operation.",
    )
}

pub(crate) fn not_available(ctx: &Ctx, request: &Request) -> Response {
    respond_error(ctx, request, error::GENERIC, error::NOT_AVAILABLE_MESSAGE)
}

pub(crate) fn invalid_param(ctx: &Ctx, request: &Request, name: &str) -> Response {
    respond_error(
        ctx,
        request,
        error::MISSING_PARAM,
        &format!("Parameter '{name}' is invalid."),
    )
}

pub(crate) fn finish_payload(
    ctx: &Ctx,
    request: &Request,
    outcome: Fallible<Fallible<Payload>>,
) -> Response {
    match outcome.and_then(std::convert::identity) {
        Ok(payload) => respond(ctx, request, payload),
        Err(failure) => {
            if failure.status() >= 500 {
                log!(
                    ctx,
                    warn,
                    log_events::ROUTE_FAILED,
                    path = request.path.as_str(),
                    code = failure.code().as_str()
                );
            }
            let (code, message) = error::from_failure(&*failure);
            respond_error(ctx, request, code, &message)
        }
    }
}
