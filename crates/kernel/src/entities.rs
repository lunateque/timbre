//! Canonical entity store port (`Entities`) separating durable per-user
//! references from local file scanning ([`Catalog`](crate::catalog::Catalog))
//! and ephemeral remote browsing ([`Providers`](crate::providers::Providers)).
//!
//! `resolve_stored` and `sync_since` are strictly synchronous SQLite reads and
//! never perform network I/O. Only [`Entities::materialize`] may contact a
//! remote provider when a reference misses the server's in-memory snapshot
//! cache.

use crate::entity::{
    Delivery, EntityKind, EntityRef, EntitySyncPage, LinkOrigin, Resolved, Retention,
    Unavailability,
};
use crate::identity::UserName;
use crate::{BoxFuture, Ctx, Fallible, Port, SyncCursor};

/// Parameters for attaching or updating a linked source on a canonical entity.
#[derive(Clone, Copy, Debug)]
pub struct SourceLinkUpsert<'a> {
    /// Permanent canonical entity id to link onto.
    pub canonical_id: &'a str,
    /// Source reference being linked.
    pub source: &'a EntityRef,
    /// Audio delivery class of this specific source.
    pub delivery: Delivery,
    /// How this link was established.
    pub origin: LinkOrigin,
    /// Strong-key value (for example ISRC, MBID, or native ref).
    pub key_value: &'a str,
    /// Optional quality description (for example `"FLAC 16/44.1"`).
    pub quality_hint: Option<&'a str>,
}

/// Canonical entity storage, materialization, source linking, and per-user
/// delta sync.
pub trait Entities: Port {
    /// Synchronously resolve stored entities for `user` from local SQLite only
    /// (combining `Catalog` for local refs with `entity`/`entity_snapshot` for
    /// remote refs). Never performs network I/O.
    ///
    /// Returns one [`Resolved`] entry per input id in input order.
    ///
    /// # Errors
    /// Returns `kernel.page_too_large` when `ids.len() > MAX_PAGE_LIMIT`, or a
    /// storage failure.
    fn resolve_stored(
        &self,
        ctx: &Ctx,
        user: &UserName,
        kind: EntityKind,
        ids: &[&str],
    ) -> Fallible<Vec<Resolved>>;

    /// Keyset-paginated bootstrap or delta sync of `user`'s materialized remote
    /// entities, tombstones, and alias redirects using one global monotonic
    /// counter shared by `user_entity.seq` and `entity_snapshot.rev`.
    ///
    /// # Errors
    /// Returns `400` on invalid cursor or `limit == 0`, `kernel.page_too_large`
    /// when `limit > MAX_PAGE_LIMIT`, or a storage failure.
    fn sync_since(
        &self,
        ctx: &Ctx,
        user: &UserName,
        cursor: SyncCursor,
        limit: usize,
    ) -> Fallible<EntitySyncPage>;

    /// Materialize one or more references into durable storage for `user` with
    /// the requested [`Retention`], consulting the in-memory snapshot cache
    /// first and falling back to [`Providers::fetch`](crate::providers::Providers::fetch)
    /// on cache miss.
    ///
    /// Returns canonical wire ids (aliases followed) in input order.
    fn materialize(
        &self,
        ctx: &Ctx,
        user: &UserName,
        refs: Vec<EntityRef>,
        retention: Retention,
    ) -> BoxFuture<Fallible<Vec<String>>>;

    /// Synchronous fast path for hot writes such as `PUT /api/v1/play-queue`:
    /// materializes references present in SQLite or the in-memory snapshot
    /// cache and records any unseen ids as [`Retention::Pending`] memberships
    /// so a background worker fetches metadata asynchronously without blocking
    /// the write or trusting client-supplied metadata.
    ///
    /// Returns canonical wire ids in input order.
    ///
    /// # Errors
    /// Returns `kernel.page_too_large` when `refs.len() > MAX_PAGE_LIMIT`, or a
    /// storage failure.
    fn enqueue_pending(
        &self,
        ctx: &Ctx,
        user: &UserName,
        refs: &[EntityRef],
        retention: Retention,
    ) -> Fallible<Vec<String>>;

    /// Attach or update a linked source on an existing canonical entity (for
    /// example linking a newly downloaded local FLAC onto an existing `ytm~...`
    /// or `sp~...` entity without rewriting playlists or play history).
    ///
    /// # Errors
    /// Returns a failure when `link.canonical_id` does not exist or storage fails.
    fn upsert_source_link(&self, ctx: &Ctx, link: &SourceLinkUpsert<'_>) -> Fallible;

    /// Record a reversible canonical merge (`from_id -> to_id`) and emit a sync
    /// redirect so clients rewrite stored references.
    ///
    /// # Errors
    /// Returns a failure when either id is absent, creates a cycle, or storage fails.
    fn record_alias(&self, ctx: &Ctx, from_id: &str, to_id: &str) -> Fallible;

    /// Record the outcome of an upstream availability check for `(user, entity)`.
    ///
    /// Only two definitive upstream missing answers (`404`/`410`) spaced at
    /// least 24 hours apart transition an entity to `Unavailable`; transient
    /// network, auth, or 5xx errors never flip availability.
    ///
    /// # Errors
    /// Returns a storage failure.
    fn record_availability_check(
        &self,
        ctx: &Ctx,
        user: &UserName,
        entity_id: &str,
        definitive_missing: bool,
        reason: Option<Unavailability>,
    ) -> Fallible;
}
