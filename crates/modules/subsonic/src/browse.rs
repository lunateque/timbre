//! Tag-based catalog browsing OpenSubsonic endpoints (`getGenres`, `getArtists`,
//! `getArtist`, `getAlbum`, `getSong`, `getArtistInfo2`, `getAlbumInfo2`).

use crate::remote;
use crate::support::{SubsonicError, actor, blocking_payload, settings};
use std::collections::BTreeMap;
use timbre_edge_subsonic::convert::{album_to_id3, artist_to_id3, track_to_child};
use timbre_edge_subsonic::convert_remote::remote_track_to_child;
use timbre_edge_subsonic::enrich::Enrichment;
use timbre_edge_subsonic::ids;
use timbre_edge_subsonic::model::{
    AlbumInfoWire, AlbumWithSongsWire, ArtistIndexWire, ArtistInfo2Wire, ArtistWithAlbumsWire,
    ArtistsWire, GenreWire, GenresWire, Payload,
};
use timbre_edge_subsonic::model_media::ArtistId3Wire;
use timbre_edge_subsonic::params;
use timbre_kernel::catalog::Catalog;
use timbre_kernel::http::{Request, Response};
use timbre_kernel::{BoxFuture, Ctx, Fallible, MAX_PAGE_LIMIT, PageRequest};

const MAX_WALK_PAGES: usize = 500;

pub(crate) fn get_genres(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, _req| {
        let catalog = ctx
            .ports()
            .get::<dyn Catalog>()
            .ok_or_else(SubsonicError::unavailable)?;
        let mut genre = Vec::new();
        let mut cursor = None;
        for _ in 0..MAX_WALK_PAGES {
            let page = catalog.genres(
                ctx,
                PageRequest {
                    limit: MAX_PAGE_LIMIT,
                    cursor: cursor.as_ref(),
                },
            )?;
            for g in page.items {
                genre.push(GenreWire {
                    value: g.name,
                    song_count: g.track_count,
                    album_count: g.album_count,
                });
            }
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        Ok(Payload::Genres(GenresWire { genre }))
    })
}

pub(crate) fn get_artists(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, _req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let catalog = ctx
            .ports()
            .get::<dyn Catalog>()
            .ok_or_else(SubsonicError::unavailable)?;
        let mut buckets: BTreeMap<String, Vec<ArtistId3Wire>> = BTreeMap::new();
        let mut cursor = None;
        for _ in 0..MAX_WALK_PAGES {
            let page = catalog.artists(
                ctx,
                PageRequest {
                    limit: MAX_PAGE_LIMIT,
                    cursor: cursor.as_ref(),
                },
            )?;
            let ids: Vec<&str> = page.items.iter().map(|a| a.id.as_str()).collect();
            let enrich = Enrichment::for_artists(ctx, &user, &ids)?;
            for artist in &page.items {
                let letter = initial_letter(&artist.order_name);
                let wire: ArtistId3Wire = artist_to_id3(artist, &enrich);
                buckets.entry(letter).or_default().push(wire);
            }
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        let index: Vec<ArtistIndexWire> = buckets
            .into_iter()
            .map(|(name, artist)| ArtistIndexWire { name, artist })
            .collect();
        Ok(Payload::Artists(ArtistsWire {
            ignored_articles: "The An A".to_owned(),
            index,
        }))
    })
}

pub(crate) fn get_artist(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let catalog = ctx
            .ports()
            .get::<dyn Catalog>()
            .ok_or_else(SubsonicError::unavailable)?;
        let wire_id = params::required_str(req, "id")
            .ok_or_else(|| SubsonicError::missing("Required parameter `id` is missing."))?;
        let id = ids::parse_artist(wire_id).ok_or_else(SubsonicError::not_found)?;
        let append_version = settings(ctx).append_album_version;

        let mut artist_opt = None;
        let mut albums = Vec::new();
        let mut cursor = None;
        for _ in 0..MAX_WALK_PAGES {
            let detail = catalog.artist(
                ctx,
                id,
                PageRequest {
                    limit: MAX_PAGE_LIMIT,
                    cursor: cursor.as_ref(),
                },
            )?;
            if artist_opt.is_none() {
                artist_opt = Some(detail.artist);
            }
            albums.extend(detail.albums.items);
            cursor = detail.albums.next;
            if cursor.is_none() {
                break;
            }
        }
        let artist = artist_opt.ok_or_else(SubsonicError::not_found)?;
        let artist_enrich = Enrichment::for_artists(ctx, &user, &[artist.id.as_str()])?;
        let album_ids: Vec<&str> = albums.iter().map(|a| a.id.as_str()).collect();
        let album_enrich = Enrichment::for_albums(ctx, &user, &album_ids)?;
        Ok(Payload::Artist(ArtistWithAlbumsWire {
            artist: artist_to_id3(&artist, &artist_enrich),
            album: albums
                .iter()
                .map(|a| album_to_id3(a, &album_enrich, append_version))
                .collect(),
        }))
    })
}

pub(crate) fn get_album(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let catalog = ctx
            .ports()
            .get::<dyn Catalog>()
            .ok_or_else(SubsonicError::unavailable)?;
        let wire_id = params::required_str(req, "id")
            .ok_or_else(|| SubsonicError::missing("Required parameter `id` is missing."))?;
        let id = ids::parse_album(wire_id).ok_or_else(SubsonicError::not_found)?;
        let append_version = settings(ctx).append_album_version;

        let mut album_opt = None;
        let mut tracks = Vec::new();
        let mut cursor = None;
        for _ in 0..MAX_WALK_PAGES {
            let detail = catalog.album(
                ctx,
                id,
                PageRequest {
                    limit: MAX_PAGE_LIMIT,
                    cursor: cursor.as_ref(),
                },
            )?;
            if album_opt.is_none() {
                album_opt = Some(detail.album);
            }
            tracks.extend(detail.tracks.items);
            cursor = detail.tracks.next;
            if cursor.is_none() {
                break;
            }
        }
        let album = album_opt.ok_or_else(SubsonicError::not_found)?;
        let album_enrich = Enrichment::for_albums(ctx, &user, &[album.id.as_str()])?;
        let track_ids: Vec<&str> = tracks.iter().map(|t| t.id.as_str()).collect();
        let track_enrich = Enrichment::for_tracks(ctx, &user, &track_ids)?;
        Ok(Payload::Album(Box::new(AlbumWithSongsWire {
            album: album_to_id3(&album, &album_enrich, append_version),
            song: tracks
                .iter()
                .map(|t| track_to_child(t, &track_enrich))
                .collect(),
        })))
    })
}

pub(crate) fn get_song(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let wire_id = params::required_str(req, "id")
            .ok_or_else(|| SubsonicError::missing("Required parameter `id` is missing."))?;
        let id = remote::track_raw(ctx, wire_id).ok_or_else(SubsonicError::not_found)?;
        if remote::is_remote_raw(id) {
            let snapshot = remote::snapshot(ctx, &user, id).ok_or_else(SubsonicError::not_found)?;
            let enrich = Enrichment::for_tracks(ctx, &user, &[id])?;
            return Ok(Payload::Song(Box::new(remote_track_to_child(
                id, &snapshot, &enrich,
            ))));
        }
        let catalog = ctx
            .ports()
            .get::<dyn Catalog>()
            .ok_or_else(SubsonicError::unavailable)?;
        let track = catalog.track(ctx, id)?;
        let enrich = Enrichment::for_tracks(ctx, &user, &[track.id.as_str()])?;
        Ok(Payload::Song(Box::new(track_to_child(&track, &enrich))))
    })
}

pub(crate) fn get_artist_info2(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let catalog = ctx
            .ports()
            .get::<dyn Catalog>()
            .ok_or_else(SubsonicError::unavailable)?;
        let wire_id = params::required_str(req, "id")
            .ok_or_else(|| SubsonicError::missing("Required parameter `id` is missing."))?;
        let id = ids::parse_artist(wire_id).ok_or_else(SubsonicError::not_found)?;
        let detail = catalog.artist(
            ctx,
            id,
            PageRequest {
                limit: 1,
                cursor: None,
            },
        )?;
        Ok(Payload::ArtistInfo2(ArtistInfo2Wire {
            music_brainz_id: detail.artist.musicbrainz_id,
            similar_artist: Vec::new(),
        }))
    })
}

pub(crate) fn get_album_info2(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let catalog = ctx
            .ports()
            .get::<dyn Catalog>()
            .ok_or_else(SubsonicError::unavailable)?;
        let wire_id = params::required_str(req, "id")
            .ok_or_else(|| SubsonicError::missing("Required parameter `id` is missing."))?;
        let id = ids::parse_album(wire_id).ok_or_else(SubsonicError::not_found)?;
        let detail = catalog.album(
            ctx,
            id,
            PageRequest {
                limit: 1,
                cursor: None,
            },
        )?;
        Ok(Payload::AlbumInfo(AlbumInfoWire {
            music_brainz_id: detail.album.musicbrainz_id,
        }))
    })
}

fn initial_letter(order_name: &str) -> String {
    match order_name.chars().next() {
        Some(ch) if ch.is_alphabetic() => ch.to_uppercase().to_string(),
        _ => "#".to_owned(),
    }
}
