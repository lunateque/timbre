use super::metadata::{Album, Artist};
use super::song::Track;
use crate::SyncCursor;

/// Which catalog entity a sync tombstone removes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CatalogEntityKind {
    /// A scanned artist.
    Artist,
    /// A scanned album.
    Album,
    /// A scanned track.
    Track,
}

/// A deleted catalog entity reported by [`Catalog::sync_since`](super::Catalog::sync_since).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogTombstone {
    /// Monotonic catalog sequence number at which the deletion was recorded.
    pub seq: u64,
    /// Kind of catalog entity removed.
    pub kind: CatalogEntityKind,
    /// Opaque id of the removed entity.
    pub id: String,
}

/// One keyset-paginated page of catalog changes strictly after a caller-supplied
/// sequence cursor.
#[derive(Clone, Debug, PartialEq)]
pub struct CatalogSyncPage {
    /// Highest committed sequence number in the catalog snapshot.
    pub latest_seq: u64,
    /// Cursor to pass on the next call.
    ///
    /// When `reset_required` is `true`, this is [`SyncCursor::START`]; during
    /// multi-page bootstrap it advances through `Bootstrap { after_seq, snapshot_seq }`
    /// and transitions to `Delta(snapshot_seq)` once the live baseline completes.
    pub next_cursor: SyncCursor,
    /// Whether more changes remain after `next_cursor` in this snapshot.
    pub has_more: bool,
    /// `true` when the cursor falls behind pruned tombstones or exceeds
    /// `latest_seq`; callers must clear local catalog state and re-sync from
    /// [`SyncCursor::START`].
    pub reset_required: bool,
    /// Artists created or updated after `since`.
    pub artists: Vec<Artist>,
    /// Albums created or updated after `since`.
    pub albums: Vec<Album>,
    /// Tracks created or updated after `since`.
    pub tracks: Vec<Track>,
    /// Entities removed after `since`.
    pub tombstones: Vec<CatalogTombstone>,
}
