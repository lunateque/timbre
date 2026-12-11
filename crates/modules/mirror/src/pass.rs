//! One mirror pass over one user's library on one provider: liked tracks
//! become stars, saved playlists become the user's own playlists, each
//! item stored durably in `Entities` first.

use crate::config::{Settings, shared_db};
use crate::failures::MirrorFailure;
use crate::store;
use std::collections::HashSet;
use std::sync::Arc;
use timbre_kernel::activity::{Activity, ItemKind};
use timbre_kernel::entities::Entities;
use timbre_kernel::entity::{EntityKind, EntityRef, ProviderId, Retention};
use timbre_kernel::identity::UserName;
use timbre_kernel::playlists::{CreatePlaylist, Playlists, UpdatePlaylist};
use timbre_kernel::providers::{
    CollectionKind, ProviderCapability, ProviderItem, ProviderStatus, Providers,
};
use timbre_kernel::{Ctx, Fallible, MAX_PAGE_LIMIT, Page, PageRequest, block_on};

/// What one pass changed.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct Tally {
    pub(crate) liked: usize,
    pub(crate) starred: usize,
    pub(crate) unstarred: usize,
    pub(crate) playlists: usize,
    pub(crate) playlists_removed: usize,
}

struct Ports {
    providers: Arc<dyn Providers>,
    entities: Arc<dyn Entities>,
}

/// Run one pass; `ctx` must carry the federated id scope.
pub(crate) fn run(
    ctx: &Ctx,
    settings: &Settings,
    user: &UserName,
    provider: &ProviderId,
) -> Fallible<Tally> {
    let ports = Ports {
        providers: ctx.ports().get::<dyn Providers>().ok_or_else(|| {
            MirrorFailure::Unavailable("The providers service is not available.").boxed()
        })?,
        entities: ctx.ports().get::<dyn Entities>().ok_or_else(|| {
            MirrorFailure::Unavailable("The entities service is not available.").boxed()
        })?,
    };
    let statuses = block_on(ports.providers.status(ctx, user))?;
    let Some(status) = statuses
        .into_iter()
        .find(|s| &s.descriptor.id == provider && s.account_linked)
    else {
        return Ok(Tally::default());
    };
    let mut tally = Tally::default();
    if status
        .descriptor
        .supports(ProviderCapability::TypedCollections)
        && let Some(activity) = ctx.ports().get::<dyn Activity>()
    {
        mirror_liked(
            ctx,
            &ports,
            activity.as_ref(),
            settings,
            user,
            provider,
            &mut tally,
        )?;
    }
    if supports_playlists(&status)
        && let Some(playlists) = ctx.ports().get::<dyn Playlists>()
    {
        mirror_playlists(
            ctx,
            &ports,
            playlists.as_ref(),
            settings,
            user,
            provider,
            &mut tally,
        )?;
    }
    Ok(tally)
}

fn supports_playlists(status: &ProviderStatus) -> bool {
    status.descriptor.supports_collections
        || status.descriptor.supports(ProviderCapability::Collections)
}

/// Page through a collection until `cap` items or its end.
fn collect(
    cap: usize,
    mut page: impl FnMut(PageRequest<'_>) -> Fallible<Page<ProviderItem>>,
) -> Fallible<Vec<ProviderItem>> {
    let mut items: Vec<ProviderItem> = Vec::new();
    let mut cursor = None;
    while items.len() < cap {
        let limit = (cap - items.len()).min(MAX_PAGE_LIMIT);
        let next = page(PageRequest {
            limit,
            cursor: cursor.as_ref(),
        })?;
        let empty = next.items.is_empty();
        items.extend(next.items);
        cursor = next.next;
        if cursor.is_none() || empty {
            break;
        }
    }
    items.truncate(cap);
    Ok(items)
}

/// Store `items`' tracks durably for `user`; returns their canonical ids in order.
fn materialize(
    ctx: &Ctx,
    ports: &Ports,
    user: &UserName,
    items: &[ProviderItem],
) -> Fallible<Vec<String>> {
    let refs: Vec<EntityRef> = items
        .iter()
        .filter(|item| item.entity_ref.kind == EntityKind::Track)
        .map(|item| item.entity_ref.clone())
        .collect();
    let mut ids = Vec::with_capacity(refs.len());
    for chunk in refs.chunks(MAX_PAGE_LIMIT) {
        ids.extend(block_on(ports.entities.materialize(
            ctx,
            user,
            chunk.to_vec(),
            Retention::Durable,
        ))?);
    }
    Ok(ids)
}

fn mirror_liked(
    ctx: &Ctx,
    ports: &Ports,
    activity: &dyn Activity,
    settings: &Settings,
    user: &UserName,
    provider: &ProviderId,
    tally: &mut Tally,
) -> Fallible {
    let items = collect(settings.max_tracks, |page| {
        block_on(ports.providers.collections(
            ctx,
            user,
            provider,
            CollectionKind::LikedTracks,
            page,
        ))
    })?;
    let ids = materialize(ctx, ports, user, &items)?;
    tally.liked = ids.len();
    let db = shared_db(ctx)?;
    let owner = user.as_str();
    let mirrored: Vec<String> = db
        .get(ctx)?
        .read(|sql| store::stars(sql, owner, provider.as_str()))?;
    let mut already: HashSet<String> = HashSet::new();
    for chunk in ids.chunks(MAX_PAGE_LIMIT) {
        let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
        for item in activity.starred_by_ids(ctx, user, ItemKind::Track, &refs)? {
            already.insert(item.id);
        }
    }
    // Stars the user set before the mirror did are theirs and stay theirs.
    let to_star: Vec<String> = ids
        .iter()
        .filter(|id| !already.contains(*id))
        .cloned()
        .collect();
    let current: HashSet<&String> = ids.iter().collect();
    let gone: Vec<String> = mirrored
        .into_iter()
        .filter(|id| !current.contains(id))
        .collect();
    for chunk in to_star.chunks(MAX_PAGE_LIMIT) {
        let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
        activity.star(ctx, user, ItemKind::Track, &refs)?;
    }
    for chunk in gone.chunks(MAX_PAGE_LIMIT) {
        let refs: Vec<&str> = chunk.iter().map(String::as_str).collect();
        activity.unstar(ctx, user, ItemKind::Track, &refs)?;
    }
    db.get(ctx)?.write(|sql| {
        store::add_stars(sql, owner, provider.as_str(), &to_star)?;
        store::remove_stars(sql, owner, &gone)
    })?;
    tally.starred = to_star.len();
    tally.unstarred = gone.len();
    Ok(())
}

fn mirror_playlists(
    ctx: &Ctx,
    ports: &Ports,
    playlists: &dyn Playlists,
    settings: &Settings,
    user: &UserName,
    provider: &ProviderId,
    tally: &mut Tally,
) -> Fallible {
    let remote = collect(settings.max_playlists, |page| {
        block_on(
            ports
                .providers
                .collections(ctx, user, provider, CollectionKind::Playlists, page),
        )
    })?;
    let db = shared_db(ctx)?;
    let owner = user.as_str();
    let mirrored = db
        .get(ctx)?
        .read(|sql| store::playlists(sql, owner, provider.as_str()))?;
    let mut kept: HashSet<String> = HashSet::new();
    for list in remote
        .iter()
        .filter(|item| item.entity_ref.kind == EntityKind::Playlist)
    {
        let items = collect(settings.max_playlist_tracks, |page| {
            block_on(
                ports
                    .providers
                    .collection_items(ctx, user, list.entity_ref.clone(), page),
            )
        })?;
        let ids = materialize(ctx, ports, user, &items)?;
        let tracks: Vec<&str> = ids.iter().map(String::as_str).collect();
        let remote_id = list.entity_ref.encode_wire();
        let name = if list.snapshot.title.trim().is_empty() {
            remote_id.as_str()
        } else {
            list.snapshot.title.as_str()
        };
        let existing = mirrored
            .iter()
            .find(|(r, _)| r == &remote_id)
            .map(|(_, id)| id.as_str());
        let playlist_id = write_playlist(ctx, playlists, user, existing, name, &tracks)?;
        db.get(ctx)?.write(|sql| {
            store::set_playlist(sql, owner, provider.as_str(), &remote_id, &playlist_id)
        })?;
        kept.insert(remote_id);
        tally.playlists += 1;
    }
    for (remote_id, playlist_id) in mirrored.iter().filter(|(r, _)| !kept.contains(r)) {
        delete_playlist(ctx, playlists, user, playlist_id)?;
        db.get(ctx)?
            .write(|sql| store::remove_playlist(sql, owner, remote_id))?;
        tally.playlists_removed += 1;
    }
    Ok(())
}

/// Replace the tracks of the mirrored playlist, or create it again when the
/// user deleted it.
fn write_playlist(
    ctx: &Ctx,
    playlists: &dyn Playlists,
    user: &UserName,
    existing: Option<&str>,
    name: &str,
    tracks: &[&str],
) -> Fallible<String> {
    if let Some(id) = existing {
        let changes = UpdatePlaylist {
            name: Some(name),
            replace_tracks: Some(tracks),
            ..UpdatePlaylist::default()
        };
        match playlists.update(ctx, user, id, &changes) {
            Ok(summary) => return Ok(summary.id),
            Err(failure) if failure.status() == 404 => {}
            Err(failure) => return Err(failure),
        }
    }
    let created = playlists.create(
        ctx,
        user,
        &CreatePlaylist {
            name,
            comment: None,
            public: false,
            tracks,
        },
    )?;
    Ok(created.id)
}

pub(crate) fn delete_playlist(
    ctx: &Ctx,
    playlists: &dyn Playlists,
    user: &UserName,
    id: &str,
) -> Fallible {
    match playlists.delete(ctx, user, id) {
        Err(failure) if failure.status() != 404 => Err(failure),
        _ => Ok(()),
    }
}
