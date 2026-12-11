//! Federated entity scoping and `Activity::referenced` tests for `timbre-activity`.

#![expect(
    clippy::unwrap_used,
    reason = "test setup and assertions must fail loudly"
)]

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
use timbre_edge_config::Config;
use timbre_edge_sqlite::SharedDatabase;
use timbre_kernel::activity::{Activity, ItemKind, SaveBookmark, SavePlayQueue, Scrobble};
use timbre_kernel::entities::{Archived, Entities, LinkOverride, SourceLinkUpsert};
use timbre_kernel::entity::{
    Entity, EntityKind, EntityRef, EntitySnapshot, EntitySyncPage, Resolved, Retention,
    Unavailability,
};
use timbre_kernel::identity::UserName;
use timbre_kernel::page::PageRequest;
use timbre_kernel::testing::Shared;
use timbre_kernel::{
    BoxFuture, Ctx, Fallible, Format, IdScope, Kernel, LogFilter, Logger, Port, Registry,
    Resources, SyncCursor, ThreadRuntime,
};

#[derive(Default)]
struct FakeEntities {
    entries: Mutex<HashMap<(String, String), Resolved>>,
}

impl FakeEntities {
    fn put(&self, user: &str, id: &str, kind: EntityKind, unavailable: Option<Unavailability>) {
        let entity = Entity {
            canonical_id: id.to_owned(),
            kind,
            snapshot: EntitySnapshot {
                title: id.to_owned(),
                album_ref: Some("fx~alb1".to_owned()),
                duration_ms: Some(180_000),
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
        _ctx: &Ctx,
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

    fn record_alias(&self, _: &Ctx, _: &UserName, _: &str, _: &str) -> Fallible {
        unreachable!()
    }

    fn remove_alias(&self, _: &Ctx, _: &UserName, _: &str) -> Fallible {
        unreachable!()
    }

    fn archive(&self, _: &Ctx, _: &UserName, _: &str) -> BoxFuture<Fallible<Archived>> {
        unreachable!()
    }

    fn local_source(&self, _: &Ctx, _: &UserName, _: &str) -> Fallible<Option<String>> {
        Ok(None)
    }

    fn set_local_link(&self, _: &Ctx, _: &UserName, _: &str, _: &str, _: LinkOverride) -> Fallible {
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

struct TempHarness {
    dir: PathBuf,
    kernel: Arc<Kernel>,
    entities: Arc<FakeEntities>,
}

impl Drop for TempHarness {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl TempHarness {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("timbre-act-fed-{tag}-{}", std::process::id()));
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
        let entities = Arc::new(FakeEntities::default());
        let mut reg = Registry::new()
            .module("activity", timbre_activity::register)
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

fn seed_federated_activity(act: &dyn Activity, local_ctx: &Ctx, fed_ctx: &Ctx, alice: &UserName) {
    assert_eq!(
        act.star(local_ctx, alice, ItemKind::Track, &["fx~t1"])
            .unwrap_err()
            .code(),
        timbre_activity::failures::NOT_FOUND
    );
    assert_eq!(
        act.scrobble(
            local_ctx,
            alice,
            &Scrobble {
                track: "fx~t1",
                client: "Legacy",
                at: None,
                submission: true,
                op_id: None,
            },
        )
        .unwrap_err()
        .code(),
        timbre_activity::failures::NOT_FOUND
    );
    act.star(fed_ctx, alice, ItemKind::Track, &["loc1", "fx~t1", "fx~t2"])
        .unwrap();
    act.scrobble(
        fed_ctx,
        alice,
        &Scrobble {
            track: "fx~t1",
            client: "Timbre",
            at: None,
            submission: true,
            op_id: None,
        },
    )
    .unwrap();
    act.save_play_queue(
        fed_ctx,
        alice,
        &SavePlayQueue {
            tracks: &["loc1", "fx~t1", "loc2"],
            current_index: Some(1),
            position_ms: 12_345,
            changed_by: "Timbre",
        },
    )
    .unwrap();
}

#[test]
fn local_only_hides_remote_items_and_advances_play_queue_cursor() {
    let h = TempHarness::new("scope");
    let local_ctx = Ctx::root(&h.kernel);
    let fed_ctx = local_ctx.with_id_scope(IdScope::Federated);
    let act = local_ctx.ports().get::<dyn Activity>().unwrap();
    let alice = user("alice");

    h.entities.put("alice", "fx~t1", EntityKind::Track, None);
    h.entities.put(
        "alice",
        "fx~t2",
        EntityKind::Track,
        Some(Unavailability::NotFound),
    );
    h.entities.put("alice", "fx~alb1", EntityKind::Album, None);

    seed_federated_activity(act.as_ref(), &local_ctx, &fed_ctx, &alice);

    let fed_stars: Vec<String> = act
        .starred(&fed_ctx, &alice, ItemKind::Track, first(10))
        .unwrap()
        .items
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(fed_stars, ["fx~t1", "fx~t2", "loc1"]);

    let fed_q = act.play_queue(&fed_ctx, &alice).unwrap().unwrap();
    assert_eq!(fed_q.tracks, ["loc1", "fx~t1", "loc2"]);
    assert_eq!(fed_q.current_index, Some(1));
    assert_eq!(fed_q.position_ms, 12_345);

    let local_stars: Vec<String> = act
        .starred(&local_ctx, &alice, ItemKind::Track, first(10))
        .unwrap()
        .items
        .into_iter()
        .map(|s| s.id)
        .collect();
    assert_eq!(local_stars, ["loc1"]);

    let local_q = act.play_queue(&local_ctx, &alice).unwrap().unwrap();
    assert_eq!(local_q.tracks, ["loc1", "loc2"]);
    assert_eq!(local_q.current_index, Some(1));
    assert_eq!(local_q.position_ms, 0);

    let local_sync = act
        .sync_since(&local_ctx, &alice, SyncCursor::START, 50)
        .unwrap();
    assert_eq!(local_sync.stars.len(), 1);
    assert_eq!(local_sync.stars.first().unwrap().id, "loc1");
    assert_eq!(local_sync.track_plays, []);
    let sync_q = local_sync.play_queue.unwrap();
    assert_eq!(sync_q.tracks, ["loc1", "loc2"]);
    assert_eq!(sync_q.current_index, Some(1));
    assert_eq!(sync_q.position_ms, 0);

    act.save_play_queue(
        &fed_ctx,
        &alice,
        &SavePlayQueue {
            tracks: &["loc1", "fx~t1"],
            current_index: Some(1),
            position_ms: 5_000,
            changed_by: "Timbre",
        },
    )
    .unwrap();
    let tail_q = act.play_queue(&local_ctx, &alice).unwrap().unwrap();
    assert_eq!(tail_q.tracks, ["loc1"]);
    assert_eq!(tail_q.current_index, None);
    assert_eq!(tail_q.position_ms, 0);

    let fed_sync = act
        .sync_since(&fed_ctx, &alice, SyncCursor::START, 50)
        .unwrap();
    assert_eq!(fed_sync.stars.len(), 3);
    assert_eq!(fed_sync.track_plays.len(), 1);
    assert_eq!(fed_sync.track_plays.first().unwrap().track, "fx~t1");
}

#[test]
fn referenced_reports_durable_activity_and_active_queue_but_not_plain_scrobbles() {
    let h = TempHarness::new("refs");
    let fed_ctx = Ctx::root(&h.kernel).with_id_scope(IdScope::Federated);
    let act = fed_ctx.ports().get::<dyn Activity>().unwrap();
    let alice = user("alice");

    for id in ["fx~star", "fx~rate", "fx~bm", "fx~queue", "fx~play_only"] {
        h.entities.put("alice", id, EntityKind::Track, None);
    }

    act.star(&fed_ctx, &alice, ItemKind::Track, &["fx~star"])
        .unwrap();
    act.set_rating(&fed_ctx, &alice, ItemKind::Track, "fx~rate", 4)
        .unwrap();
    act.save_bookmark(
        &fed_ctx,
        &alice,
        &SaveBookmark {
            track: "fx~bm",
            position_ms: 30_000,
            comment: None,
        },
    )
    .unwrap();
    act.save_play_queue(
        &fed_ctx,
        &alice,
        &SavePlayQueue {
            tracks: &["fx~queue"],
            current_index: Some(0),
            position_ms: 0,
            changed_by: "Timbre",
        },
    )
    .unwrap();
    act.scrobble(
        &fed_ctx,
        &alice,
        &Scrobble {
            track: "fx~play_only",
            client: "Timbre",
            at: None,
            submission: true,
            op_id: None,
        },
    )
    .unwrap();

    let refs = act
        .referenced(
            &fed_ctx,
            &alice,
            ItemKind::Track,
            &["fx~star", "fx~rate", "fx~bm", "fx~queue", "fx~play_only"],
        )
        .unwrap();
    assert_eq!(refs, ["fx~bm", "fx~queue", "fx~rate", "fx~star"]);
}
