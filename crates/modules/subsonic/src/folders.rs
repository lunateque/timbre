//! Folder-tree browsing endpoints (`getMusicFolders`, `getIndexes`, `getMusicDirectory`).

use crate::support::{SubsonicError, actor, blocking_payload, hydrate_track_map, settings};
use timbre_edge_subsonic::convert::{album_to_legacy_child, track_to_child};
use timbre_edge_subsonic::enrich::Enrichment;
use timbre_edge_subsonic::ids;
use timbre_edge_subsonic::model::{
    DirectoryWire, FolderIndexWire, IndexArtistWire, IndexesWire, MusicFolderWire,
    MusicFoldersWire, Payload,
};
use timbre_edge_subsonic::model_media::ChildWire;
use timbre_edge_subsonic::params;
use timbre_kernel::catalog::Catalog;
use timbre_kernel::folders::{Folders, Versioned};
use timbre_kernel::http::{Request, Response};
use timbre_kernel::library_tree::{FolderEntry, LibraryFile};
use timbre_kernel::{BoxFuture, Ctx, Fallible, MAX_PAGE_LIMIT, PageRequest};

const MAX_WALK_PAGES: usize = 500;

pub(crate) fn get_music_folders(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, _req| {
        let Some(folders) = ctx.ports().get::<dyn Folders>() else {
            return Ok(Payload::MusicFolders(MusicFoldersWire {
                music_folder: Vec::new(),
            }));
        };
        let mut out = Vec::new();
        let mut cursor = None;
        for _ in 0..MAX_WALK_PAGES {
            let page = match folders.roots(
                ctx,
                PageRequest {
                    limit: MAX_PAGE_LIMIT,
                    cursor: cursor.as_ref(),
                },
            ) {
                Ok(page) => page,
                Err(failure) if failure.status() == 503 => break,
                Err(failure) => return Err(failure.into()),
            };
            for root in page.items {
                let Ok(id) = root.id.parse::<i64>() else {
                    continue;
                };
                let name = root
                    .path
                    .file_name()
                    .map_or_else(|| root.id.clone(), |n| n.to_string_lossy().into_owned());
                out.push(MusicFolderWire { id, name });
            }
            cursor = page.next;
            if cursor.is_none() {
                break;
            }
        }
        Ok(Payload::MusicFolders(MusicFoldersWire {
            music_folder: out,
        }))
    })
}

pub(crate) fn get_indexes(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let folders = ctx
            .ports()
            .get::<dyn Folders>()
            .ok_or_else(SubsonicError::unavailable)?;
        let root = params::opt_str(req, "musicFolderId");
        let if_modified_since = params::opt_u64(req, "ifModifiedSince")
            .map_err(|_| SubsonicError::missing("Invalid ifModifiedSince."))?;
        let mut version = if_modified_since.unwrap_or(0);
        let mut index = Vec::new();
        let mut cursor = None;
        for _ in 0..MAX_WALK_PAGES {
            let res = folders.indexes(
                ctx,
                root,
                if_modified_since,
                PageRequest {
                    limit: MAX_PAGE_LIMIT,
                    cursor: cursor.as_ref(),
                },
            )?;
            match res {
                Versioned::NotModified => {
                    return Ok(Payload::Indexes(IndexesWire {
                        last_modified: version,
                        ignored_articles: "The An A".to_owned(),
                        index: Vec::new(),
                    }));
                }
                Versioned::Changed {
                    version: ver,
                    value,
                } => {
                    version = ver;
                    for group in value.items {
                        let artist = group
                            .folders
                            .into_iter()
                            .map(|f| IndexArtistWire {
                                id: ids::folder(&f.id),
                                name: f.name.to_string_lossy().into_owned(),
                                starred: None,
                                user_rating: None,
                                average_rating: None,
                            })
                            .collect();
                        index.push(FolderIndexWire {
                            name: group.letter.to_string(),
                            artist,
                        });
                    }
                    cursor = value.next;
                    if cursor.is_none() {
                        break;
                    }
                }
            }
        }
        Ok(Payload::Indexes(IndexesWire {
            last_modified: version,
            ignored_articles: "The An A".to_owned(),
            index,
        }))
    })
}

pub(crate) fn get_music_directory(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    blocking_payload(ctx, req, |ctx, req| {
        let user = actor(ctx).ok_or_else(SubsonicError::forbidden)?;
        let wire_id = params::required_str(req, "id")
            .ok_or_else(|| SubsonicError::missing("Required parameter `id` is missing."))?;
        if let Some(id) = ids::parse_folder(wire_id) {
            return folder_directory(ctx, &user, wire_id, id);
        }
        if let Some(id) = ids::parse_artist(wire_id) {
            return artist_directory(ctx, &user, wire_id, id);
        }
        if let Some(id) = ids::parse_album(wire_id) {
            return album_directory(ctx, &user, wire_id, id);
        }
        Err(SubsonicError::not_found())
    })
}

fn folder_directory(
    ctx: &Ctx,
    user: &timbre_kernel::identity::UserName,
    wire_id: &str,
    id: &str,
) -> Result<Payload, SubsonicError> {
    let folders = ctx
        .ports()
        .get::<dyn Folders>()
        .ok_or_else(SubsonicError::unavailable)?;
    let catalog = ctx.ports().get::<dyn Catalog>();

    let mut dir_name = String::new();
    let mut parent = None;
    let mut entries = Vec::new();
    let mut cursor = None;
    for _ in 0..MAX_WALK_PAGES {
        let res = folders.folder(
            ctx,
            id,
            None,
            PageRequest {
                limit: MAX_PAGE_LIMIT,
                cursor: cursor.as_ref(),
            },
        )?;
        let Versioned::Changed { value: folder, .. } = res else {
            break;
        };
        if dir_name.is_empty() {
            dir_name = folder.name.to_string_lossy().into_owned();
            parent = folder.parent_id;
        }
        entries.extend(folder.children.items);
        cursor = folder.children.next;
        if cursor.is_none() {
            break;
        }
    }

    let audio_ids: Vec<String> = entries
        .iter()
        .filter_map(|e| match e {
            FolderEntry::File {
                kind: LibraryFile::Audio { track_id },
                ..
            } => Some(track_id.clone()),
            _ => None,
        })
        .collect();
    let track_map = match catalog.as_deref() {
        Some(cat) => hydrate_track_map(ctx, cat, user, &audio_ids)?,
        None => std::collections::HashMap::new(),
    };

    let mut children = Vec::new();
    for entry in entries {
        match entry {
            FolderEntry::Folder { id: cid, name, .. } => {
                children.push(ChildWire {
                    id: ids::folder(&cid),
                    parent: Some(wire_id.to_owned()),
                    is_dir: true,
                    title: name.to_string_lossy().into_owned(),
                    cover_art: Some(ids::folder(&cid)),
                    ..ChildWire::default()
                });
            }
            FolderEntry::File {
                name,
                kind: LibraryFile::Audio { track_id },
            } => {
                if let Some(mut child) = track_map.get(&track_id).cloned() {
                    child.parent = Some(wire_id.to_owned());
                    children.push(child);
                } else {
                    children.push(ChildWire {
                        id: ids::track(&track_id),
                        parent: Some(wire_id.to_owned()),
                        is_dir: false,
                        title: name.to_string_lossy().into_owned(),
                        ..ChildWire::default()
                    });
                }
            }
            FolderEntry::File { .. } => {}
        }
    }

    Ok(Payload::Directory(DirectoryWire {
        id: wire_id.to_owned(),
        parent: parent.map(|p| ids::folder(&p)),
        name: dir_name,
        child: children,
    }))
}

fn artist_directory(
    ctx: &Ctx,
    user: &timbre_kernel::identity::UserName,
    wire_id: &str,
    id: &str,
) -> Result<Payload, SubsonicError> {
    let catalog = ctx
        .ports()
        .get::<dyn Catalog>()
        .ok_or_else(SubsonicError::unavailable)?;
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
    let album_ids: Vec<&str> = albums.iter().map(|a| a.id.as_str()).collect();
    let enrich = Enrichment::for_albums(ctx, user, &album_ids)?;
    let child = albums
        .iter()
        .map(|album| {
            let mut item = album_to_legacy_child(album, &enrich, append_version);
            item.parent = Some(wire_id.to_owned());
            item
        })
        .collect();
    Ok(Payload::Directory(DirectoryWire {
        id: wire_id.to_owned(),
        parent: None,
        name: artist.name,
        child,
    }))
}

fn album_directory(
    ctx: &Ctx,
    user: &timbre_kernel::identity::UserName,
    wire_id: &str,
    id: &str,
) -> Result<Payload, SubsonicError> {
    let catalog = ctx
        .ports()
        .get::<dyn Catalog>()
        .ok_or_else(SubsonicError::unavailable)?;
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
    let track_ids: Vec<&str> = tracks.iter().map(|t| t.id.as_str()).collect();
    let enrich = Enrichment::for_tracks(ctx, user, &track_ids)?;
    let child = tracks
        .iter()
        .map(|track| {
            let mut item = track_to_child(track, &enrich);
            item.parent = Some(wire_id.to_owned());
            item
        })
        .collect();
    let parent = album
        .credits
        .iter()
        .find(|c| c.role == "albumartist")
        .or_else(|| album.credits.first())
        .map(|c| ids::artist(&c.artist.id));
    Ok(Payload::Directory(DirectoryWire {
        id: wire_id.to_owned(),
        parent,
        name: album.name,
        child,
    }))
}
