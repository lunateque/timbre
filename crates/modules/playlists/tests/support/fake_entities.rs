//! Stored-entity double for the federated scope tests: resolves only what a
//! test put, and refuses every write.

use std::collections::HashMap;
use std::sync::Mutex;
use timbre_kernel::entities::{Archived, Entities, LinkOverride, SourceLinkUpsert};
use timbre_kernel::entity::{
    Entity, EntityKind, EntityRef, EntitySnapshot, EntitySyncPage, Resolved, Retention,
    Unavailability,
};
use timbre_kernel::identity::UserName;
use timbre_kernel::{BoxFuture, Ctx, Fallible, Port, SyncCursor};

#[derive(Default)]
pub(crate) struct FakeEntities {
    entries: Mutex<HashMap<(String, String), Resolved>>,
}

impl FakeEntities {
    pub(crate) fn put(
        &self,
        user: &str,
        id: &str,
        duration_ms: u64,
        unavailable: Option<Unavailability>,
    ) {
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
