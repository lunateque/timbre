//! Fake catalog and synthetic WAV fixture builder for `stream` integration tests.

#![expect(
    clippy::unwrap_used,
    reason = "test fixture setup failures must fail the test"
)]

use std::collections::HashMap;
use std::f64::consts::PI;
use std::fs::File;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use timbre_kernel::catalog::{
    Album, AlbumDetail, AlbumOrder, Artist, ArtistDetail, Catalog, CatalogSyncPage, Genre, Lyrics,
    MediaSource, OpenedMedia, ScanStatus, SearchResults, SearchWindows, Track,
};
use timbre_kernel::page::{Page, PageRequest};
use timbre_kernel::{Ctx, Failure, FailureCode, Fallible, Port, SyncCursor};

#[derive(Clone)]
pub(crate) struct FakeEntry {
    pub(crate) path: PathBuf,
    pub(crate) source: MediaSource,
}

#[derive(Default)]
pub(crate) struct FakeCatalog {
    entries: Mutex<HashMap<String, FakeEntry>>,
}

impl FakeCatalog {
    pub(crate) fn insert(&self, id: &str, entry: FakeEntry) {
        self.entries.lock().unwrap().insert(id.to_owned(), entry);
    }
}

impl Port for FakeCatalog {}

#[derive(Debug)]
struct MissingTrack;

impl Failure for MissingTrack {
    fn code(&self) -> FailureCode {
        FailureCode::new("test.missing")
    }
    fn status(&self) -> u16 {
        404
    }
    fn public_message(&self) -> &'static str {
        "missing"
    }
}

impl Catalog for FakeCatalog {
    fn artists(&self, _: &Ctx, _: PageRequest<'_>) -> Fallible<Page<Artist>> {
        unreachable!()
    }
    fn artist(&self, _: &Ctx, _: &str, _: PageRequest<'_>) -> Fallible<ArtistDetail> {
        unreachable!()
    }
    fn album(&self, _: &Ctx, _: &str, _: PageRequest<'_>) -> Fallible<AlbumDetail> {
        unreachable!()
    }
    fn track(&self, _: &Ctx, _: &str) -> Fallible<Track> {
        unreachable!()
    }
    fn tracks(&self, _: &Ctx, _: &[&str], _: PageRequest<'_>) -> Fallible<Page<Track>> {
        unreachable!()
    }
    fn track_durations(&self, _: &Ctx, _: &[&str]) -> Fallible<Vec<(String, Duration)>> {
        unreachable!()
    }
    fn albums_by_ids(&self, _: &Ctx, _: &[&str], _: PageRequest<'_>) -> Fallible<Page<Album>> {
        unreachable!()
    }
    fn artists_by_ids(&self, _: &Ctx, _: &[&str], _: PageRequest<'_>) -> Fallible<Page<Artist>> {
        unreachable!()
    }
    fn albums(&self, _: &Ctx, _: AlbumOrder, _: PageRequest<'_>) -> Fallible<Page<Album>> {
        unreachable!()
    }
    fn genres(&self, _: &Ctx, _: PageRequest<'_>) -> Fallible<Page<Genre>> {
        unreachable!()
    }
    fn tracks_by_genre(&self, _: &Ctx, _: &str, _: usize, _: usize) -> Fallible<Page<Track>> {
        unreachable!()
    }
    fn random_tracks(
        &self,
        _: &Ctx,
        _: timbre_kernel::catalog::RandomTracksFilter<'_>,
        _: usize,
    ) -> Fallible<Vec<Track>> {
        unreachable!()
    }
    fn artist_tracks(&self, _: &Ctx, _: &str, _: PageRequest<'_>) -> Fallible<Page<Track>> {
        unreachable!()
    }
    fn search(&self, _: &Ctx, _: &str, _: SearchWindows) -> Fallible<SearchResults> {
        unreachable!()
    }
    fn lyrics(&self, _: &Ctx, _: &str, _: PageRequest<'_>) -> Fallible<Page<Lyrics>> {
        unreachable!()
    }
    fn scan_status(&self, _: &Ctx) -> Fallible<ScanStatus> {
        unreachable!()
    }
    fn start_scan(&self, _: &Ctx, _: bool) -> Fallible<ScanStatus> {
        unreachable!()
    }
    fn sync_since(&self, _: &Ctx, _: SyncCursor, _: usize) -> Fallible<CatalogSyncPage> {
        unreachable!()
    }
    fn media_source(&self, _: &Ctx, track: &str) -> Fallible<MediaSource> {
        self.entries
            .lock()
            .unwrap()
            .get(track)
            .map(|e| e.source.clone())
            .ok_or_else(|| Box::new(MissingTrack) as Box<dyn Failure>)
    }
    fn open_media(&self, _: &Ctx, track: &str) -> Fallible<OpenedMedia> {
        let entry = self
            .entries
            .lock()
            .unwrap()
            .get(track)
            .cloned()
            .ok_or_else(|| Box::new(MissingTrack) as Box<dyn Failure>)?;
        let file = File::open(&entry.path).unwrap();
        let mut source = entry.source;
        source.size = file.metadata().unwrap().len();
        Ok(OpenedMedia { file, source })
    }
}

pub(crate) fn make_wav_sine(rate: u32, channels: u8, frames: usize) -> Vec<u8> {
    let ch = usize::from(channels);
    let mut data = Vec::with_capacity(frames * ch * 2);
    let sr = f64::from(rate);
    for i in 0..frames {
        let t = f64::from(u32::try_from(i).unwrap_or(0)) / sr;
        #[expect(clippy::cast_possible_truncation, reason = "test WAV PCM quantization")]
        let s = ((2.0 * PI * 440.0 * t).sin() * 18000.0).round() as i16;
        for _ in 0..ch {
            data.extend_from_slice(&s.to_le_bytes());
        }
    }
    let data_len = u32::try_from(data.len()).unwrap_or(0);
    let riff_size = 36u32.saturating_add(data_len);
    let block_align = u16::from(channels) * 2;
    let byte_rate = rate * u32::from(block_align);
    let mut out = Vec::with_capacity(44 + data.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&u16::from(channels).to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(&data);
    out
}
