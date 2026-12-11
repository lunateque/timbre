//! Playlist OpenSubsonic endpoints (`getPlaylists`, `getPlaylist`,
//! `createPlaylist`, `updatePlaylist`, `deletePlaylist`).

use crate::remote;
use crate::support::{SubsonicError, actor, blocking_payload, hydrate_tracks};
use timbre_edge_subsonic::convert::playlist_summary_wire;
use timbre_edge_subsonic::model::{Payload, PlaylistWire, PlaylistsWire};
use timbre_edge_subsonic::params;
use timbre_kernel::catalog::Catalog;
use timbre_kernel::http::{Request, Response};
use timbre_kernel::identity::UserName;
use timbre_kernel::playlists::{CreatePlaylist, Playlists, UpdatePlaylist};
use timbre_kernel::{BoxFuture, Ctx, Fallible, MAX_PAGE_LIMIT, PageRequest};

const MAX_PLAYLIST_PAGES: usize = 200;

pub(crate) fn get_playlists(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let playlists = ctx
            .ports()
            .get::<dyn Playlists>()
            .ok_or_else(SubsonicError::unavailable)?;
        let owner = match params::opt_str(req, "username") {
            Some(raw) => match UserName::normalize(raw) {
                Ok(name) => Some(name),
                Err(_) => {
                    return Ok(Payload::Playlists(PlaylistsWire {
                        playlist: Vec::new(),
                    }));
                }
            },
            None => None,
        };
        let mut out = Vec::new();
        let mut cursor = None;
        for _ in 0..MAX_PLAYLIST_PAGES {
            let page = playlists.list(
                ctx,
                &user,
                owner.as_ref(),
                PageRequest {
                    limit: MAX_PAGE_LIMIT,
                    cursor: cursor.as_ref(),
                },
            )?;
            out.extend(page.items.iter().map(playlist_summary_wire));
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        Ok(Payload::Playlists(PlaylistsWire { playlist: out }))
    })
}

pub(crate) fn get_playlist(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let playlists = ctx
            .ports()
            .get::<dyn Playlists>()
            .ok_or_else(SubsonicError::unavailable)?;
        let id = params::required_str(req, "id")
            .ok_or_else(|| SubsonicError::missing("Required parameter `id` is missing."))?;
        let wire = load_playlist(ctx, playlists.as_ref(), &user, id)?;
        Ok(Payload::Playlist(wire))
    })
}

pub(crate) fn create_playlist(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let playlists = ctx
            .ports()
            .get::<dyn Playlists>()
            .ok_or_else(SubsonicError::unavailable)?;
        let mut song_ids: Vec<&str> = Vec::new();
        for wire in req.query_all("songId").filter(|s| !s.is_empty()) {
            song_ids.push(remote::track_raw(ctx, wire).ok_or_else(SubsonicError::not_found)?);
        }

        remote::materialize_tracks(ctx, &user, &song_ids)?;
        let id = if let Some(playlist_id) = params::opt_str(req, "playlistId") {
            let name = params::opt_str(req, "name");
            let updated = playlists.update(
                ctx,
                &user,
                playlist_id,
                &UpdatePlaylist {
                    name,
                    comment: None,
                    public: None,
                    replace_tracks: Some(&song_ids),
                    add_tracks: &[],
                    remove_indices: &[],
                    expected_updated_at: None,
                },
            )?;
            updated.id
        } else {
            let name = params::required_str(req, "name")
                .ok_or_else(|| SubsonicError::missing("Required parameter `name` is missing."))?;
            let created = playlists.create(
                ctx,
                &user,
                &CreatePlaylist {
                    name,
                    comment: None,
                    public: false,
                    tracks: &song_ids,
                },
            )?;
            created.id
        };
        let wire = load_playlist(ctx, playlists.as_ref(), &user, &id)?;
        Ok(Payload::Playlist(wire))
    })
}

pub(crate) fn update_playlist(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let playlists = ctx
            .ports()
            .get::<dyn Playlists>()
            .ok_or_else(SubsonicError::unavailable)?;
        let playlist_id = params::required_str(req, "playlistId")
            .ok_or_else(|| SubsonicError::missing("Required parameter `playlistId` is missing."))?;
        let name = params::opt_str(req, "name");
        let comment = req
            .query_first("comment")
            .map(|val| (!val.is_empty()).then_some(val));
        let public = params::opt_bool(req, "public")
            .map_err(|_| SubsonicError::missing("Invalid `public` boolean."))?;
        let mut add_tracks: Vec<&str> = Vec::new();
        for wire in req.query_all("songIdToAdd").filter(|s| !s.is_empty()) {
            add_tracks.push(remote::track_raw(ctx, wire).ok_or_else(SubsonicError::not_found)?);
        }
        let remove_indices = params::all_usize(req, "songIndexToRemove")
            .map_err(|_| SubsonicError::missing("Invalid `songIndexToRemove`."))?;
        remote::materialize_tracks(ctx, &user, &add_tracks)?;
        playlists.update(
            ctx,
            &user,
            playlist_id,
            &UpdatePlaylist {
                name,
                comment,
                public,
                replace_tracks: None,
                add_tracks: &add_tracks,
                remove_indices: &remove_indices,
                expected_updated_at: None,
            },
        )?;
        Ok(Payload::Empty)
    })
}

pub(crate) fn delete_playlist(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let playlists = ctx
            .ports()
            .get::<dyn Playlists>()
            .ok_or_else(SubsonicError::unavailable)?;
        let id = params::required_str(req, "id")
            .ok_or_else(|| SubsonicError::missing("Required parameter `id` is missing."))?;
        playlists.delete(ctx, &user, id)?;
        Ok(Payload::Empty)
    })
}

fn load_playlist(
    ctx: &Ctx,
    playlists: &dyn Playlists,
    user: &UserName,
    id: &str,
) -> Result<PlaylistWire, SubsonicError> {
    let mut summary_opt = None;
    let mut track_ids = Vec::new();
    let mut cursor = None;
    for _ in 0..MAX_PLAYLIST_PAGES {
        let detail = playlists.get(
            ctx,
            user,
            id,
            PageRequest {
                limit: MAX_PAGE_LIMIT,
                cursor: cursor.as_ref(),
            },
        )?;
        if summary_opt.is_none() {
            summary_opt = Some(detail.summary);
        }
        track_ids.extend(detail.entries.items);
        cursor = detail.entries.next;
        if cursor.is_none() {
            break;
        }
    }
    let summary = summary_opt.ok_or_else(SubsonicError::not_found)?;
    let entries = match ctx.ports().get::<dyn Catalog>() {
        Some(catalog) => hydrate_tracks(ctx, catalog.as_ref(), user, &track_ids)?,
        None => Vec::new(),
    };
    Ok(PlaylistWire {
        summary: playlist_summary_wire(&summary),
        entry: entries,
    })
}
