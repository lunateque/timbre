//! Activity port stub for `crates/modules/api/tests/`.

#![expect(
    clippy::unwrap_used,
    reason = "stub mutex lock failures must abort tests"
)]

use super::catalog::StubFailure;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use timbre_kernel::activity::{
    Activity, ActivitySyncPage, ActivityTombstone, ActivityTombstoneKind, AlbumActivityList,
    AlbumStats, Bookmark, ItemKind, NowPlayingEntry, PlayQueue, RatedItem, SaveBookmark,
    SavePlayQueue, Scrobble, StarredItem, SyncedRating, SyncedStar, TrackStats,
};
use timbre_kernel::identity::UserName;
use timbre_kernel::{Ctx, Fallible, Page, PageRequest, Port, SyncCursor};

pub(crate) struct MockActivity {
    pub(crate) plays: Mutex<u64>,
    pub(crate) seen_ops: Mutex<HashSet<String>>,
    pub(crate) stars: Mutex<HashSet<(ItemKind, String)>>,
    pub(crate) ratings: Mutex<HashMap<(ItemKind, String), u8>>,
    pub(crate) queue: Mutex<Option<PlayQueue>>,
    pub(crate) bookmarks: Mutex<HashMap<String, Bookmark>>,
}

impl MockActivity {
    pub(crate) fn new() -> Self {
        Self {
            plays: Mutex::new(0),
            seen_ops: Mutex::new(HashSet::new()),
            stars: Mutex::new(HashSet::new()),
            ratings: Mutex::new(HashMap::new()),
            queue: Mutex::new(None),
            bookmarks: Mutex::new(HashMap::new()),
        }
    }
}

impl Port for MockActivity {}

impl Activity for MockActivity {
    fn star(&self, _: &Ctx, _: &UserName, kind: ItemKind, ids: &[&str]) -> Fallible {
        let mut s = self.stars.lock().unwrap();
        for &id in ids {
            s.insert((kind, id.to_owned()));
        }
        Ok(())
    }
    fn unstar(&self, _: &Ctx, _: &UserName, kind: ItemKind, ids: &[&str]) -> Fallible {
        let mut s = self.stars.lock().unwrap();
        for &id in ids {
            s.remove(&(kind, id.to_owned()));
        }
        Ok(())
    }
    fn starred(
        &self,
        _: &Ctx,
        _: &UserName,
        _: ItemKind,
        _: PageRequest<'_>,
    ) -> Fallible<Page<StarredItem>> {
        Ok(Page {
            items: Vec::new(),
            next: None,
        })
    }
    fn starred_by_ids(
        &self,
        _: &Ctx,
        _: &UserName,
        _: ItemKind,
        _: &[&str],
    ) -> Fallible<Vec<StarredItem>> {
        Ok(Vec::new())
    }
    fn set_rating(&self, _: &Ctx, _: &UserName, kind: ItemKind, id: &str, rating: u8) -> Fallible {
        let mut r = self.ratings.lock().unwrap();
        if rating == 0 {
            r.remove(&(kind, id.to_owned()));
        } else {
            r.insert((kind, id.to_owned()), rating);
        }
        Ok(())
    }
    fn ratings(&self, _: &Ctx, _: &UserName, _: ItemKind, _: &[&str]) -> Fallible<Vec<RatedItem>> {
        Ok(Vec::new())
    }
    fn scrobble(&self, _: &Ctx, _: &UserName, entry: &Scrobble<'_>) -> Fallible {
        if entry.submission {
            if let Some(op_id) = entry.op_id
                && !self.seen_ops.lock().unwrap().insert(op_id.to_owned())
            {
                return Ok(());
            }
            *self.plays.lock().unwrap() += 1;
        }
        Ok(())
    }
    fn now_playing(
        &self,
        _: &Ctx,
        _: Option<&UserName>,
        _: PageRequest<'_>,
    ) -> Fallible<Page<NowPlayingEntry>> {
        Ok(Page {
            items: Vec::new(),
            next: None,
        })
    }
    fn track_stats(&self, _: &Ctx, _: &UserName, _: &[&str]) -> Fallible<Vec<TrackStats>> {
        Ok(Vec::new())
    }
    fn album_stats(&self, _: &Ctx, _: &UserName, _: &[&str]) -> Fallible<Vec<AlbumStats>> {
        Ok(Vec::new())
    }
    fn top_tracks(
        &self,
        _: &Ctx,
        _: Option<&UserName>,
        _: PageRequest<'_>,
    ) -> Fallible<Page<TrackStats>> {
        Ok(Page {
            items: Vec::new(),
            next: None,
        })
    }
    fn albums(
        &self,
        _: &Ctx,
        _: &UserName,
        list: AlbumActivityList,
        _: PageRequest<'_>,
    ) -> Fallible<Page<String>> {
        let items = if list == AlbumActivityList::Starred
            && self
                .stars
                .lock()
                .unwrap()
                .contains(&(ItemKind::Album, "al1".to_owned()))
        {
            vec!["al1".to_owned()]
        } else {
            Vec::new()
        };
        Ok(Page { items, next: None })
    }
    fn play_queue(&self, _: &Ctx, _: &UserName) -> Fallible<Option<PlayQueue>> {
        Ok(self.queue.lock().unwrap().clone())
    }
    fn save_play_queue(&self, _: &Ctx, _: &UserName, queue: &SavePlayQueue<'_>) -> Fallible {
        let mut slot = self.queue.lock().unwrap();
        if queue.tracks.is_empty() {
            *slot = None;
        } else {
            *slot = Some(PlayQueue {
                tracks: queue.tracks.iter().map(|s| (*s).to_owned()).collect(),
                current_index: queue.current_index,
                position_ms: queue.position_ms,
                changed_by: queue.changed_by.to_owned(),
                changed_at: UNIX_EPOCH + Duration::from_secs(1_700_000_002),
            });
        }
        Ok(())
    }
    fn bookmarks(&self, _: &Ctx, _: &UserName, _: PageRequest<'_>) -> Fallible<Page<Bookmark>> {
        Ok(Page {
            items: self.bookmarks.lock().unwrap().values().cloned().collect(),
            next: None,
        })
    }
    fn save_bookmark(&self, _: &Ctx, _: &UserName, bookmark: &SaveBookmark<'_>) -> Fallible {
        self.bookmarks.lock().unwrap().insert(
            bookmark.track.to_owned(),
            Bookmark {
                track: bookmark.track.to_owned(),
                position_ms: bookmark.position_ms,
                comment: bookmark.comment.map(str::to_owned),
                created_at: UNIX_EPOCH + Duration::from_secs(1_700_000_003),
                updated_at: UNIX_EPOCH + Duration::from_millis(1_700_000_003_500),
            },
        );
        Ok(())
    }
    fn delete_bookmark(&self, _: &Ctx, _: &UserName, track: &str) -> Fallible {
        if self.bookmarks.lock().unwrap().remove(track).is_none() {
            return Err(StubFailure::not_found());
        }
        Ok(())
    }
    fn sync_since(
        &self,
        _: &Ctx,
        _: &UserName,
        cursor: SyncCursor,
        _: usize,
    ) -> Fallible<ActivitySyncPage> {
        let ts = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_004);
        let is_bootstrap = matches!(cursor, SyncCursor::Bootstrap { .. } | SyncCursor::Delta(0));
        let since = match cursor {
            SyncCursor::Bootstrap { .. } => 0,
            SyncCursor::Delta(s) => s,
        };
        Ok(ActivitySyncPage {
            latest_seq: 3,
            next_cursor: SyncCursor::Delta(3),
            has_more: false,
            reset_required: false,
            stars: if is_bootstrap {
                vec![SyncedStar {
                    kind: ItemKind::Track,
                    id: "tr1".to_owned(),
                    starred_at: ts,
                }]
            } else {
                Vec::new()
            },
            ratings: if is_bootstrap {
                vec![SyncedRating {
                    kind: ItemKind::Track,
                    id: "tr1".to_owned(),
                    rating: 5,
                    updated_at: ts,
                }]
            } else {
                Vec::new()
            },
            track_plays: Vec::new(),
            bookmarks: Vec::new(),
            play_queue: self.queue.lock().unwrap().clone(),
            tombstones: if !is_bootstrap && since < 3 {
                vec![ActivityTombstone {
                    seq: 3,
                    kind: ActivityTombstoneKind::Star(ItemKind::Album),
                    id: "al_old".to_owned(),
                }]
            } else {
                Vec::new()
            },
        })
    }
}
