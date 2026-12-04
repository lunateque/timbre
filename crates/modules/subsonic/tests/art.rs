//! Behavioral tests for `subsonic` `getCoverArt` parity: RFC 9110
//! `If-None-Match` wildcard rules, cached-file `HEAD` size cap, `Cache-Control`
//! for content-hashed vs mutable ids, and multi-track `pl-<id>` lookahead.

#![expect(
    clippy::unwrap_used,
    reason = "test fixture setup failures must fail the test"
)]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use timbre_edge_config::Config;
use timbre_kernel::artwork::{Artwork, Image, ImageBody};
use timbre_kernel::catalog::{
    Album, AlbumDetail, AlbumOrder, Artist, ArtistDetail, Catalog, CatalogSyncPage, Genre, Lyrics,
    MediaSource, OpenedMedia, RandomTracksFilter, ReplayGain, ScanStatus, SearchResults,
    SearchWindows, Track,
};
use timbre_kernel::credential::{Credential, CredentialKind, CredentialProvider, Verdict};
use timbre_kernel::http::{Body, Method, Request, Response};
use timbre_kernel::identity::{Identity, UserName};
use timbre_kernel::page::{Page, PageRequest};
use timbre_kernel::playlists::{
    CreatePlaylist, PlaylistDetail, PlaylistSummary, PlaylistSyncPage, Playlists, UpdatePlaylist,
};
use timbre_kernel::route::RouteMatch;
use timbre_kernel::testing::Shared;
use timbre_kernel::{
    BoxFuture, Ctx, Failure, FailureCode, Fallible, Format, Kernel, LogFilter, Logger, Port,
    Registry, Resources, SyncCursor, ThreadRuntime, block_on,
};

const HASHED_ART: &str = "al-1-0123456789abcdef0123456789abcdef";

#[derive(Debug)]
struct Missing;
impl Failure for Missing {
    fn code(&self) -> FailureCode {
        FailureCode::new("library.not_found")
    }
    fn status(&self) -> u16 {
        404
    }
    fn public_message(&self) -> &'static str {
        "not found"
    }
}

struct FakeAuth;
impl CredentialProvider for FakeAuth {
    fn check(&self, _: Ctx, _: Credential) -> BoxFuture<Verdict> {
        Box::pin(async {
            Verdict::Recognized(Identity {
                user: UserName::normalize("alice").unwrap(),
                permissions: vec![timbre_edge_subsonic::LISTEN],
                device: None,
            })
        })
    }
}

struct FakeArtwork(Mutex<Vec<PathBuf>>);
impl Drop for FakeArtwork {
    fn drop(&mut self) {
        if let Ok(paths) = self.0.get_mut() {
            for path in paths.drain(..) {
                let _ = std::fs::remove_file(path);
            }
        }
    }
}
impl Port for FakeArtwork {}
impl Artwork for FakeArtwork {
    fn image(&self, _: &Ctx, id: &str, _: Option<u32>) -> Fallible<Image> {
        if id == HASHED_ART {
            return Ok(Image {
                body: ImageBody::Bytes(b"PNGDATA".to_vec()),
                mime: "image/png".to_owned(),
                etag: "etag-art-1".to_owned(),
            });
        }
        if id == "al-2-fedcba9876543210fedcba9876543210" {
            let path = std::env::temp_dir().join(format!(
                "timbre-subsonic-art-big-{}.bin",
                std::process::id()
            ));
            let file = std::fs::OpenOptions::new()
                .create(true)
                .truncate(true)
                .read(true)
                .write(true)
                .open(&path)
                .unwrap();
            file.set_len(32 * 1024 * 1024 + 1).unwrap();
            self.0.lock().unwrap().push(path);
            return Ok(Image {
                body: ImageBody::CacheFile(file),
                mime: "image/jpeg".to_owned(),
                etag: "etag-big".to_owned(),
            });
        }
        Err(Box::new(Missing))
    }
}

fn stub_track(id: &str, cover_art: Option<&str>) -> Track {
    Track {
        id: id.to_owned(),
        title: id.to_owned(),
        sort_name: None,
        album_id: "1".to_owned(),
        album: "Album".to_owned(),
        display_artist: "Artist".to_owned(),
        display_album_artist: "Artist".to_owned(),
        display_composer: String::new(),
        credits: Vec::new(),
        track_number: None,
        disc_number: None,
        year: None,
        genres: Vec::new(),
        musicbrainz_id: None,
        isrc: Vec::new(),
        moods: Vec::new(),
        bpm: None,
        comment: None,
        media_type: None,
        explicit_status: None,
        movements: Vec::new(),
        groupings: Vec::new(),
        works: Vec::new(),
        show_movement: None,
        replay_gain: ReplayGain::default(),
        cover_art: cover_art.map(str::to_owned),
        duration: Duration::from_secs(120),
        size: 1024,
        bitrate_kbps: None,
        sample_rate: None,
        channels: None,
        bit_depth: None,
        suffix: "flac".to_owned(),
        container: Some("flac".to_owned()),
        codec: Some("flac".to_owned()),
        validator: None,
        created: UNIX_EPOCH,
    }
}

struct FakeCatalog;
impl Port for FakeCatalog {}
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
    fn track(&self, _: &Ctx, id: &str) -> Fallible<Track> {
        match id {
            "t1" => Ok(stub_track("t1", None)),
            "t2" => Ok(stub_track("t2", Some(HASHED_ART))),
            _ => Err(Box::new(Missing)),
        }
    }
    fn tracks(&self, ctx: &Ctx, ids: &[&str], _: PageRequest<'_>) -> Fallible<Page<Track>> {
        let items = ids
            .iter()
            .filter_map(|id| self.track(ctx, id).ok())
            .collect();
        Ok(Page { items, next: None })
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
    fn albums(&self, _: &Ctx, _: AlbumOrder<'_>, _: PageRequest<'_>) -> Fallible<Page<Album>> {
        unreachable!()
    }
    fn genres(&self, _: &Ctx, _: PageRequest<'_>) -> Fallible<Page<Genre>> {
        unreachable!()
    }
    fn tracks_by_genre(&self, _: &Ctx, _: &str, _: usize, _: usize) -> Fallible<Page<Track>> {
        unreachable!()
    }
    fn random_tracks(&self, _: &Ctx, _: RandomTracksFilter<'_>, _: usize) -> Fallible<Vec<Track>> {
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
    fn media_source(&self, _: &Ctx, _: &str) -> Fallible<MediaSource> {
        unreachable!()
    }
    fn open_media(&self, _: &Ctx, _: &str) -> Fallible<OpenedMedia> {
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
}

struct FakePlaylists;
impl Port for FakePlaylists {}
impl Playlists for FakePlaylists {
    fn list(
        &self,
        _: &Ctx,
        _: &UserName,
        _: Option<&UserName>,
        _: PageRequest<'_>,
    ) -> Fallible<Page<PlaylistSummary>> {
        unreachable!()
    }
    fn get(
        &self,
        _: &Ctx,
        actor: &UserName,
        id: &str,
        _: PageRequest<'_>,
    ) -> Fallible<PlaylistDetail> {
        if id != "p1" {
            return Err(Box::new(Missing));
        }
        Ok(PlaylistDetail {
            summary: PlaylistSummary {
                id: "p1".to_owned(),
                name: "Mix".to_owned(),
                comment: None,
                owner: actor.clone(),
                public: false,
                song_count: 2,
                duration: Duration::from_secs(240),
                created_at: UNIX_EPOCH,
                updated_at: UNIX_EPOCH,
            },
            entries: Page {
                items: vec!["t1".to_owned(), "t2".to_owned()],
                next: None,
            },
        })
    }
    fn create(&self, _: &Ctx, _: &UserName, _: &CreatePlaylist<'_>) -> Fallible<PlaylistSummary> {
        unreachable!()
    }
    fn update(
        &self,
        _: &Ctx,
        _: &UserName,
        _: &str,
        _: &UpdatePlaylist<'_>,
    ) -> Fallible<PlaylistSummary> {
        unreachable!()
    }
    fn delete(&self, _: &Ctx, _: &UserName, _: &str) -> Fallible {
        unreachable!()
    }
    fn sync_since(
        &self,
        _: &Ctx,
        _: &UserName,
        _: SyncCursor,
        _: usize,
    ) -> Fallible<PlaylistSyncPage> {
        unreachable!()
    }
}

fn build() -> Arc<Kernel> {
    let dir = std::env::temp_dir().join(format!("timbre-subsonic-art-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let cfg = dir.join("timbre.toml");
    std::fs::write(&cfg, "").unwrap();
    let resources = Resources::new()
        .with(Arc::new(Config::load(Some(&cfg)).unwrap()))
        .unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    let kernel = Registry::new()
        .module("subsonic", timbre_subsonic::register)
        .unwrap()
        .module("test", |r| {
            r.credential_provider(CredentialKind::ApiKey, Arc::new(FakeAuth))?;
            r.provide::<dyn Artwork>(Arc::new(FakeArtwork(Mutex::new(Vec::new()))))?;
            r.provide::<dyn Catalog>(Arc::new(FakeCatalog))?;
            r.provide::<dyn Playlists>(Arc::new(FakePlaylists))?;
            Ok(())
        })
        .unwrap()
        .finish_with_resources(
            Logger::new(
                LogFilter::default(),
                Format::Json,
                Box::new(Shared::default()),
                SystemTime::now,
            ),
            Arc::new(ThreadRuntime::new()),
            resources,
        );
    kernel.check_config().unwrap();
    kernel
}

fn call(kernel: &Arc<Kernel>, method: Method, id: &str, headers: &[(&str, &str)]) -> Response {
    let req = Request {
        method,
        path: "/rest/getCoverArt".to_owned(),
        param: None,
        params: Vec::new(),
        query: vec![
            ("apiKey".to_owned(), "k".to_owned()),
            ("id".to_owned(), id.to_owned()),
            ("f".to_owned(), "json".to_owned()),
        ],
        headers: headers
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.as_bytes().to_vec()))
            .collect(),
        peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 4533),
        client: IpAddr::V4(Ipv4Addr::LOCALHOST),
        from_trusted_proxy: false,
        body: Body::Empty,
    };
    let matched = match kernel.find_route(method, "/rest/getCoverArt") {
        RouteMatch::Found(matched) => Some(matched),
        _ => None,
    }
    .unwrap();
    match block_on(kernel.guarded(Ctx::root(kernel), &matched, &req)) {
        Ok(auth) => block_on(auth.run(req)).unwrap(),
        Err(denied) => denied,
    }
}

#[test]
fn cover_art_enforces_rfc9110_inm_head_cap_cache_control_and_playlist_lookahead() {
    let k = build();

    // Standalone `*` returns 304, while `"wrong", *` does NOT return 304.
    let star = call(&k, Method::Get, HASHED_ART, &[("if-none-match", "*")]);
    assert_eq!(star.status, 304);
    assert_eq!(
        star.header("cache-control"),
        Some(b"private, max-age=86400".as_slice())
    );
    let mixed_star = call(
        &k,
        Method::Get,
        HASHED_ART,
        &[("if-none-match", r#""wrong", *"#)],
    );
    assert_eq!(mixed_star.status, 200);

    // Multi-track playlist lookahead picks track 2's artwork when track 0 has none,
    // and uses must-revalidate cache-control for mutable `pl-*` ids.
    let pl = call(&k, Method::Get, "pl-p1", &[]);
    assert_eq!(pl.status, 200);
    assert_eq!(pl.body.as_bytes().unwrap(), b"PNGDATA");
    assert_eq!(
        pl.header("cache-control"),
        Some(b"private, max-age=300, must-revalidate".as_slice())
    );

    // Oversized cached file is rejected on HEAD too.
    let big_head = call(
        &k,
        Method::Head,
        "al-2-fedcba9876543210fedcba9876543210",
        &[],
    );
    assert_eq!(big_head.status, 200);
    let body: timbre_edge_subsonic::serde_json::Value =
        timbre_edge_subsonic::serde_json::from_slice(big_head.body.as_bytes().unwrap()).unwrap();
    assert_eq!(body["subsonic-response"]["status"], "failed");
}
