//! Federated entity scoping, legacy `409 playlists.federated` guard,
//! non-owner public playlist isolation, and `Playlists::referenced_tracks` tests.

#![expect(
    clippy::unwrap_used,
    reason = "test setup and assertions must fail loudly"
)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use timbre_edge_config::Config;
use timbre_edge_sqlite::SharedDatabase;
use timbre_kernel::catalog::{
    Album, AlbumDetail, AlbumOrder, Artist, ArtistDetail, Catalog, CatalogSyncPage, Genre, Lyrics,
    MediaSource, OpenedMedia, RandomTracksFilter, ScanStatus, SearchResults, SearchWindows, Track,
};
use timbre_kernel::entities::{Entities, SourceLinkUpsert};
use timbre_kernel::entity::{
    Entity, EntityKind, EntityRef, EntitySnapshot, EntitySyncPage, Resolved, Retention,
    Unavailability,
};
use timbre_kernel::identity::UserName;
use timbre_kernel::page::{Page, PageRequest};
use timbre_kernel::playlists::{CreatePlaylist, Playlists, UpdatePlaylist};
use timbre_kernel::testing::Shared;
use timbre_kernel::{
    BoxFuture, Ctx, Fallible, Format, IdScope, Kernel, LogFilter, Logger, Port, Registry,
    Resources, SyncCursor, ThreadRuntime,
};

#[derive(Default)]
struct FakeCatalog {
    tracks: Mutex<HashMap<String, Duration>>,
}

impl FakeCatalog {
    fn set(&self, id: &str, secs: u64) {
        self.tracks
            .lock()
            .unwrap()
            .insert(id.to_owned(), Duration::from_secs(secs));
    }
}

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
    fn track(&self, _: &Ctx, _: &str) -> Fallible<Track> {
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
    fn tracks_by_genre(&self, _: &Ctx, _: &str, _: usize, _: usize) -> Fallible<Page<Track>> {
        unreachable!()
    }
    fn albums(&self, _: &Ctx, _: AlbumOrder<'_>, _: PageRequest<'_>) -> Fallible<Page<Album>> {
        unreachable!()
    }
    fn genres(&self, _: &Ctx, _: PageRequest<'_>) -> Fallible<Page<Genre>> {
        unreachable!()
    }
    fn tracks(&self, _: &Ctx, _: &[&str], _: PageRequest<'_>) -> Fallible<Page<Track>> {
        unreachable!()
    }
    fn track_durations(&self, _: &Ctx, ids: &[&str]) -> Fallible<Vec<(String, Duration)>> {
        let map = self.tracks.lock().unwrap();
        Ok(ids
            .iter()
            .filter_map(|&id| map.get(id).map(|&d| (id.to_owned(), d)))
            .collect())
    }
    fn artist_tracks(&self, _: &Ctx, _: &str, _: PageRequest<'_>) -> Fallible<Page<Track>> {
        unreachable!()
    }
    fn albums_by_ids(&self, _: &Ctx, _: &[&str], _: PageRequest<'_>) -> Fallible<Page<Album>> {
        unreachable!()
    }
    fn artists_by_ids(&self, _: &Ctx, _: &[&str], _: PageRequest<'_>) -> Fallible<Page<Artist>> {
        unreachable!()
    }
    fn random_tracks(&self, _: &Ctx, _: RandomTracksFilter<'_>, _: usize) -> Fallible<Vec<Track>> {
        unreachable!()
    }
    fn search(&self, _: &Ctx, _: &str, _: SearchWindows) -> Fallible<SearchResults> {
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

#[derive(Default)]
struct FakeEntities {
    entries: Mutex<HashMap<(String, String), Resolved>>,
}

impl FakeEntities {
    fn put(&self, user: &str, id: &str, duration_ms: u64, unavailable: Option<Unavailability>) {
        let entity = Entity {
            canonical_id: id.to_owned(),
            kind: EntityKind::Track,
            snapshot: EntitySnapshot {
                title: id.to_owned(),
                duration_ms: Some(duration_ms),
                ..EntitySnapshot::default()
            },
            sources: Vec::new(),
            seq: 1,
        };
        let resolved = match unavailable {
            None => Resolved::Present(entity),
            Some(reason) => Resolved::Unavailable { entity, reason },
        };
        self.entries
            .lock()
            .unwrap()
            .insert((user.to_owned(), id.to_owned()), resolved);
    }
}

impl Port for FakeEntities {}

impl Entities for FakeEntities {
    fn resolve_stored(
        &self,
        _: &Ctx,
        user: &UserName,
        kind: EntityKind,
        ids: &[&str],
    ) -> Fallible<Vec<Resolved>> {
        let map = self.entries.lock().unwrap();
        Ok(ids
            .iter()
            .map(|&id| {
                map.get(&(user.as_str().to_owned(), id.to_owned()))
                    .filter(|r| r.entity().is_some_and(|e| e.kind == kind))
                    .cloned()
                    .unwrap_or(Resolved::Unknown)
            })
            .collect())
    }
    fn sync_since(
        &self,
        _: &Ctx,
        _: &UserName,
        _: SyncCursor,
        _: usize,
    ) -> Fallible<EntitySyncPage> {
        unreachable!()
    }
    fn materialize(
        &self,
        _: &Ctx,
        _: &UserName,
        _: Vec<EntityRef>,
        _: Retention,
    ) -> BoxFuture<Fallible<Vec<String>>> {
        unreachable!()
    }
    fn upsert_source_link(&self, _: &Ctx, _: &SourceLinkUpsert<'_>) -> Fallible {
        unreachable!()
    }
    fn record_alias(&self, _: &Ctx, _: &str, _: &str) -> Fallible {
        unreachable!()
    }
    fn record_availability_check(
        &self,
        _: &Ctx,
        _: &UserName,
        _: &str,
        _: bool,
        _: Option<Unavailability>,
    ) -> Fallible {
        unreachable!()
    }
}

struct Harness {
    dir: PathBuf,
    kernel: Arc<Kernel>,
    catalog: Arc<FakeCatalog>,
    entities: Arc<FakeEntities>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Harness {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("timbre-pl-fed-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join("timbre.toml");
        std::fs::write(&cfg, "").unwrap();
        let resources = Resources::new()
            .with(Arc::new(Config::load(Some(&cfg)).unwrap()))
            .unwrap()
            .with(Arc::new(SharedDatabase::new(
                dir.join("timbre.db"),
                |_, _| Ok(()),
            )))
            .unwrap();
        let catalog = Arc::new(FakeCatalog::default());
        let entities = Arc::new(FakeEntities::default());
        let mut reg = Registry::new()
            .module("playlists", timbre_playlists::register)
            .unwrap();
        reg.provide::<dyn Catalog>(Arc::clone(&catalog) as Arc<dyn Catalog>)
            .unwrap();
        reg.provide::<dyn Entities>(Arc::clone(&entities) as Arc<dyn Entities>)
            .unwrap();
        let logger = Logger::new(
            LogFilter::default(),
            Format::Json,
            Box::new(Shared::default()),
            SystemTime::now,
        );
        let kernel = reg.finish_with_resources(logger, Arc::new(ThreadRuntime::new()), resources);
        kernel.check_config().unwrap();
        Self {
            dir,
            kernel,
            catalog,
            entities,
        }
    }
}

fn user(name: &str) -> UserName {
    UserName::normalize(name).unwrap()
}

fn first(limit: usize) -> PageRequest<'static> {
    PageRequest {
        limit,
        cursor: None,
    }
}

fn assert_visibility_isolation(
    pl: &dyn Playlists,
    local_ctx: &Ctx,
    fed_ctx: &Ctx,
    alice: &UserName,
    bob: &UserName,
    pl_id: &str,
) {
    let alice_fed = pl.get(fed_ctx, alice, pl_id, first(10)).unwrap();
    assert_eq!(alice_fed.entries.items, ["loc1", "fx~t1", "fx~dead"]);
    assert_eq!(alice_fed.summary.song_count, 3);
    assert_eq!(alice_fed.summary.duration, Duration::from_secs(300));

    let alice_local = pl.get(local_ctx, alice, pl_id, first(10)).unwrap();
    assert_eq!(alice_local.entries.items, ["loc1"]);
    assert_eq!(alice_local.summary.song_count, 1);
    assert_eq!(alice_local.summary.duration, Duration::from_secs(100));

    let bob_fed = pl.get(fed_ctx, bob, pl_id, first(10)).unwrap();
    assert_eq!(bob_fed.entries.items, ["loc1"]);
    assert_eq!(bob_fed.summary.song_count, 1);
    assert_eq!(bob_fed.summary.duration, Duration::from_secs(100));

    let bob_list = pl.list(fed_ctx, bob, None, first(10)).unwrap();
    assert_eq!(bob_list.items.len(), 1);
    let bob_item = bob_list.items.first().unwrap();
    assert_eq!(bob_item.song_count, 1);
    assert_eq!(bob_item.duration, Duration::from_secs(100));

    let bob_sync = pl.sync_since(fed_ctx, bob, SyncCursor::START, 50).unwrap();
    assert_eq!(bob_sync.playlists.len(), 1);
    let synced = bob_sync.playlists.first().unwrap();
    assert_eq!(synced.song_count, 1);
    assert_eq!(synced.duration, Duration::from_secs(100));
}

#[test]
fn mixed_playlist_scoping_guards_legacy_writes_and_hides_remote_from_non_owners() {
    let h = Harness::new("mixed");
    let local_ctx = Ctx::root(&h.kernel);
    let fed_ctx = local_ctx.with_id_scope(IdScope::Federated);
    let pl = local_ctx.ports().get::<dyn Playlists>().unwrap();
    let alice = user("alice");
    let bob = user("bob");

    h.catalog.set("loc1", 100);
    h.catalog.set("loc2", 200);
    h.entities.put("alice", "fx~t1", 150_000, None);
    h.entities
        .put("alice", "fx~dead", 50_000, Some(Unavailability::NotFound));
    h.entities.put("bob", "fx~t1", 150_000, None);

    let err = pl
        .create(
            &local_ctx,
            &alice,
            &CreatePlaylist {
                name: "Bad",
                comment: None,
                public: false,
                tracks: &["loc1", "fx~t1"],
            },
        )
        .unwrap_err();
    assert_eq!(err.code(), timbre_playlists::failures::FEDERATED);
    assert_eq!(err.status(), 409);

    let created = pl
        .create(
            &fed_ctx,
            &alice,
            &CreatePlaylist {
                name: "Mixed Public",
                comment: None,
                public: true,
                tracks: &["loc1", "fx~t1", "fx~dead"],
            },
        )
        .unwrap();
    assert_eq!(created.song_count, 3);
    assert_eq!(created.duration, Duration::from_secs(300));

    assert_visibility_isolation(pl.as_ref(), &local_ctx, &fed_ctx, &alice, &bob, &created.id);

    for edit in [
        UpdatePlaylist {
            replace_tracks: Some(&["loc1"]),
            ..UpdatePlaylist::default()
        },
        UpdatePlaylist {
            remove_indices: &[0],
            ..UpdatePlaylist::default()
        },
        UpdatePlaylist {
            add_tracks: &["loc2"],
            ..UpdatePlaylist::default()
        },
    ] {
        let err = pl
            .update(&local_ctx, &alice, &created.id, &edit)
            .unwrap_err();
        assert_eq!(err.code(), timbre_playlists::failures::FEDERATED);
        assert_eq!(err.status(), 409);
    }

    let updated = pl
        .update(
            &fed_ctx,
            &alice,
            &created.id,
            &UpdatePlaylist {
                remove_indices: &[0],
                add_tracks: &["loc2"],
                ..UpdatePlaylist::default()
            },
        )
        .unwrap();
    assert_eq!(updated.song_count, 3);
    assert_eq!(updated.duration, Duration::from_secs(400));
    let after = pl.get(&fed_ctx, &alice, &created.id, first(10)).unwrap();
    assert_eq!(after.entries.items, ["fx~t1", "fx~dead", "loc2"]);

    assert_eq!(
        pl.referenced_tracks(&fed_ctx, &alice, &["fx~t1", "fx~dead", "loc1", "loc2"])
            .unwrap(),
        ["fx~dead", "fx~t1", "loc2"]
    );
    assert_eq!(
        pl.referenced_tracks(&fed_ctx, &bob, &["fx~t1", "loc2"])
            .unwrap(),
        Vec::<String>::new()
    );
}
