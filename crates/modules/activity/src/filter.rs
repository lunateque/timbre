//! Catalog and entity tolerance helpers: skip deleted catalog items and
//! scope-hidden remote entities without N+1 queries while bounding scan work.

use crate::failures::ActivityFailure;
use std::collections::{HashMap, HashSet};
use timbre_kernel::activity::{ItemKind, NowPlayingEntry};
use timbre_kernel::catalog::Catalog;
use timbre_kernel::directory::Directory;
use timbre_kernel::entities::Entities;
use timbre_kernel::entity::{EntityKind, EntityRef, Resolved};
use timbre_kernel::identity::UserName;
use timbre_kernel::page::{Cursor, MAX_PAGE_LIMIT, Page, PageRequest, Window};
use timbre_kernel::{Ctx, Fallible, IdScope};

/// Maximum SQL/catalog chunks scanned in a single `filtered_page` call.
/// Bounds CPU and reader-lease time even when thousands of catalog rows
/// disappeared between scans; a caller continues through the returned cursor.
const MAX_SCAN_BATCHES: usize = 16;

/// Returns `true` when `id` carries the `<provider>~<native>` remote separator.
pub(crate) fn is_remote_id(id: &str) -> bool {
    id.contains('~')
}

/// Map an activity [`ItemKind`] to the corresponding canonical [`EntityKind`].
pub(crate) const fn entity_kind(kind: ItemKind) -> EntityKind {
    match kind {
        ItemKind::Track => EntityKind::Track,
        ItemKind::Album => EntityKind::Album,
        ItemKind::Artist => EntityKind::Artist,
    }
}

/// Validate a remote id under [`IdScope::Federated`] or reject it under
/// [`IdScope::LocalOnly`].
pub(crate) fn check_scoped_id(ctx: &Ctx, kind: ItemKind, id: &str) -> Fallible {
    if !is_remote_id(id) {
        return Ok(());
    }
    if ctx.id_scope() != IdScope::Federated {
        return Err(ActivityFailure::InvalidInput(
            "Remote entity ids require federated entity support.",
        )
        .boxed());
    }
    if EntityRef::parse_wire(entity_kind(kind), id).is_err() {
        return Err(ActivityFailure::InvalidInput("Expected a valid catalog item id.").boxed());
    }
    Ok(())
}

/// Return the subset of `ids` currently visible in `ctx`'s scope:
/// - local ids are checked against `Catalog` when registered;
/// - remote ids (`<provider>~<native>`) are always hidden under
///   [`IdScope::LocalOnly`], and resolved against `user`'s stored [`Entities`]
///   (keeping both `Present` and `Unavailable` snapshots) under
///   [`IdScope::Federated`].
///
/// Returns `Ok(None)` only when every id is local and no `Catalog` is registered.
pub(crate) fn live_ids(
    ctx: &Ctx,
    user: Option<&UserName>,
    kind: ItemKind,
    ids: &[&str],
) -> Fallible<Option<HashSet<String>>> {
    let mut local_ids: Vec<&str> = Vec::new();
    let mut remote_ids: Vec<&str> = Vec::new();
    let mut seen: HashSet<&str> = HashSet::with_capacity(ids.len());
    for &id in ids {
        if !seen.insert(id) {
            continue;
        }
        if is_remote_id(id) {
            remote_ids.push(id);
        } else {
            local_ids.push(id);
        }
    }

    let catalog = ctx.ports().get::<dyn Catalog>();
    if catalog.is_none() && remote_ids.is_empty() {
        return Ok(None);
    }

    let mut live = HashSet::with_capacity(local_ids.len().saturating_add(remote_ids.len()));
    if let Some(catalog) = catalog {
        let first_page = PageRequest {
            limit: MAX_PAGE_LIMIT,
            cursor: None,
        };
        for chunk in local_ids.chunks(MAX_PAGE_LIMIT) {
            match kind {
                ItemKind::Track => {
                    for (id, _) in catalog.track_durations(ctx, chunk)? {
                        live.insert(id);
                    }
                }
                ItemKind::Album => {
                    let page = catalog.albums_by_ids(ctx, chunk, first_page)?;
                    for album in page.items {
                        live.insert(album.id);
                    }
                }
                ItemKind::Artist => {
                    let page = catalog.artists_by_ids(ctx, chunk, first_page)?;
                    for artist in page.items {
                        live.insert(artist.id);
                    }
                }
            }
        }
    } else {
        for id in local_ids {
            live.insert(id.to_owned());
        }
    }

    if ctx.id_scope() == IdScope::Federated
        && !remote_ids.is_empty()
        && let (Some(target), Some(entities)) = (user, ctx.ports().get::<dyn Entities>())
    {
        let ekind = entity_kind(kind);
        for chunk in remote_ids.chunks(MAX_PAGE_LIMIT) {
            let resolved = entities.resolve_stored(ctx, target, ekind, chunk)?;
            for (&input_id, outcome) in chunk.iter().zip(resolved) {
                if matches!(outcome, Resolved::Present(_) | Resolved::Unavailable { .. }) {
                    live.insert(input_id.to_owned());
                }
            }
        }
    }

    Ok(Some(live))
}

/// Verify every id in `unique_ids` exists in the active scope (`Catalog` for
/// local ids, `Entities` for remote ids under `Federated`) and return their
/// canonical spellings.
pub(crate) fn verify_existing(
    ctx: &Ctx,
    user: &UserName,
    kind: ItemKind,
    unique_ids: &[&str],
) -> Fallible<Vec<String>> {
    if ctx.id_scope() == IdScope::Federated {
        for &id in unique_ids {
            if is_remote_id(id) && EntityRef::parse_wire(entity_kind(kind), id).is_err() {
                return Err(
                    ActivityFailure::InvalidInput("Expected a valid catalog item id.").boxed(),
                );
            }
        }
    }
    let Some(live) = live_ids(ctx, Some(user), kind, unique_ids)? else {
        return Ok(unique_ids.iter().map(|&id| id.to_owned()).collect());
    };
    if live.len() != unique_ids.len() {
        return Err(ActivityFailure::NotFound("The requested catalog item was not found.").boxed());
    }
    let mut canonical: Vec<String> = live.into_iter().collect();
    canonical.sort();
    Ok(canonical)
}

/// Page over stored rows, skipping vanished catalog items and out-of-scope
/// remote entities. Cursors encode the next raw SQL offset so following `next`
/// neither skips nor duplicates visible rows.
pub(crate) fn filtered_page<T>(
    ctx: &Ctx,
    user: Option<&UserName>,
    kind: ItemKind,
    win: Window,
    mut fetch: impl FnMut(usize, usize) -> Fallible<Vec<T>>,
    id_of: impl Fn(&T) -> &str,
) -> Fallible<Page<T>> {
    if win.count() == 0 {
        return Ok(Page {
            items: Vec::new(),
            next: None,
        });
    }
    let batch = win.lookahead().clamp(64, MAX_PAGE_LIMIT);
    let mut sql_offset = win.offset();
    let mut collected = Vec::with_capacity(win.count());
    let mut batches = 0usize;
    loop {
        if batches >= MAX_SCAN_BATCHES {
            return Ok(Page {
                items: collected,
                next: Some(Cursor::new(sql_offset.to_string())),
            });
        }
        batches += 1;
        let rows = fetch(sql_offset, batch)?;
        if rows.is_empty() {
            break;
        }
        let fetched = rows.len();
        let candidate_ids: Vec<&str> = rows.iter().map(&id_of).collect();
        let live = live_ids(ctx, user, kind, &candidate_ids)?;
        for (index, row) in rows.into_iter().enumerate() {
            if let Some(ref set) = live
                && !set.contains(id_of(&row))
            {
                continue;
            }
            if collected.len() == win.count() {
                let next_offset = sql_offset.saturating_add(index);
                return Ok(Page {
                    items: collected,
                    next: Some(Cursor::new(next_offset.to_string())),
                });
            }
            collected.push(row);
        }
        if fetched < batch {
            break;
        }
        sql_offset = sql_offset.saturating_add(fetched);
    }
    Ok(Page {
        items: collected,
        next: None,
    })
}

/// Page over sorted in-memory now-playing entries, filtering vanished tracks,
/// out-of-scope remote ids, and CLI-deleted accounts in bounded chunks.
pub(crate) fn filter_now_playing(
    ctx: &Ctx,
    user: Option<&UserName>,
    entries: &[NowPlayingEntry],
    win: Window,
) -> Fallible<Page<NowPlayingEntry>> {
    if win.count() == 0 || entries.is_empty() {
        return Ok(Page {
            items: Vec::new(),
            next: None,
        });
    }
    let directory = ctx.ports().get::<dyn Directory>();
    let mut user_alive: HashMap<UserName, bool> = HashMap::new();
    let chunk_size = win.lookahead().clamp(64, MAX_PAGE_LIMIT);
    let mut skipped = 0usize;
    let mut kept = Vec::with_capacity(win.lookahead());
    for chunk in entries.chunks(chunk_size) {
        let track_ids: Vec<&str> = chunk.iter().map(|e| e.track.as_str()).collect();
        let live_tracks = live_ids(ctx, user, ItemKind::Track, &track_ids)?;
        for entry in chunk {
            if let Some(ref live) = live_tracks
                && !live.contains(&entry.track)
            {
                continue;
            }
            if let Some(ref dir) = directory {
                let alive = if let Some(&cached) = user_alive.get(&entry.user) {
                    cached
                } else {
                    let exists = dir.user(ctx, &entry.user)?.is_some();
                    user_alive.insert(entry.user.clone(), exists);
                    exists
                };
                if !alive {
                    continue;
                }
            }
            if skipped < win.offset() {
                skipped += 1;
                continue;
            }
            kept.push(entry.clone());
            if kept.len() >= win.lookahead() {
                return Ok(win.page(kept));
            }
        }
    }
    Ok(win.page(kept))
}
