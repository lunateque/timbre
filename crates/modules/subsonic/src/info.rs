//! Folder-era `getArtistInfo` and `getAlbumInfo`. Folder browsing clients
//! call them with the `fd-` ids `getMusicDirectory` hands out and
//! show a modal error when the call fails, so they answer with the same local
//! data as the ID3 variants for folder, artist and album ids alike.

use crate::support::{SubsonicError, blocking_payload};
use timbre_edge_subsonic::ids;
use timbre_edge_subsonic::model::{AlbumInfoWire, ArtistInfo2Wire, Payload};
use timbre_edge_subsonic::params;
use timbre_kernel::catalog::Catalog;
use timbre_kernel::folders::Folders;
use timbre_kernel::http::{Request, Response};
use timbre_kernel::{BoxFuture, Ctx, Fallible, PageRequest};

const ZERO: PageRequest<'static> = PageRequest {
    limit: 0,
    cursor: None,
};
const ONE: PageRequest<'static> = PageRequest {
    limit: 1,
    cursor: None,
};

pub(crate) fn get_artist_info(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let wire_id = required_id(req)?;
        let music_brainz_id = if let Some(id) = ids::parse_artist(wire_id) {
            catalog(ctx)?.artist(ctx, id, ONE)?.artist.musicbrainz_id
        } else {
            folder_exists(ctx, wire_id)?;
            None
        };
        Ok(Payload::ArtistInfo(ArtistInfo2Wire {
            music_brainz_id,
            similar_artist: Vec::new(),
        }))
    })
}

pub(crate) fn get_album_info(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let wire_id = required_id(req)?;
        let music_brainz_id = if let Some(id) = ids::parse_album(wire_id) {
            catalog(ctx)?.album(ctx, id, ONE)?.album.musicbrainz_id
        } else {
            folder_exists(ctx, wire_id)?;
            None
        };
        Ok(Payload::AlbumInfo(AlbumInfoWire { music_brainz_id }))
    })
}

fn required_id(req: &Request) -> Result<&str, SubsonicError> {
    params::required_str(req, "id")
        .ok_or_else(|| SubsonicError::missing("Required parameter `id` is missing."))
}

fn catalog(ctx: &Ctx) -> Result<std::sync::Arc<dyn Catalog>, SubsonicError> {
    ctx.ports()
        .get::<dyn Catalog>()
        .ok_or_else(SubsonicError::unavailable)
}

fn folder_exists(ctx: &Ctx, wire_id: &str) -> Result<(), SubsonicError> {
    let id = ids::parse_folder(wire_id).ok_or_else(SubsonicError::not_found)?;
    let folders = ctx
        .ports()
        .get::<dyn Folders>()
        .ok_or_else(SubsonicError::unavailable)?;
    folders.folder(ctx, id, None, ZERO)?;
    Ok(())
}
