//! Catalog port stub for `crates/modules/api/tests/`.

#![expect(
    clippy::unwrap_used,
    reason = "stub mutex lock failures must abort tests"
)]

use super::SCAN_PERM;
pub(crate) use super::fixtures::{ART_HASH_ID, MockFolders, StubFailure};
use super::fixtures::{sample_album, sample_artist, sample_track};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};
use timbre_kernel::catalog::{
    Album, AlbumDetail, AlbumOrder, Artist, ArtistDetail, Catalog, CatalogEntityKind,
    CatalogSyncPage, CatalogTombstone, Genre, LyricLine, Lyrics, MediaSource, OpenedMedia,
    RandomTracksFilter, ScanStatus, SearchResults, SearchWindows, Track, WordCue,
};
use timbre_kernel::{Ctx, Fallible, Page, PageRequest, Port};

pub(crate) struct MockCatalog {
    pub(crate) sync_reset_below: Mutex<u64>,
    pub(crate) last_scan_full: Mutex<Option<bool>>,
}

impl MockCatalog {
    pub(crate) fn new() -> Self {
        Self {
            sync_reset_below: Mutex::new(0),
            last_scan_full: Mutex::new(None),
        }
    }
}

impl Port for MockCatalog {}

impl Catalog for MockCatalog {
    fn artists(&self, _: &Ctx, _: PageRequest<'_>) -> Fallible<Page<Artist>> {
        Ok(Page {
            items: vec![sample_artist()],
            next: None,
        })
    }

    fn artist(&self, _: &Ctx, id: &str, _: PageRequest<'_>) -> Fallible<ArtistDetail> {
        if id != "ar1" {
            return Err(StubFailure::not_found());
        }
        Ok(ArtistDetail {
            artist: sample_artist(),
            albums: Page {
                items: vec![sample_album()],
                next: None,
            },
        })
    }

    fn album(&self, _: &Ctx, id: &str, _: PageRequest<'_>) -> Fallible<AlbumDetail> {
        if id != "al1" {
            return Err(StubFailure::not_found());
        }
        Ok(AlbumDetail {
            album: sample_album(),
            tracks: Page {
                items: vec![sample_track()],
                next: None,
            },
        })
    }

    fn track(&self, _: &Ctx, id: &str) -> Fallible<Track> {
        if id == "tr_err500" {
            return Err(StubFailure::storage_error(500));
        }
        if id != "tr1" {
            return Err(StubFailure::not_found());
        }
        Ok(sample_track())
    }

    fn tracks(&self, _: &Ctx, ids: &[&str], _: PageRequest<'_>) -> Fallible<Page<Track>> {
        let items = ids
            .iter()
            .filter(|&&id| id == "tr1")
            .map(|_| sample_track())
            .collect();
        Ok(Page { items, next: None })
    }

    fn track_durations(&self, _: &Ctx, _: &[&str]) -> Fallible<Vec<(String, Duration)>> {
        Ok(vec![("tr1".to_owned(), Duration::from_secs(180))])
    }

    fn albums_by_ids(&self, _: &Ctx, ids: &[&str], _: PageRequest<'_>) -> Fallible<Page<Album>> {
        let items = ids
            .iter()
            .filter(|&&id| id == "al1")
            .map(|_| sample_album())
            .collect();
        Ok(Page { items, next: None })
    }

    fn artists_by_ids(&self, _: &Ctx, ids: &[&str], _: PageRequest<'_>) -> Fallible<Page<Artist>> {
        let items = ids
            .iter()
            .filter(|&&id| id == "ar1")
            .map(|_| sample_artist())
            .collect();
        Ok(Page { items, next: None })
    }

    fn albums(&self, _: &Ctx, _: AlbumOrder<'_>, page: PageRequest<'_>) -> Fallible<Page<Album>> {
        let offset = page
            .cursor
            .and_then(|c| c.as_str().parse::<usize>().ok())
            .unwrap_or(0);
        let mut all = vec![sample_album()];
        let mut second = sample_album();
        "al2".clone_into(&mut second.id);
        "Second Light".clone_into(&mut second.name);
        all.push(second);
        let end = offset.saturating_add(page.limit).min(all.len());
        let items = all.get(offset..end).unwrap_or(&[]).to_vec();
        let next = (end < all.len()).then(|| timbre_kernel::Cursor::new(end.to_string()));
        Ok(Page { items, next })
    }

    fn genres(&self, _: &Ctx, _: PageRequest<'_>) -> Fallible<Page<Genre>> {
        Ok(Page {
            items: vec![Genre {
                name: "Ambient".to_owned(),
                album_count: 1,
                track_count: 1,
            }],
            next: None,
        })
    }

    fn tracks_by_genre(&self, _: &Ctx, _: &str, _: usize, _: usize) -> Fallible<Page<Track>> {
        Ok(Page {
            items: vec![sample_track()],
            next: None,
        })
    }

    fn random_tracks(&self, _: &Ctx, _: RandomTracksFilter<'_>, _: usize) -> Fallible<Vec<Track>> {
        Ok(vec![sample_track()])
    }

    fn artist_tracks(&self, _: &Ctx, artist_id: &str, _: PageRequest<'_>) -> Fallible<Page<Track>> {
        if artist_id != "ar1" {
            return Err(StubFailure::not_found());
        }
        Ok(Page {
            items: vec![sample_track()],
            next: None,
        })
    }

    fn search(&self, _: &Ctx, _: &str, _: SearchWindows) -> Fallible<SearchResults> {
        Ok(SearchResults {
            artists: Page {
                items: vec![sample_artist()],
                next: None,
            },
            albums: Page {
                items: vec![sample_album()],
                next: None,
            },
            tracks: Page {
                items: vec![sample_track()],
                next: None,
            },
        })
    }

    fn lyrics(&self, _: &Ctx, id: &str, _: PageRequest<'_>) -> Fallible<Page<Lyrics>> {
        if id != "tr1" {
            return Err(StubFailure::not_found());
        }
        Ok(Page {
            items: vec![Lyrics {
                language: Some("eng".to_owned()),
                description: None,
                synced: true,
                lines: vec![LyricLine {
                    start: Some(Duration::from_secs(1)),
                    text: Arc::from("Lead word"),
                    words: vec![
                        WordCue {
                            start: Duration::from_secs(1),
                            text: Arc::from("Lead "),
                        },
                        WordCue {
                            start: Duration::from_millis(1500),
                            text: Arc::from("word"),
                        },
                    ],
                }],
            }],
            next: None,
        })
    }

    fn media_source(&self, _: &Ctx, track: &str) -> Fallible<MediaSource> {
        let (container, codec, bitrate_kbps) = match track {
            "tr1" => ("flac", "flac", 900),
            "tr_mp4_flac" => ("mp4", "flac", 900),
            "tr_mp4_mp3" => ("mp4", "mp3", 320),
            "tr_aiff_alac" => ("aiff", "alac", 850),
            "tr_aac" => ("mp4", "aac", 128),
            _ => return Err(StubFailure::not_found()),
        };
        Ok(MediaSource {
            path: PathBuf::from("/secret/host/path/dawn.flac"),
            container: container.to_owned(),
            codec: codec.to_owned(),
            bitrate_kbps: Some(bitrate_kbps),
            sample_rate: Some(44_100),
            channels: Some(2),
            bit_depth: Some(16),
            duration: Duration::from_secs(180),
            size: 12_000_000,
        })
    }

    fn open_media(&self, _: &Ctx, _: &str) -> Fallible<OpenedMedia> {
        Err(StubFailure::not_found())
    }

    fn scan_status(&self, _: &Ctx) -> Fallible<ScanStatus> {
        Ok(ScanStatus {
            scanning: false,
            tracks: 1,
            folders: 2,
            tag_reads: 1,
            unreadable: 0,
            finished: Some(UNIX_EPOCH + Duration::from_secs(1_700_000_101)),
        })
    }

    fn start_scan(&self, ctx: &Ctx, full: bool) -> Fallible<ScanStatus> {
        if !ctx.principal().is_some_and(|p| p.has(SCAN_PERM)) {
            return Err(StubFailure::forbidden());
        }
        *self.last_scan_full.lock().unwrap() = Some(full);
        Ok(ScanStatus {
            scanning: true,
            tracks: 1,
            folders: 2,
            tag_reads: 1,
            unreadable: 0,
            finished: None,
        })
    }

    fn sync_since(&self, _: &Ctx, since: u64, limit: usize) -> Fallible<CatalogSyncPage> {
        let floor = *self.sync_reset_below.lock().unwrap();
        if since > 0 && (since < floor || since > 5) {
            return Ok(CatalogSyncPage {
                latest_seq: 5,
                next_since: 0,
                has_more: false,
                reset_required: true,
                artists: Vec::new(),
                albums: Vec::new(),
                tracks: Vec::new(),
                tombstones: Vec::new(),
            });
        }
        if since == 0 && limit == 1 {
            return Ok(CatalogSyncPage {
                latest_seq: 5,
                next_since: 2,
                has_more: true,
                reset_required: false,
                artists: vec![sample_artist()],
                albums: Vec::new(),
                tracks: Vec::new(),
                tombstones: Vec::new(),
            });
        }
        Ok(CatalogSyncPage {
            latest_seq: 5,
            next_since: 5,
            has_more: false,
            reset_required: false,
            artists: if since == 0 {
                vec![sample_artist()]
            } else {
                Vec::new()
            },
            albums: if since < 3 {
                vec![sample_album()]
            } else {
                Vec::new()
            },
            tracks: if since < 4 {
                vec![sample_track()]
            } else {
                Vec::new()
            },
            tombstones: if since < 5 {
                vec![CatalogTombstone {
                    seq: 5,
                    kind: CatalogEntityKind::Track,
                    id: "tr_deleted".to_owned(),
                }]
            } else {
                Vec::new()
            },
        })
    }
}
