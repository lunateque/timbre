use super::slice_page;
use std::time::{Duration, UNIX_EPOCH};
use timbre_kernel::catalog::{
    Album, AlbumDetail, AlbumOrder, Artist, ArtistDetail, Catalog, ExplicitStatus, Genre, Lyrics,
    MediaSource, OpenedMedia, RandomTracksFilter, ReplayGain, ScanStatus, SearchResults,
    SearchWindows, Track,
};
use timbre_kernel::{Ctx, Fallible, Page, PageRequest, Port};

pub(in crate::tests) struct FakeCatalog {
    pub(in crate::tests) artists: Vec<Artist>,
    pub(in crate::tests) albums: Vec<Album>,
    pub(in crate::tests) tracks: Vec<Track>,
}

impl FakeCatalog {
    pub(in crate::tests) fn sample() -> Self {
        let artists = vec![
            sample_artist("1", "Alpha & Sons"),
            sample_artist("2", "Beta Band"),
        ];
        let albums = vec![
            sample_album("1", "First Light", "Alpha & Sons", 2020, "Rock", 100),
            sample_album("2", "Second Dawn", "Beta Band", 2022, "Jazz", 200),
            sample_album("3", "Third Echo", "Alpha & Sons", 2024, "Rock", 300),
        ];
        let tracks = vec![
            sample_track("1", "Song One", "1", "First Light", "Alpha & Sons"),
            sample_track("2", "Song Two", "2", "Second Dawn", "Beta Band"),
        ];
        Self {
            artists,
            albums,
            tracks,
        }
    }
}

impl Port for FakeCatalog {}

impl Catalog for FakeCatalog {
    fn artists(&self, _ctx: &Ctx, page: PageRequest<'_>) -> Fallible<Page<Artist>> {
        Ok(slice_page(&self.artists, page))
    }

    fn artist(&self, _ctx: &Ctx, _id: &str, _albums: PageRequest<'_>) -> Fallible<ArtistDetail> {
        unreachable!("unused in legacy route tests")
    }

    fn album(&self, _ctx: &Ctx, _id: &str, _tracks: PageRequest<'_>) -> Fallible<AlbumDetail> {
        unreachable!("unused in legacy route tests")
    }

    fn track(&self, _ctx: &Ctx, _id: &str) -> Fallible<Track> {
        unreachable!("unused in legacy route tests")
    }

    fn tracks(&self, _ctx: &Ctx, ids: &[&str], _page: PageRequest<'_>) -> Fallible<Page<Track>> {
        let items = ids
            .iter()
            .filter_map(|id| self.tracks.iter().find(|t| t.id == *id).cloned())
            .collect();
        Ok(Page { items, next: None })
    }

    fn track_durations(&self, _ctx: &Ctx, _ids: &[&str]) -> Fallible<Vec<(String, Duration)>> {
        Ok(Vec::new())
    }

    fn albums_by_ids(
        &self,
        _ctx: &Ctx,
        ids: &[&str],
        _page: PageRequest<'_>,
    ) -> Fallible<Page<Album>> {
        let items = ids
            .iter()
            .filter_map(|id| self.albums.iter().find(|a| a.id == *id).cloned())
            .collect();
        Ok(Page { items, next: None })
    }

    fn artists_by_ids(
        &self,
        _ctx: &Ctx,
        ids: &[&str],
        _page: PageRequest<'_>,
    ) -> Fallible<Page<Artist>> {
        let items = ids
            .iter()
            .filter_map(|id| self.artists.iter().find(|a| a.id == *id).cloned())
            .collect();
        Ok(Page { items, next: None })
    }

    fn albums(
        &self,
        _ctx: &Ctx,
        order: AlbumOrder<'_>,
        page: PageRequest<'_>,
    ) -> Fallible<Page<Album>> {
        let mut list = self.albums.clone();
        match order {
            AlbumOrder::Newest => list.sort_by_key(|a| std::cmp::Reverse(a.created)),
            AlbumOrder::Name | AlbumOrder::Random => list.sort_by(|a, b| a.name.cmp(&b.name)),
            AlbumOrder::Artist => list.sort_by(|a, b| {
                a.display_artist
                    .cmp(&b.display_artist)
                    .then(a.name.cmp(&b.name))
            }),
            AlbumOrder::Year { from, to } => {
                let (lo, hi) = if from <= to { (from, to) } else { (to, from) };
                list.retain(|a| a.year.is_some_and(|y| y >= lo && y <= hi));
                if from <= to {
                    list.sort_by_key(|a| a.year.unwrap_or(0));
                } else {
                    list.sort_by_key(|a| std::cmp::Reverse(a.year));
                }
            }
            AlbumOrder::Genre(genre) => {
                list.retain(|a| a.genres.iter().any(|g| g.eq_ignore_ascii_case(genre)));
            }
        }
        Ok(slice_page(&list, page))
    }

    fn genres(&self, _ctx: &Ctx, _page: PageRequest<'_>) -> Fallible<Page<Genre>> {
        Ok(Page {
            items: Vec::new(),
            next: None,
        })
    }

    fn tracks_by_genre(
        &self,
        _ctx: &Ctx,
        _genre: &str,
        _count: usize,
        _offset: usize,
    ) -> Fallible<Page<Track>> {
        Ok(Page {
            items: Vec::new(),
            next: None,
        })
    }

    fn random_tracks(
        &self,
        _ctx: &Ctx,
        _filter: RandomTracksFilter<'_>,
        _limit: usize,
    ) -> Fallible<Vec<Track>> {
        Ok(Vec::new())
    }

    fn artist_tracks(
        &self,
        _ctx: &Ctx,
        _artist_id: &str,
        _page: PageRequest<'_>,
    ) -> Fallible<Page<Track>> {
        Ok(Page {
            items: Vec::new(),
            next: None,
        })
    }

    fn search(&self, _ctx: &Ctx, query: &str, windows: SearchWindows) -> Fallible<SearchResults> {
        let needle = query.to_ascii_lowercase();
        let artists = self
            .artists
            .iter()
            .filter(|a| needle.is_empty() || a.name.to_ascii_lowercase().contains(&needle))
            .skip(windows.artists.offset)
            .take(windows.artists.count)
            .cloned()
            .collect();
        let albums = self
            .albums
            .iter()
            .filter(|a| needle.is_empty() || a.name.to_ascii_lowercase().contains(&needle))
            .skip(windows.albums.offset)
            .take(windows.albums.count)
            .cloned()
            .collect();
        let tracks = self
            .tracks
            .iter()
            .filter(|t| needle.is_empty() || t.title.to_ascii_lowercase().contains(&needle))
            .skip(windows.tracks.offset)
            .take(windows.tracks.count)
            .cloned()
            .collect();
        Ok(SearchResults {
            artists: Page {
                items: artists,
                next: None,
            },
            albums: Page {
                items: albums,
                next: None,
            },
            tracks: Page {
                items: tracks,
                next: None,
            },
        })
    }

    fn lyrics(&self, _ctx: &Ctx, _id: &str, _page: PageRequest<'_>) -> Fallible<Page<Lyrics>> {
        Ok(Page {
            items: Vec::new(),
            next: None,
        })
    }

    fn media_source(&self, _ctx: &Ctx, _track: &str) -> Fallible<MediaSource> {
        unreachable!("unused")
    }

    fn open_media(&self, _ctx: &Ctx, _track: &str) -> Fallible<OpenedMedia> {
        unreachable!("unused")
    }

    fn scan_status(&self, _ctx: &Ctx) -> Fallible<ScanStatus> {
        Ok(ScanStatus::default())
    }

    fn start_scan(&self, _ctx: &Ctx, _full: bool) -> Fallible<ScanStatus> {
        Ok(ScanStatus::default())
    }

    fn sync_since(
        &self,
        _ctx: &Ctx,
        _cursor: timbre_kernel::SyncCursor,
        _limit: usize,
    ) -> Fallible<timbre_kernel::catalog::CatalogSyncPage> {
        unreachable!()
    }
}

fn sample_artist(id: &str, name: &str) -> Artist {
    Artist {
        id: id.to_owned(),
        name: name.to_owned(),
        sort_name: None,
        order_name: name.to_ascii_lowercase(),
        musicbrainz_id: None,
        roles: vec!["artist".to_owned()],
        album_count: 1,
        cover_art: None,
    }
}

fn sample_album(
    id: &str,
    name: &str,
    artist: &str,
    year: u32,
    genre: &str,
    created_secs: u64,
) -> Album {
    Album {
        id: id.to_owned(),
        name: name.to_owned(),
        sort_name: None,
        order_name: name.to_ascii_lowercase(),
        display_artist: artist.to_owned(),
        credits: Vec::new(),
        musicbrainz_id: None,
        release_group_id: None,
        version: Some("Deluxe".to_owned()),
        release_types: Vec::new(),
        compilation: None,
        year: Some(year),
        original_release_date: None,
        release_date: None,
        disc_titles: Vec::new(),
        record_labels: Vec::new(),
        moods: Vec::new(),
        genres: vec![genre.to_owned()],
        explicit_status: Some(ExplicitStatus::None),
        cover_art: None,
        song_count: 1,
        duration: Duration::from_secs(180),
        created: UNIX_EPOCH + Duration::from_secs(1_700_000_000 + created_secs),
    }
}

fn sample_track(id: &str, title: &str, album_id: &str, album: &str, artist: &str) -> Track {
    Track {
        id: id.to_owned(),
        title: title.to_owned(),
        sort_name: None,
        album_id: album_id.to_owned(),
        album: album.to_owned(),
        display_artist: artist.to_owned(),
        display_album_artist: artist.to_owned(),
        display_composer: String::new(),
        credits: Vec::new(),
        track_number: Some(1),
        disc_number: Some(1),
        year: Some(2020),
        genres: vec!["Rock".to_owned()],
        musicbrainz_id: None,
        isrc: Vec::new(),
        moods: Vec::new(),
        bpm: None,
        comment: None,
        media_type: None,
        explicit_status: Some(ExplicitStatus::None),
        movements: Vec::new(),
        groupings: Vec::new(),
        works: Vec::new(),
        show_movement: None,
        replay_gain: ReplayGain::default(),
        cover_art: None,
        duration: Duration::from_secs(180),
        size: 1_048_576,
        bitrate_kbps: Some(320),
        sample_rate: Some(44_100),
        channels: Some(2),
        bit_depth: Some(16),
        suffix: "flac".to_owned(),
        container: Some("flac".to_owned()),
        codec: Some("flac".to_owned()),
        validator: None,
        created: UNIX_EPOCH + Duration::from_secs(1_700_000_000),
    }
}
