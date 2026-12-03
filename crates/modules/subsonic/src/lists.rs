//! Album/song lists and starred2 endpoints.

use crate::support::{SubsonicError, actor, blocking_payload, settings};
use timbre_edge_subsonic::convert::{album_to_id3, artist_to_id3, track_to_child};
use timbre_edge_subsonic::enrich::Enrichment;
use timbre_edge_subsonic::model::{AlbumList2Wire, Payload, SongsWire, Starred2Wire};
use timbre_edge_subsonic::params;
use timbre_kernel::activity::{Activity, AlbumActivityList, ItemKind};
use timbre_kernel::catalog::{Album, AlbumOrder, Catalog, RandomTracksFilter};
use timbre_kernel::http::{Request, Response};
use timbre_kernel::identity::UserName;
use timbre_kernel::{BoxFuture, Ctx, Cursor, Fallible, MAX_PAGE_LIMIT, PageRequest};

/// Maximum starred pages hydrated per item kind (40 * 500 = 20,000 items).
const MAX_STARRED_PAGES: usize = 40;

pub(crate) fn get_album_list2(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let catalog = ctx
            .ports()
            .get::<dyn Catalog>()
            .ok_or_else(SubsonicError::unavailable)?;
        let kind = params::required_str(req, "type")
            .ok_or_else(|| SubsonicError::missing("Required parameter `type` is missing."))?;
        let size = params::clamped_size(req, "size", 10)
            .map_err(|_| SubsonicError::missing("Invalid `size` parameter."))?;
        let offset = params::bounded_offset(req, "offset")
            .map_err(|_| SubsonicError::missing("Invalid `offset` parameter."))?;
        let append_version = settings(ctx).append_album_version;

        let albums = if let Some(act_list) = parse_activity_list(kind) {
            fetch_activity_albums(ctx, catalog.as_ref(), &user, act_list, offset, size)?
        } else {
            let order = parse_catalog_order(kind, req)?;
            fetch_catalog_albums(ctx, catalog.as_ref(), &order, offset, size)?
        };
        let ids: Vec<&str> = albums.iter().map(|a| a.id.as_str()).collect();
        let enrich = Enrichment::for_albums(ctx, &user, &ids)?;
        Ok(Payload::AlbumList2(AlbumList2Wire {
            album: albums
                .iter()
                .map(|a| album_to_id3(a, &enrich, append_version))
                .collect(),
        }))
    })
}

pub(crate) fn get_random_songs(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let catalog = ctx
            .ports()
            .get::<dyn Catalog>()
            .ok_or_else(SubsonicError::unavailable)?;
        let size = params::clamped_size(req, "size", 10)
            .map_err(|_| SubsonicError::missing("Invalid `size` parameter."))?;
        let from_year = params::opt_u32(req, "fromYear")
            .map_err(|_| SubsonicError::missing("Invalid `fromYear` parameter."))?;
        let to_year = params::opt_u32(req, "toYear")
            .map_err(|_| SubsonicError::missing("Invalid `toYear` parameter."))?;
        let genre = params::bounded_query(req, "genre")
            .map_err(|_| SubsonicError::missing("Parameter `genre` exceeds maximum length."))?
            .filter(|g| !g.is_empty());
        let filter = RandomTracksFilter {
            genre,
            from_year,
            to_year,
            root_id: params::opt_str(req, "musicFolderId"),
        };
        let tracks = catalog.random_tracks(ctx, filter, size)?;
        let ids: Vec<&str> = tracks.iter().map(|t| t.id.as_str()).collect();
        let enrich = Enrichment::for_tracks(ctx, &user, &ids)?;
        Ok(Payload::RandomSongs(SongsWire {
            song: tracks.iter().map(|t| track_to_child(t, &enrich)).collect(),
        }))
    })
}

pub(crate) fn get_songs_by_genre(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let catalog = ctx
            .ports()
            .get::<dyn Catalog>()
            .ok_or_else(SubsonicError::unavailable)?;
        let genre = params::bounded_query(req, "genre")
            .map_err(|_| SubsonicError::missing("Parameter `genre` exceeds maximum length."))?
            .filter(|g| !g.is_empty())
            .ok_or_else(|| SubsonicError::missing("Required parameter `genre` is missing."))?;
        let count = params::clamped_size(req, "count", 10)
            .map_err(|_| SubsonicError::missing("Invalid `count` parameter."))?;
        let offset = params::bounded_offset(req, "offset")
            .map_err(|_| SubsonicError::missing("Invalid `offset` parameter."))?;
        let page = catalog.tracks_by_genre(ctx, genre, count, offset)?;
        let ids: Vec<&str> = page.items.iter().map(|t| t.id.as_str()).collect();
        let enrich = Enrichment::for_tracks(ctx, &user, &ids)?;
        Ok(Payload::SongsByGenre(SongsWire {
            song: page
                .items
                .iter()
                .map(|t| track_to_child(t, &enrich))
                .collect(),
        }))
    })
}

pub(crate) fn get_starred2(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, _req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let catalog = ctx
            .ports()
            .get::<dyn Catalog>()
            .ok_or_else(SubsonicError::unavailable)?;
        let Some(activity) = ctx.ports().get::<dyn Activity>() else {
            return Ok(Payload::Starred2(Starred2Wire {
                artist: Vec::new(),
                album: Vec::new(),
                song: Vec::new(),
            }));
        };
        let append_version = settings(ctx).append_album_version;

        let artist_ids = collect_starred_ids(ctx, activity.as_ref(), &user, ItemKind::Artist)?;
        let album_ids = collect_starred_ids(ctx, activity.as_ref(), &user, ItemKind::Album)?;
        let track_ids = collect_starred_ids(ctx, activity.as_ref(), &user, ItemKind::Track)?;

        let artists = fetch_artists_by_ids(ctx, catalog.as_ref(), &artist_ids)?;
        let artist_refs: Vec<&str> = artists.iter().map(|a| a.id.as_str()).collect();
        let artist_enrich = Enrichment::for_artists(ctx, &user, &artist_refs)?;

        let albums = fetch_albums_by_ids(ctx, catalog.as_ref(), &album_ids)?;
        let album_refs: Vec<&str> = albums.iter().map(|a| a.id.as_str()).collect();
        let album_enrich = Enrichment::for_albums(ctx, &user, &album_refs)?;

        let songs = crate::support::hydrate_tracks(ctx, catalog.as_ref(), &user, &track_ids)?;

        Ok(Payload::Starred2(Starred2Wire {
            artist: artists
                .iter()
                .map(|a| artist_to_id3(a, &artist_enrich))
                .collect(),
            album: albums
                .iter()
                .map(|a| album_to_id3(a, &album_enrich, append_version))
                .collect(),
            song: songs,
        }))
    })
}

fn parse_activity_list(kind: &str) -> Option<AlbumActivityList> {
    match kind {
        "frequent" => Some(AlbumActivityList::Frequent),
        "recent" => Some(AlbumActivityList::Recent),
        "highest" => Some(AlbumActivityList::Highest),
        "starred" => Some(AlbumActivityList::Starred),
        _ => None,
    }
}

fn parse_catalog_order<'a>(kind: &str, req: &'a Request) -> Result<AlbumOrder<'a>, SubsonicError> {
    match kind {
        "random" => Ok(AlbumOrder::Random),
        "newest" => Ok(AlbumOrder::Newest),
        "alphabeticalByName" => Ok(AlbumOrder::Name),
        "alphabeticalByArtist" => Ok(AlbumOrder::Artist),
        "byYear" => {
            let from = params::opt_u32(req, "fromYear")
                .map_err(|_| SubsonicError::missing("Invalid `fromYear`."))?
                .ok_or_else(|| {
                    SubsonicError::missing("Required parameter `fromYear` is missing.")
                })?;
            let to = params::opt_u32(req, "toYear")
                .map_err(|_| SubsonicError::missing("Invalid `toYear`."))?
                .ok_or_else(|| SubsonicError::missing("Required parameter `toYear` is missing."))?;
            Ok(AlbumOrder::Year { from, to })
        }
        "byGenre" => {
            let genre = params::bounded_query(req, "genre")
                .map_err(|_| SubsonicError::missing("Parameter `genre` exceeds maximum length."))?
                .filter(|g| !g.is_empty())
                .ok_or_else(|| SubsonicError::missing("Required parameter `genre` is missing."))?;
            Ok(AlbumOrder::Genre(genre))
        }
        _ => Err(SubsonicError::missing("Unknown album list `type`.")),
    }
}

fn fetch_catalog_albums(
    ctx: &Ctx,
    catalog: &dyn Catalog,
    order: &AlbumOrder<'_>,
    offset: usize,
    size: usize,
) -> Result<Vec<Album>, SubsonicError> {
    if size == 0 {
        return Ok(Vec::new());
    }
    let cursor = (offset > 0).then(|| Cursor::new(offset.to_string()));
    let page = catalog.albums(
        ctx,
        order.clone(),
        PageRequest {
            limit: size,
            cursor: cursor.as_ref(),
        },
    )?;
    Ok(page.items)
}

fn fetch_activity_albums(
    ctx: &Ctx,
    catalog: &dyn Catalog,
    user: &UserName,
    list: AlbumActivityList,
    offset: usize,
    size: usize,
) -> Result<Vec<Album>, SubsonicError> {
    if size == 0 {
        return Ok(Vec::new());
    }
    let Some(activity) = ctx.ports().get::<dyn Activity>() else {
        return Ok(Vec::new());
    };
    let cursor = (offset > 0).then(|| Cursor::new(offset.to_string()));
    let page = activity.albums(
        ctx,
        user,
        list,
        PageRequest {
            limit: size,
            cursor: cursor.as_ref(),
        },
    )?;
    fetch_albums_by_ids(ctx, catalog, &page.items)
}

fn collect_starred_ids(
    ctx: &Ctx,
    activity: &dyn Activity,
    user: &UserName,
    kind: ItemKind,
) -> Result<Vec<String>, SubsonicError> {
    let mut ids = Vec::new();
    let mut cursor = None;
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
        ids.extend(page.items.into_iter().map(|s| s.id));
        cursor = page.next;
        if cursor.is_none() {
            break;
        }
    }
    Ok(ids)
}

fn fetch_albums_by_ids(
    ctx: &Ctx,
    catalog: &dyn Catalog,
    ids: &[String],
) -> Result<Vec<Album>, SubsonicError> {
    let mut out = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(MAX_PAGE_LIMIT) {
        let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
        let page = catalog.albums_by_ids(
            ctx,
            &refs,
            PageRequest {
                limit: refs.len(),
                cursor: None,
            },
        )?;
        out.extend(page.items);
    }
    Ok(out)
}

fn fetch_artists_by_ids(
    ctx: &Ctx,
    catalog: &dyn Catalog,
    ids: &[String],
) -> Result<Vec<timbre_kernel::catalog::Artist>, SubsonicError> {
    let mut out = Vec::with_capacity(ids.len());
    for chunk in ids.chunks(MAX_PAGE_LIMIT) {
        let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
        let page = catalog.artists_by_ids(
            ctx,
            &refs,
            PageRequest {
                limit: refs.len(),
                cursor: None,
            },
        )?;
        out.extend(page.items);
    }
    Ok(out)
}
