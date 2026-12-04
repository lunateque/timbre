//! Playlist port stub for `crates/modules/api/tests/`.

#![expect(
    clippy::unwrap_used,
    reason = "stub mutex lock failures must abort tests"
)]

use super::catalog::StubFailure;
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, UNIX_EPOCH};
use timbre_kernel::identity::UserName;
use timbre_kernel::playlists::{
    CreatePlaylist, PlaylistDetail, PlaylistSummary, PlaylistSyncPage, PlaylistTombstone,
    Playlists, UpdatePlaylist,
};
use timbre_kernel::{Ctx, Fallible, Page, PageRequest, Port, SyncCursor};

pub(crate) struct MockPlaylists {
    pub(crate) items: Mutex<HashMap<String, (PlaylistSummary, Vec<String>)>>,
}

impl MockPlaylists {
    pub(crate) fn new() -> Self {
        let mut map = HashMap::new();
        map.insert(
            "pl1".to_owned(),
            (
                PlaylistSummary {
                    id: "pl1".to_owned(),
                    name: "Chill".to_owned(),
                    comment: Some("initial".to_owned()),
                    owner: UserName::normalize("alice").unwrap(),
                    public: false,
                    song_count: 1,
                    duration: Duration::from_secs(180),
                    created_at: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
                    updated_at: UNIX_EPOCH + Duration::from_millis(1_700_000_000_123),
                },
                vec!["tr1".to_owned()],
            ),
        );
        Self {
            items: Mutex::new(map),
        }
    }
}

impl Port for MockPlaylists {}

impl Playlists for MockPlaylists {
    fn list(
        &self,
        _: &Ctx,
        actor: &UserName,
        _: Option<&UserName>,
        _: PageRequest<'_>,
    ) -> Fallible<Page<PlaylistSummary>> {
        let guard = self.items.lock().unwrap();
        let items = guard
            .values()
            .filter(|(s, _)| &s.owner == actor || s.public)
            .map(|(s, _)| s.clone())
            .collect();
        Ok(Page { items, next: None })
    }

    fn get(
        &self,
        _: &Ctx,
        actor: &UserName,
        id: &str,
        _: PageRequest<'_>,
    ) -> Fallible<PlaylistDetail> {
        if id == "err503" {
            return Err(StubFailure::storage_error(503));
        }
        if id == "trerr" {
            return Ok(PlaylistDetail {
                summary: PlaylistSummary {
                    id: "trerr".to_owned(),
                    name: "Broken".to_owned(),
                    comment: None,
                    owner: actor.clone(),
                    public: false,
                    song_count: 1,
                    duration: Duration::ZERO,
                    created_at: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
                    updated_at: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
                },
                entries: Page {
                    items: vec!["tr_err500".to_owned()],
                    next: None,
                },
            });
        }
        if id == "pl_art2" {
            return Ok(PlaylistDetail {
                summary: PlaylistSummary {
                    id: "pl_art2".to_owned(),
                    name: "Late Cover".to_owned(),
                    comment: None,
                    owner: actor.clone(),
                    public: false,
                    song_count: 3,
                    duration: Duration::from_secs(540),
                    created_at: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
                    updated_at: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
                },
                entries: Page {
                    items: vec![
                        "tr_no_art".to_owned(),
                        "tr_no_art".to_owned(),
                        "tr1".to_owned(),
                    ],
                    next: None,
                },
            });
        }
        let guard = self.items.lock().unwrap();
        let Some((summary, tracks)) = guard.get(id) else {
            return Err(StubFailure::not_found());
        };
        if &summary.owner != actor && !summary.public {
            return Err(StubFailure::not_found());
        }
        Ok(PlaylistDetail {
            summary: summary.clone(),
            entries: Page {
                items: tracks.clone(),
                next: None,
            },
        })
    }

    fn create(
        &self,
        _: &Ctx,
        actor: &UserName,
        input: &CreatePlaylist<'_>,
    ) -> Fallible<PlaylistSummary> {
        let summary = PlaylistSummary {
            id: "pl_new".to_owned(),
            name: input.name.to_owned(),
            comment: input.comment.map(str::to_owned),
            owner: actor.clone(),
            public: input.public,
            song_count: u64::try_from(input.tracks.len()).unwrap(),
            duration: Duration::ZERO,
            created_at: UNIX_EPOCH + Duration::from_secs(1_700_000_001),
            updated_at: UNIX_EPOCH + Duration::from_secs(1_700_000_001),
        };
        let tracks: Vec<String> = input.tracks.iter().map(|s| (*s).to_owned()).collect();
        self.items
            .lock()
            .unwrap()
            .insert(summary.id.clone(), (summary.clone(), tracks));
        Ok(summary)
    }

    fn update(
        &self,
        _: &Ctx,
        actor: &UserName,
        id: &str,
        changes: &UpdatePlaylist<'_>,
    ) -> Fallible<PlaylistSummary> {
        let mut guard = self.items.lock().unwrap();
        let Some((summary, tracks)) = guard.get_mut(id) else {
            return Err(StubFailure::not_found());
        };
        if &summary.owner != actor {
            return Err(StubFailure::forbidden());
        }
        if let Some(expected) = changes.expected_updated_at
            && expected != summary.updated_at
        {
            return Err(StubFailure::conflict());
        }
        if let Some(name) = changes.name {
            name.clone_into(&mut summary.name);
        }
        if let Some(comment) = changes.comment {
            summary.comment = comment.map(str::to_owned);
        }
        if let Some(public) = changes.public {
            summary.public = public;
        }
        if let Some(replace) = changes.replace_tracks {
            *tracks = replace.iter().map(|s| (*s).to_owned()).collect();
        }
        for &idx in changes.remove_indices.iter().rev() {
            if idx < tracks.len() {
                tracks.remove(idx);
            }
        }
        for &id in changes.add_tracks {
            tracks.push(id.to_owned());
        }
        summary.song_count = u64::try_from(tracks.len()).unwrap();
        summary.updated_at += Duration::from_millis(500);
        Ok(summary.clone())
    }

    fn delete(&self, _: &Ctx, actor: &UserName, id: &str) -> Fallible {
        let mut guard = self.items.lock().unwrap();
        let Some((summary, _)) = guard.get(id) else {
            return Err(StubFailure::not_found());
        };
        if &summary.owner != actor {
            return Err(StubFailure::forbidden());
        }
        guard.remove(id);
        Ok(())
    }

    fn sync_since(
        &self,
        _: &Ctx,
        actor: &UserName,
        cursor: SyncCursor,
        _: usize,
    ) -> Fallible<PlaylistSyncPage> {
        let guard = self.items.lock().unwrap();
        let (playlists, tombstones) = match cursor {
            SyncCursor::Bootstrap { .. } | SyncCursor::Delta(0) => (
                guard
                    .values()
                    .filter(|(s, _)| &s.owner == actor || s.public)
                    .map(|(s, _)| s.clone())
                    .collect(),
                Vec::new(),
            ),
            SyncCursor::Delta(since) => (
                Vec::new(),
                if since < 2 {
                    vec![PlaylistTombstone {
                        seq: 2,
                        id: "pl_old".to_owned(),
                    }]
                } else {
                    Vec::new()
                },
            ),
        };
        Ok(PlaylistSyncPage {
            latest_seq: 2,
            next_cursor: SyncCursor::Delta(2),
            has_more: false,
            reset_required: false,
            playlists,
            tombstones,
        })
    }
}
