//! Search3, now playing, and top songs OpenSubsonic endpoints.

use crate::config::Remote;
use crate::live::MAX_REMOTE_WINDOW;
use crate::support::{SubsonicError, actor, blocking_payload, hydrate_track_map, settings, state};
use crate::{log_events, remote};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::time::{Instant, SystemTime};
use timbre_edge_subsonic::convert::{album_to_id3, artist_to_id3, track_to_child};
use timbre_edge_subsonic::convert_remote::remote_track_to_child;
use timbre_edge_subsonic::enrich::Enrichment;
use timbre_edge_subsonic::ids;
use timbre_edge_subsonic::model::{NowPlayingWire, Payload, SearchResult3Wire, SongsWire};
use timbre_edge_subsonic::model_media::{ChildWire, NowPlayingEntryWire};
use timbre_edge_subsonic::params;
use timbre_kernel::activity::Activity;
use timbre_kernel::catalog::{Catalog, SearchWindow, SearchWindows, Track};
use timbre_kernel::http::{Request, Response};
use timbre_kernel::identity::UserName;
use timbre_kernel::{BoxFuture, Ctx, Fallible, MAX_PAGE_LIMIT, PageRequest, log};

pub(crate) fn get_now_playing(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, _req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let Some(activity) = ctx.ports().get::<dyn Activity>() else {
            return Ok(Payload::NowPlaying(NowPlayingWire { entry: Vec::new() }));
        };
        let Some(catalog) = ctx.ports().get::<dyn Catalog>() else {
            return Ok(Payload::NowPlaying(NowPlayingWire { entry: Vec::new() }));
        };
        let share = settings(ctx).share_now_playing;
        let filter_user = (!share).then_some(&user);
        let page = activity.now_playing(
            ctx,
            filter_user,
            PageRequest {
                limit: MAX_PAGE_LIMIT,
                cursor: None,
            },
        )?;
        let track_ids: Vec<String> = page.items.iter().map(|e| e.track.clone()).collect();
        let track_map = hydrate_track_map(ctx, catalog.as_ref(), &user, &track_ids)?;
        let now = SystemTime::now();
        let mut entries = Vec::new();
        for item in page.items {
            let Some(child) = track_map.get(&item.track).cloned() else {
                continue;
            };
            let minutes_ago = now
                .duration_since(item.updated_at)
                .map_or(0, |d| d.as_secs() / 60);
            let mut hasher = DefaultHasher::new();
            item.user.as_str().hash(&mut hasher);
            item.client.hash(&mut hasher);
            entries.push(NowPlayingEntryWire {
                child,
                username: item.user.to_string(),
                minutes_ago,
                player_id: hasher.finish() & 0x7FFF_FFFF,
                player_name: item.client,
            });
        }
        Ok(Payload::NowPlaying(NowPlayingWire { entry: entries }))
    })
}

pub(crate) fn get_top_songs(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let catalog = ctx
            .ports()
            .get::<dyn Catalog>()
            .ok_or_else(SubsonicError::unavailable)?;
        let count = params::clamped_size(req, "count", 50)
            .map_err(|_| SubsonicError::missing("Invalid `count` parameter."))?;
        let artist_id = if let Some(wire_id) = params::opt_str(req, "id") {
            let Some(raw) = ids::parse_artist(wire_id) else {
                return Ok(Payload::TopSongs(SongsWire { song: Vec::new() }));
            };
            raw.to_owned()
        } else {
            let name = params::bounded_query(req, "artist")
                .map_err(|_| SubsonicError::missing("Parameter `artist` exceeds maximum length."))?
                .filter(|s| !s.is_empty())
                .ok_or_else(|| SubsonicError::missing("Required parameter `artist` is missing."))?;
            let found = catalog.search(
                ctx,
                name,
                SearchWindows {
                    artists: SearchWindow {
                        count: 20,
                        offset: 0,
                    },
                    albums: SearchWindow::default(),
                    tracks: SearchWindow::default(),
                },
            )?;
            let matched = found
                .artists
                .items
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(name))
                .or_else(|| found.artists.items.first());
            match matched {
                Some(a) => a.id.clone(),
                None => return Ok(Payload::TopSongs(SongsWire { song: Vec::new() })),
            }
        };
        let mut all_tracks = Vec::new();
        let mut cursor = None;
        for _ in 0..4 {
            let page = match catalog.artist_tracks(
                ctx,
                &artist_id,
                PageRequest {
                    limit: MAX_PAGE_LIMIT,
                    cursor: cursor.as_ref(),
                },
            ) {
                Ok(page) => page,
                Err(failure) if failure.status() == 404 => {
                    return Ok(Payload::TopSongs(SongsWire { song: Vec::new() }));
                }
                Err(failure) => return Err(failure.into()),
            };
            all_tracks.extend(page.items);
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        let ids: Vec<&str> = all_tracks.iter().map(|t| t.id.as_str()).collect();
        let enrich = Enrichment::for_tracks(ctx, &user, &ids)?;
        let mut ranked: Vec<(u64, usize, Track)> = all_tracks
            .into_iter()
            .enumerate()
            .map(|(idx, track)| {
                let plays = enrich
                    .track_stats
                    .get(&track.id)
                    .map_or(0, |s| s.play_count);
                (plays, idx, track)
            })
            .collect();
        ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        ranked.truncate(count);
        Ok(Payload::TopSongs(SongsWire {
            song: ranked
                .iter()
                .map(|(_, _, t)| track_to_child(t, &enrich))
                .collect(),
        }))
    })
}

pub(crate) fn search3(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let catalog = ctx
            .ports()
            .get::<dyn Catalog>()
            .ok_or_else(SubsonicError::unavailable)?;
        let query = params::bounded_query(req, "query")
            .map_err(|_| SubsonicError::missing("Parameter `query` exceeds maximum length."))?
            .unwrap_or("");
        let windows = SearchWindows {
            artists: SearchWindow {
                count: params::clamped_size(req, "artistCount", 20)
                    .map_err(|_| SubsonicError::missing("Invalid `artistCount`."))?,
                offset: params::bounded_offset(req, "artistOffset")
                    .map_err(|_| SubsonicError::missing("Invalid `artistOffset`."))?,
            },
            albums: SearchWindow {
                count: params::clamped_size(req, "albumCount", 20)
                    .map_err(|_| SubsonicError::missing("Invalid `albumCount`."))?,
                offset: params::bounded_offset(req, "albumOffset")
                    .map_err(|_| SubsonicError::missing("Invalid `albumOffset`."))?,
            },
            tracks: SearchWindow {
                count: params::clamped_size(req, "songCount", 20)
                    .map_err(|_| SubsonicError::missing("Invalid `songCount`."))?,
                offset: params::bounded_offset(req, "songOffset")
                    .map_err(|_| SubsonicError::missing("Invalid `songOffset`."))?,
            },
        };
        let append_version = settings(ctx).append_album_version;
        let res = catalog.search(ctx, query, windows)?;

        let artist_ids: Vec<&str> = res.artists.items.iter().map(|a| a.id.as_str()).collect();
        let album_ids: Vec<&str> = res.albums.items.iter().map(|a| a.id.as_str()).collect();
        let track_ids: Vec<&str> = res.tracks.items.iter().map(|t| t.id.as_str()).collect();
        let artist_enrich = Enrichment::for_artists(ctx, &user, &artist_ids)?;
        let album_enrich = Enrichment::for_albums(ctx, &user, &album_ids)?;
        let track_enrich = Enrichment::for_tracks(ctx, &user, &track_ids)?;
        let mut song: Vec<ChildWire> = res
            .tracks
            .items
            .iter()
            .map(|t| track_to_child(t, &track_enrich))
            .collect();
        if live_search_applies(ctx, query) && song.len() < windows.tracks.count {
            song.extend(remote_songs(
                ctx,
                catalog.as_ref(),
                &user,
                query,
                windows.tracks,
                song.len(),
            )?);
        }

        Ok(Payload::SearchResult3(SearchResult3Wire {
            artist: res
                .artists
                .items
                .iter()
                .map(|a| artist_to_id3(a, &artist_enrich))
                .collect(),
            album: res
                .albums
                .items
                .iter()
                .map(|a| album_to_id3(a, &album_enrich, append_version))
                .collect(),
            song,
        }))
    })
}

/// Offline-first clients sync with an empty query, which must stay local.
fn live_search_applies(ctx: &Ctx, query: &str) -> bool {
    settings(ctx).remote == Remote::Live && remote::federated(ctx) && !query.trim().is_empty()
}

/// Remote songs continuing the local song list: the song window runs over
/// the local matches followed by the remote ones, so remote songs fill the
/// slots after the last local match.
fn remote_songs(
    ctx: &Ctx,
    catalog: &dyn Catalog,
    user: &UserName,
    query: &str,
    window: SearchWindow,
    local_len: usize,
) -> Result<Vec<ChildWire>, SubsonicError> {
    let remote_offset = if local_len > 0 {
        0
    } else {
        window
            .offset
            .saturating_sub(local_matches(ctx, catalog, query, window.offset)?)
    };
    let room = window.count.saturating_sub(local_len);
    let count = room.min(MAX_REMOTE_WINDOW.saturating_sub(remote_offset));
    if count == 0 {
        return Ok(Vec::new());
    }
    let started = Instant::now();
    let holder = state(ctx)?;
    let outcome = holder
        .module()
        .live
        .tracks(ctx, user, query, remote_offset, count);
    let elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    log!(
        ctx,
        info,
        log_events::LIVE_SEARCH,
        providers = outcome.providers,
        answered = outcome.answered,
        late = outcome.late,
        songs = outcome.items.len(),
        elapsed_ms = elapsed_ms
    );
    let ids: Vec<String> = outcome
        .items
        .iter()
        .map(|item| item.entity_ref.encode_wire())
        .collect();
    let id_refs: Vec<&str> = ids.iter().map(String::as_str).collect();
    let enrich = Enrichment::for_tracks(ctx, user, &id_refs)?;
    Ok(outcome
        .items
        .iter()
        .zip(&ids)
        .map(|(item, id)| remote_track_to_child(id, &item.snapshot, &enrich))
        .collect())
}

/// Local song matches before `offset`, counted up to one page.
fn local_matches(
    ctx: &Ctx,
    catalog: &dyn Catalog,
    query: &str,
    offset: usize,
) -> Result<usize, SubsonicError> {
    if offset == 0 {
        return Ok(0);
    }
    let found = catalog.search(
        ctx,
        query,
        SearchWindows {
            artists: SearchWindow::default(),
            albums: SearchWindow::default(),
            tracks: SearchWindow {
                count: offset.min(MAX_PAGE_LIMIT),
                offset: 0,
            },
        },
    )?;
    Ok(found.tracks.items.len())
}
