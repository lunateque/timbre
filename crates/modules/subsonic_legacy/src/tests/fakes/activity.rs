use super::slice_page;
use std::time::{Duration, UNIX_EPOCH};
use timbre_kernel::activity::{
    Activity, AlbumActivityList, AlbumStats, Bookmark, ItemKind, NowPlayingEntry, PlayQueue,
    RatedItem, SaveBookmark, SavePlayQueue, Scrobble, StarredItem, TrackStats,
};
use timbre_kernel::identity::UserName;
use timbre_kernel::{Ctx, Fallible, Page, PageRequest, Port};

pub(in crate::tests) struct FakeActivity {
    pub(in crate::tests) starred_artists: Vec<String>,
    pub(in crate::tests) starred_albums: Vec<String>,
    pub(in crate::tests) starred_tracks: Vec<String>,
    pub(in crate::tests) frequent_albums: Vec<String>,
}

impl FakeActivity {
    pub(in crate::tests) fn sample() -> Self {
        Self {
            starred_artists: vec!["1".to_owned()],
            starred_albums: vec!["2".to_owned()],
            starred_tracks: vec!["1".to_owned()],
            frequent_albums: vec!["3".to_owned(), "1".to_owned()],
        }
    }

    fn starred_list(&self, kind: ItemKind) -> &[String] {
        match kind {
            ItemKind::Artist => &self.starred_artists,
            ItemKind::Album => &self.starred_albums,
            ItemKind::Track => &self.starred_tracks,
        }
    }
}

impl Port for FakeActivity {}

impl Activity for FakeActivity {
    fn star(&self, _ctx: &Ctx, _user: &UserName, _kind: ItemKind, _ids: &[&str]) -> Fallible {
        Ok(())
    }

    fn unstar(&self, _ctx: &Ctx, _user: &UserName, _kind: ItemKind, _ids: &[&str]) -> Fallible {
        Ok(())
    }

    fn starred(
        &self,
        _ctx: &Ctx,
        _user: &UserName,
        kind: ItemKind,
        page: PageRequest<'_>,
    ) -> Fallible<Page<StarredItem>> {
        let items: Vec<StarredItem> = self
            .starred_list(kind)
            .iter()
            .map(|id| StarredItem {
                id: id.clone(),
                starred_at: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
            })
            .collect();
        Ok(slice_page(&items, page))
    }

    fn starred_by_ids(
        &self,
        _ctx: &Ctx,
        _user: &UserName,
        kind: ItemKind,
        ids: &[&str],
    ) -> Fallible<Vec<StarredItem>> {
        let list = self.starred_list(kind);
        Ok(ids
            .iter()
            .filter(|id| list.iter().any(|s| s == **id))
            .map(|id| StarredItem {
                id: (*id).to_owned(),
                starred_at: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
            })
            .collect())
    }

    fn set_rating(
        &self,
        _ctx: &Ctx,
        _user: &UserName,
        _kind: ItemKind,
        _id: &str,
        _rating: u8,
    ) -> Fallible {
        Ok(())
    }

    fn ratings(
        &self,
        _ctx: &Ctx,
        _user: &UserName,
        _kind: ItemKind,
        _ids: &[&str],
    ) -> Fallible<Vec<RatedItem>> {
        Ok(Vec::new())
    }

    fn scrobble(&self, _ctx: &Ctx, _user: &UserName, _entry: &Scrobble<'_>) -> Fallible {
        Ok(())
    }

    fn now_playing(
        &self,
        _ctx: &Ctx,
        _user: Option<&UserName>,
        _page: PageRequest<'_>,
    ) -> Fallible<Page<NowPlayingEntry>> {
        Ok(Page {
            items: Vec::new(),
            next: None,
        })
    }

    fn track_stats(
        &self,
        _ctx: &Ctx,
        _user: &UserName,
        _ids: &[&str],
    ) -> Fallible<Vec<TrackStats>> {
        Ok(Vec::new())
    }

    fn album_stats(
        &self,
        _ctx: &Ctx,
        _user: &UserName,
        _ids: &[&str],
    ) -> Fallible<Vec<AlbumStats>> {
        Ok(Vec::new())
    }

    fn top_tracks(
        &self,
        _ctx: &Ctx,
        _user: Option<&UserName>,
        _page: PageRequest<'_>,
    ) -> Fallible<Page<TrackStats>> {
        Ok(Page {
            items: Vec::new(),
            next: None,
        })
    }

    fn albums(
        &self,
        _ctx: &Ctx,
        _user: &UserName,
        list: AlbumActivityList,
        page: PageRequest<'_>,
    ) -> Fallible<Page<String>> {
        let ids = match list {
            AlbumActivityList::Frequent | AlbumActivityList::Recent => &self.frequent_albums,
            AlbumActivityList::Highest | AlbumActivityList::Starred => &self.starred_albums,
        };
        Ok(slice_page(ids, page))
    }

    fn play_queue(&self, _ctx: &Ctx, _user: &UserName) -> Fallible<Option<PlayQueue>> {
        Ok(None)
    }

    fn save_play_queue(
        &self,
        _ctx: &Ctx,
        _user: &UserName,
        _queue: &SavePlayQueue<'_>,
    ) -> Fallible {
        Ok(())
    }

    fn bookmarks(
        &self,
        _ctx: &Ctx,
        _user: &UserName,
        _page: PageRequest<'_>,
    ) -> Fallible<Page<Bookmark>> {
        Ok(Page {
            items: Vec::new(),
            next: None,
        })
    }

    fn save_bookmark(
        &self,
        _ctx: &Ctx,
        _user: &UserName,
        _bookmark: &SaveBookmark<'_>,
    ) -> Fallible {
        Ok(())
    }

    fn delete_bookmark(&self, _ctx: &Ctx, _user: &UserName, _track: &str) -> Fallible {
        Ok(())
    }

    fn sync_since(
        &self,
        _ctx: &Ctx,
        _user: &UserName,
        _cursor: timbre_kernel::SyncCursor,
        _limit: usize,
    ) -> Fallible<timbre_kernel::activity::ActivitySyncPage> {
        unreachable!()
    }
}
