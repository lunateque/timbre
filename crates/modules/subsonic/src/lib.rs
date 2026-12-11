//! Modern OpenSubsonic API module (`/rest/<method>` and `/rest/<method>.view`).

#![warn(missing_docs)]

mod activity;
mod art;
mod browse;
mod config;
pub mod failures;
mod folders;
mod info;
mod lists;
mod live;
pub mod log_events;
mod lyrics;
mod media;
mod playlists;
mod profile;
mod radio;
mod remote;
mod remote_art;
mod search;
mod support;
mod system;
mod token;
mod transcode;

use crate::config::Settings;
use crate::support::{SubsonicModule, SubsonicState, state};
use crate::token::TokenKey;
use std::sync::Arc;
use timbre_edge_subsonic::{LISTEN, auth};
use timbre_kernel::http::Method;
use timbre_kernel::route::RouteHandler;
use timbre_kernel::signals::Started;
use timbre_kernel::{Ctx, Fallible, Guard, Registry, log};

fn guard() -> Guard {
    Guard::Requires {
        permission: LISTEN,
        extract: auth::extract_credential,
        deny: auth::deny,
        form_credentials: true,
    }
}

fn configure(ctx: &Ctx) -> Fallible {
    let holder = state(ctx)?;
    let loaded = Settings::load(ctx)?;
    let _ = holder.module().settings.set(loaded);
    if holder.module().token_key.get().is_none() {
        let key = TokenKey::generate()?;
        let _ = holder.module().token_key.set(key);
    }
    Ok(())
}

#[expect(
    clippy::trivially_copy_pass_by_ref,
    clippy::unnecessary_wraps,
    reason = "signature is Handler<Started>"
)]
fn on_started(ctx: &Ctx, _: &Started) -> Fallible {
    let cfg = support::settings(ctx);
    log!(
        ctx,
        info,
        log_events::STARTED,
        share_now_playing = cfg.share_now_playing,
        append_album_version = cfg.append_album_version,
        max_cover_art_size = cfg.max_cover_art_size,
        remote = cfg.remote.as_str()
    );
    Ok(())
}

fn add_pair(
    registry: &mut Registry,
    bare: &'static str,
    view: &'static str,
    route_guard: Guard,
    handler: RouteHandler,
) -> Fallible {
    for pattern in [bare, view] {
        registry.route(Method::Get, pattern, route_guard, handler)?;
        registry.route(Method::Post, pattern, route_guard, handler)?;
    }
    Ok(())
}

fn add_media(
    registry: &mut Registry,
    bare: &'static str,
    view: &'static str,
    handler: RouteHandler,
) -> Fallible {
    let g = guard();
    for pattern in [bare, view] {
        registry.route(Method::Get, pattern, g, handler)?;
        registry.route(Method::Post, pattern, g, handler)?;
        registry.route(Method::Head, pattern, g, handler)?;
    }
    Ok(())
}

/// Standard authenticated OpenSubsonic GET/POST routes.
const STANDARD_ROUTES: &[(&str, &str, RouteHandler)] = &[
    ("/rest/ping", "/rest/ping.view", system::ping),
    (
        "/rest/getLicense",
        "/rest/getLicense.view",
        system::get_license,
    ),
    (
        "/rest/tokenInfo",
        "/rest/tokenInfo.view",
        system::token_info,
    ),
    ("/rest/getUser", "/rest/getUser.view", system::get_user),
    ("/rest/getUsers", "/rest/getUsers.view", system::get_users),
    (
        "/rest/getScanStatus",
        "/rest/getScanStatus.view",
        system::get_scan_status,
    ),
    (
        "/rest/startScan",
        "/rest/startScan.view",
        system::start_scan,
    ),
    // Browsing.
    (
        "/rest/getMusicFolders",
        "/rest/getMusicFolders.view",
        folders::get_music_folders,
    ),
    (
        "/rest/getIndexes",
        "/rest/getIndexes.view",
        folders::get_indexes,
    ),
    (
        "/rest/getMusicDirectory",
        "/rest/getMusicDirectory.view",
        folders::get_music_directory,
    ),
    (
        "/rest/getGenres",
        "/rest/getGenres.view",
        browse::get_genres,
    ),
    (
        "/rest/getArtists",
        "/rest/getArtists.view",
        browse::get_artists,
    ),
    (
        "/rest/getArtist",
        "/rest/getArtist.view",
        browse::get_artist,
    ),
    ("/rest/getAlbum", "/rest/getAlbum.view", browse::get_album),
    ("/rest/getSong", "/rest/getSong.view", browse::get_song),
    (
        "/rest/getArtistInfo2",
        "/rest/getArtistInfo2.view",
        browse::get_artist_info2,
    ),
    (
        "/rest/getAlbumInfo2",
        "/rest/getAlbumInfo2.view",
        browse::get_album_info2,
    ),
    (
        "/rest/getArtistInfo",
        "/rest/getArtistInfo.view",
        info::get_artist_info,
    ),
    (
        "/rest/getAlbumInfo",
        "/rest/getAlbumInfo.view",
        info::get_album_info,
    ),
    // Lists & search.
    (
        "/rest/getAlbumList2",
        "/rest/getAlbumList2.view",
        lists::get_album_list2,
    ),
    (
        "/rest/getRandomSongs",
        "/rest/getRandomSongs.view",
        lists::get_random_songs,
    ),
    (
        "/rest/getSongsByGenre",
        "/rest/getSongsByGenre.view",
        lists::get_songs_by_genre,
    ),
    (
        "/rest/getStarred2",
        "/rest/getStarred2.view",
        lists::get_starred2,
    ),
    (
        "/rest/getNowPlaying",
        "/rest/getNowPlaying.view",
        search::get_now_playing,
    ),
    (
        "/rest/getTopSongs",
        "/rest/getTopSongs.view",
        search::get_top_songs,
    ),
    ("/rest/search3", "/rest/search3.view", search::search3),
    // Playlists.
    (
        "/rest/getPlaylists",
        "/rest/getPlaylists.view",
        playlists::get_playlists,
    ),
    (
        "/rest/getPlaylist",
        "/rest/getPlaylist.view",
        playlists::get_playlist,
    ),
    (
        "/rest/createPlaylist",
        "/rest/createPlaylist.view",
        playlists::create_playlist,
    ),
    (
        "/rest/updatePlaylist",
        "/rest/updatePlaylist.view",
        playlists::update_playlist,
    ),
    (
        "/rest/deletePlaylist",
        "/rest/deletePlaylist.view",
        playlists::delete_playlist,
    ),
    // Internet radio.
    (
        "/rest/getInternetRadioStations",
        "/rest/getInternetRadioStations.view",
        radio::get_internet_radio_stations,
    ),
    (
        "/rest/createInternetRadioStation",
        "/rest/createInternetRadioStation.view",
        radio::create_internet_radio_station,
    ),
    (
        "/rest/updateInternetRadioStation",
        "/rest/updateInternetRadioStation.view",
        radio::update_internet_radio_station,
    ),
    (
        "/rest/deleteInternetRadioStation",
        "/rest/deleteInternetRadioStation.view",
        radio::delete_internet_radio_station,
    ),
    // Lyrics.
    (
        "/rest/getLyrics",
        "/rest/getLyrics.view",
        lyrics::get_lyrics,
    ),
    (
        "/rest/getLyricsBySongId",
        "/rest/getLyricsBySongId.view",
        lyrics::get_lyrics_by_song_id,
    ),
    // Activity.
    ("/rest/star", "/rest/star.view", activity::star),
    ("/rest/unstar", "/rest/unstar.view", activity::unstar),
    (
        "/rest/setRating",
        "/rest/setRating.view",
        activity::set_rating,
    ),
    ("/rest/scrobble", "/rest/scrobble.view", activity::scrobble),
    (
        "/rest/getPlayQueue",
        "/rest/getPlayQueue.view",
        activity::get_play_queue,
    ),
    (
        "/rest/savePlayQueue",
        "/rest/savePlayQueue.view",
        activity::save_play_queue,
    ),
    (
        "/rest/getPlayQueueByIndex",
        "/rest/getPlayQueueByIndex.view",
        activity::get_play_queue_by_index,
    ),
    (
        "/rest/savePlayQueueByIndex",
        "/rest/savePlayQueueByIndex.view",
        activity::save_play_queue_by_index,
    ),
    (
        "/rest/getBookmarks",
        "/rest/getBookmarks.view",
        activity::get_bookmarks,
    ),
    (
        "/rest/createBookmark",
        "/rest/createBookmark.view",
        activity::create_bookmark,
    ),
    (
        "/rest/deleteBookmark",
        "/rest/deleteBookmark.view",
        activity::delete_bookmark,
    ),
];

/// Register the OpenSubsonic routes, `subsonic.listen` permission, config check
/// and startup log handler.
///
/// # Errors
/// Returns a registration failure if a route or permission conflicts.
pub fn register(registry: &mut Registry) -> Fallible {
    let module = Arc::new(SubsonicModule::default());
    registry.config_check(configure);
    registry.provide::<dyn SubsonicState>(module)?;
    if !registry.has_permission(LISTEN) {
        registry.permission(LISTEN, "Access the OpenSubsonic API")?;
    }
    registry.on::<Started>(on_started);

    let g = guard();

    // Public capability discovery (OpenSubsonic requires unauthenticated access).
    add_pair(
        registry,
        "/rest/getOpenSubsonicExtensions",
        "/rest/getOpenSubsonicExtensions.view",
        Guard::Public,
        system::get_extensions,
    )?;

    for &(bare, view, handler) in STANDARD_ROUTES {
        add_pair(registry, bare, view, g, handler)?;
    }

    // Binary / byte-serving endpoints also accept HEAD.
    add_media(registry, "/rest/stream", "/rest/stream.view", media::stream)?;
    add_media(
        registry,
        "/rest/download",
        "/rest/download.view",
        media::download,
    )?;
    add_media(
        registry,
        "/rest/getCoverArt",
        "/rest/getCoverArt.view",
        art::get_cover_art,
    )?;
    add_media(
        registry,
        "/rest/getTranscodeStream",
        "/rest/getTranscodeStream.view",
        transcode::get_transcode_stream,
    )?;

    // OpenSubsonic transcoding decision takes a JSON POST body.
    registry.route(
        Method::Post,
        "/rest/getTranscodeDecision",
        g,
        transcode::get_transcode_decision,
    )?;
    registry.route(
        Method::Post,
        "/rest/getTranscodeDecision.view",
        g,
        transcode::get_transcode_decision,
    )?;

    // Unsupported Subsonic methods fall through here (literal routes registered
    // by `subsonic_legacy` always win over this capture regardless of order).
    registry.route(Method::Get, "/rest/{method}", g, system::unsupported)?;
    registry.route(Method::Post, "/rest/{method}", g, system::unsupported)?;

    Ok(())
}
