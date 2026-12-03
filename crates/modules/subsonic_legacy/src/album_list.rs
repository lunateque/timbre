//! Legacy `getAlbumList` endpoint implementation.

use crate::routes::{
    append_album_version, finish_payload, forbidden, hydrate_albums, invalid_param, not_available,
};
use std::sync::Arc;
use timbre_edge_subsonic::convert::album_to_legacy_child;
use timbre_edge_subsonic::enrich::Enrichment;
use timbre_edge_subsonic::format::respond_error;
use timbre_edge_subsonic::model::{AlbumListLegacyWire, Payload};
use timbre_edge_subsonic::{error, params};
use timbre_kernel::activity::{Activity, AlbumActivityList};
use timbre_kernel::catalog::{Album, AlbumOrder, Catalog};
use timbre_kernel::http::{Request, Response};
use timbre_kernel::identity::UserName;
use timbre_kernel::{BoxFuture, Ctx, Cursor, Fallible, PageRequest};

/// Default page size in `getAlbumList`.
const DEFAULT_ALBUM_LIST_SIZE: usize = 10;

enum AlbumListKind {
    Random,
    Newest,
    Name,
    Artist,
    Year { from: u32, to: u32 },
    Genre(String),
    Activity(AlbumActivityList),
}

pub(crate) fn get_album_list(ctx: Ctx, request: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let Some(user) = ctx.principal().map(|principal| principal.user().clone()) else {
            return Ok(forbidden(&ctx, &request));
        };
        let kind = match parse_album_list_kind(&request) {
            Ok(kind) => kind,
            Err(message) => {
                return Ok(respond_error(&ctx, &request, error::MISSING_PARAM, message));
            }
        };
        let Ok(size) = params::clamped_size(&request, "size", DEFAULT_ALBUM_LIST_SIZE) else {
            return Ok(invalid_param(&ctx, &request, "size"));
        };
        let Ok(offset) = params::bounded_offset(&request, "offset") else {
            return Ok(invalid_param(&ctx, &request, "offset"));
        };
        let Some(catalog) = ctx.ports().get::<dyn Catalog>() else {
            return Ok(not_available(&ctx, &request));
        };
        let append_version = append_album_version(&ctx);
        let worker = ctx.clone();
        let outcome = ctx
            .blocking(move || -> Fallible<Payload> {
                let albums = fetch_album_list(&worker, &catalog, &user, &kind, size, offset)?;
                let album_ids: Vec<&str> = albums.iter().map(|album| album.id.as_str()).collect();
                let enrich = Enrichment::for_albums(&worker, &user, &album_ids)?;
                let wire = albums
                    .iter()
                    .map(|album| album_to_legacy_child(album, &enrich, append_version))
                    .collect();
                Ok(Payload::AlbumList(AlbumListLegacyWire { album: wire }))
            })
            .await;
        Ok(finish_payload(&ctx, &request, outcome))
    })
}

fn parse_album_list_kind(request: &Request) -> Result<AlbumListKind, &'static str> {
    let Some(raw) = params::required_str(request, "type") else {
        return Err("Required parameter `type` is missing.");
    };
    match raw {
        "random" => Ok(AlbumListKind::Random),
        "newest" => Ok(AlbumListKind::Newest),
        "alphabeticalByName" => Ok(AlbumListKind::Name),
        "alphabeticalByArtist" => Ok(AlbumListKind::Artist),
        "byYear" => {
            let Ok(Some(from)) = params::opt_u32(request, "fromYear") else {
                return Err("Required parameter `fromYear` is missing or invalid.");
            };
            let Ok(Some(to)) = params::opt_u32(request, "toYear") else {
                return Err("Required parameter `toYear` is missing or invalid.");
            };
            Ok(AlbumListKind::Year { from, to })
        }
        "byGenre" => {
            let Ok(Some(genre)) =
                params::bounded_query(request, "genre").map(|opt| opt.filter(|g| !g.is_empty()))
            else {
                return Err("Required parameter `genre` is missing or too long.");
            };
            Ok(AlbumListKind::Genre(genre.to_owned()))
        }
        "frequent" => Ok(AlbumListKind::Activity(AlbumActivityList::Frequent)),
        "recent" => Ok(AlbumListKind::Activity(AlbumActivityList::Recent)),
        "highest" => Ok(AlbumListKind::Activity(AlbumActivityList::Highest)),
        "starred" => Ok(AlbumListKind::Activity(AlbumActivityList::Starred)),
        _ => Err("Unsupported album list type."),
    }
}

fn fetch_album_list(
    ctx: &Ctx,
    catalog: &Arc<dyn Catalog>,
    user: &UserName,
    kind: &AlbumListKind,
    size: usize,
    offset: usize,
) -> Fallible<Vec<Album>> {
    if size == 0 {
        return Ok(Vec::new());
    }
    let cursor = (offset > 0).then(|| Cursor::new(offset.to_string()));
    let page = PageRequest {
        limit: size,
        cursor: cursor.as_ref(),
    };
    match kind {
        AlbumListKind::Random => Ok(catalog.albums(ctx, AlbumOrder::Random, page)?.items),
        AlbumListKind::Newest => Ok(catalog.albums(ctx, AlbumOrder::Newest, page)?.items),
        AlbumListKind::Name => Ok(catalog.albums(ctx, AlbumOrder::Name, page)?.items),
        AlbumListKind::Artist => Ok(catalog.albums(ctx, AlbumOrder::Artist, page)?.items),
        AlbumListKind::Year { from, to } => Ok(catalog
            .albums(
                ctx,
                AlbumOrder::Year {
                    from: *from,
                    to: *to,
                },
                page,
            )?
            .items),
        AlbumListKind::Genre(genre) => {
            Ok(catalog.albums(ctx, AlbumOrder::Genre(genre), page)?.items)
        }
        AlbumListKind::Activity(list) => {
            let Some(activity) = ctx.ports().get::<dyn Activity>() else {
                return Ok(Vec::new());
            };
            let ids = activity.albums(ctx, user, *list, page)?.items;
            hydrate_albums(ctx, catalog.as_ref(), &ids)
        }
    }
}
