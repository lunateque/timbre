//! Canonical entity snapshots, source links, availability, retention, and sync
//! payloads shared across `entities`, `providers`, `activity`, `playlists`,
//! `stream`, and protocol adapters.

use super::{EntityKind, EntityMeta, EntitySource, NativeId};
use crate::SyncCursor;

/// Maximum inline artist credits stored on one track or album snapshot.
pub const MAX_INLINE_ARTISTS: usize = 16;

/// How a linked source delivers playable audio.
///
/// Delivery is a property of each [`SourceLinkInfo`], never a single scalar on
/// an entity: linking a local FLAC onto a DRM-backed entity upgrades that
/// user's effective delivery from [`Delivery::ClientDrm`] to [`Delivery::Bytes`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Delivery {
    /// Random-access byte stream (local files, progressive HTTP, plugin read).
    Bytes,
    /// Time-seekable stream (`offset_ms` -> `X-Timbre-Start-Ms`, HLS, radio).
    Timed,
    /// Client-side CDM playback negotiated via [`ClientDrmTicket`](crate::providers::ClientDrmTicket).
    ClientDrm,
}

impl Delivery {
    /// Stable integer code stored on `source_link`.
    pub const fn code(self) -> i64 {
        match self {
            Self::Bytes => 1,
            Self::Timed => 2,
            Self::ClientDrm => 3,
        }
    }

    /// Decode a SQLite delivery code.
    pub const fn from_code(code: i64) -> Option<Self> {
        match code {
            1 => Some(Self::Bytes),
            2 => Some(Self::Timed),
            3 => Some(Self::ClientDrm),
            _ => None,
        }
    }

    /// Lowercase wire label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bytes => "bytes",
            Self::Timed => "timed",
            Self::ClientDrm => "client_drm",
        }
    }

    /// Selection priority rank for computing effective delivery (higher wins):
    /// `local Bytes (4) > remote Bytes (3) > Timed (2) > ClientDrm (1)`.
    pub const fn rank(self, is_local: bool) -> u8 {
        match (self, is_local) {
            (Self::Bytes, true) => 4,
            (Self::Bytes, false) => 3,
            (Self::Timed, _) => 2,
            (Self::ClientDrm, _) => 1,
        }
    }
}

/// How a `source_link` between a canonical entity and a provider ref was formed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum LinkOrigin {
    /// The original provider reference that first created the entity.
    Origin,
    /// Explicitly linked or pinned by a user.
    User,
    /// Automatically linked by matching ISRC.
    Isrc,
    /// Automatically linked by matching MusicBrainz identifier.
    Mbid,
    /// Automatically linked by an authoritative provider cross-reference.
    ProviderXref,
    /// Fuzzy suggestion that stays inert until accepted by a user.
    Suggested,
}

impl LinkOrigin {
    /// Whether this link is strong enough for automatic playback resolution
    /// and mid-queue fallback.
    pub const fn is_strong(self) -> bool {
        !matches!(self, Self::Suggested)
    }

    /// Stable integer code stored in SQLite.
    pub const fn code(self) -> i64 {
        match self {
            Self::Origin => 1,
            Self::User => 2,
            Self::Isrc => 3,
            Self::Mbid => 4,
            Self::ProviderXref => 5,
            Self::Suggested => 6,
        }
    }

    /// Decode a SQLite link origin code.
    pub const fn from_code(code: i64) -> Option<Self> {
        match code {
            1 => Some(Self::Origin),
            2 => Some(Self::User),
            3 => Some(Self::Isrc),
            4 => Some(Self::Mbid),
            5 => Some(Self::ProviderXref),
            6 => Some(Self::Suggested),
            _ => None,
        }
    }
}

/// Visibility scope of snapshot metadata.
///
/// Only [`SnapshotScope::Public`] fields may live in shared (`owner = ''`)
/// snapshots; availability and localized account fields stay per-user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SnapshotScope {
    /// Unpersonalized catalog facts safe to share across accounts.
    Public,
    /// Account-scoped facts (availability, region, formats, personal lists).
    Account,
}

/// Why an entity currently has no playable source for the requesting user.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Unavailability {
    /// Confirmed absent from upstream (two definitive 404/410 checks >= 24 h apart).
    NotFound,
    /// Blocked in the user's storefront or region.
    GeoRestricted,
    /// User has no linked account for the owning provider.
    NoAccount,
    /// Stream requires DRM unsupported by the server or requesting client.
    DrmUnsupported,
    /// Upstream container cannot be decoded or transcoded.
    UnsupportedContainer,
    /// Provider circuit is degraded or failed.
    ProviderDegraded,
}

impl Unavailability {
    /// Stable SQLite code (`0` is reserved for available).
    pub const fn code(self) -> i64 {
        match self {
            Self::NotFound => 1,
            Self::GeoRestricted => 2,
            Self::NoAccount => 3,
            Self::DrmUnsupported => 4,
            Self::UnsupportedContainer => 5,
            Self::ProviderDegraded => 6,
        }
    }

    /// Decode a SQLite unavailability code.
    pub const fn from_code(code: i64) -> Option<Self> {
        match code {
            1 => Some(Self::NotFound),
            2 => Some(Self::GeoRestricted),
            3 => Some(Self::NoAccount),
            4 => Some(Self::DrmUnsupported),
            5 => Some(Self::UnsupportedContainer),
            6 => Some(Self::ProviderDegraded),
            _ => None,
        }
    }

    /// Lowercase wire label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NotFound => "not_found",
            Self::GeoRestricted => "geo_restricted",
            Self::NoAccount => "no_account",
            Self::DrmUnsupported => "drm_unsupported",
            Self::UnsupportedContainer => "unsupported_container",
            Self::ProviderDegraded => "provider_degraded",
        }
    }
}

/// Retention class for a user's membership in `entities_user`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Retention {
    /// Kept until no star, rating, or playlist references it.
    Durable,
    /// Kept in the user's sync set until `retain_until_ms` (Unix ms) unless
    /// promoted to [`Retention::Durable`] or evicted by the 10k transient cap.
    Transient {
        /// Expiration timestamp in Unix milliseconds.
        retain_until_ms: u64,
    },
}

/// Inline artist credit stored on a track or album snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ArtistCreditRef {
    /// Canonical or wire artist entity id.
    pub id: String,
    /// Display name.
    pub name: String,
    /// Credit role (`"main"`, `"featured"`, `"remixer"`, ...) when reported.
    pub role: Option<String>,
}

/// Merged public + account metadata snapshot of one entity.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EntitySnapshot {
    /// Display title (track, album, artist, or playlist name).
    pub title: String,
    /// Inline credited artists (capped at [`MAX_INLINE_ARTISTS`]).
    pub artists: Vec<ArtistCreditRef>,
    /// Optional inline parent album wire id (tracks only).
    pub album_ref: Option<String>,
    /// Optional inline parent album title (tracks only).
    pub album_name: Option<String>,
    /// Playing duration in milliseconds when known.
    pub duration_ms: Option<u64>,
    /// Optional ISRC strong key.
    pub isrc: Option<String>,
    /// Wire artwork id (`al-...` or `pa~<32-hex>`).
    pub art_id: Option<String>,
    /// Explicit content flag when reported.
    pub explicit: Option<bool>,
    /// Track number within disc when known.
    pub track_number: Option<u32>,
    /// Disc number when known.
    pub disc_number: Option<u32>,
    /// Release year when known.
    pub year: Option<u32>,
    /// Account-scoped storefront / region code when known.
    pub region: Option<String>,
    /// Account-scoped playable format labels (for example `["opus_webm", "aac_mp4"]`).
    pub playable_formats: Vec<String>,
    /// Account-scoped upstream liked state when known.
    pub provider_liked: Option<bool>,
    /// Extended provider metadata.
    pub meta: EntityMeta,
    /// The source declared that the full original may be archived into the
    /// local library (`POST /entities/{id}/archive`); `false` unless stated.
    pub archivable: bool,
    /// Global monotonic revision counter of this snapshot.
    pub rev: u64,
}

/// One linked source for a canonical entity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceLinkInfo {
    /// Local library or external provider.
    pub source: EntitySource,
    /// Provider-local native id.
    pub native: NativeId,
    /// Audio delivery class of this specific source.
    pub delivery: Delivery,
    /// How the link was created.
    pub origin: LinkOrigin,
    /// Match confidence (`100` for origin/user/strong keys).
    pub confidence: u8,
    /// Optional human-readable quality hint (for example `"FLAC 16/44.1"` or `"320k Vorbis"`).
    pub quality_hint: Option<String>,
}

/// Canonical entity hydrated with its per-user snapshot and linked sources.
///
/// Effective playback delivery is derived per request via
/// [`effective_delivery`](super::effective_delivery) rather than stored here so
/// linking accounts or supervisor health changes never leave stale sync state.
#[derive(Clone, Debug, PartialEq)]
pub struct Entity {
    /// Permanent canonical wire id (first-seen ref; never rewritten).
    pub canonical_id: String,
    /// Entity kind.
    pub kind: EntityKind,
    /// Per-user snapshot of this entity.
    pub snapshot: EntitySnapshot,
    /// All known linked sources for this entity.
    pub sources: Vec<SourceLinkInfo>,
    /// Monotonic per-user sequence number for delta sync.
    pub seq: u64,
}

/// Result of resolving one id against stored entities for a specific user.
#[derive(Clone, Debug, PartialEq)]
pub enum Resolved {
    /// Entity has at least one playable source for this user.
    Present(Entity),
    /// Entity is known, with a preserved snapshot, but currently unplayable.
    Unavailable {
        /// Preserved snapshot so playlists, favorites, and queues keep rendering.
        entity: Entity,
        /// Structured reason the entity cannot currently be played.
        reason: Unavailability,
    },
    /// Entity id is unknown for this user.
    Unknown,
}

impl Resolved {
    /// Borrow the hydrated entity when present or unavailable.
    pub fn entity(&self) -> Option<&Entity> {
        match self {
            Self::Present(e) | Self::Unavailable { entity: e, .. } => Some(e),
            Self::Unknown => None,
        }
    }

    /// Effective duration in milliseconds, when known from the snapshot.
    pub fn duration_ms(&self) -> Option<u64> {
        self.entity().and_then(|e| e.snapshot.duration_ms)
    }
}

/// One change emitted by the per-user `entities` sync domain.
#[derive(Clone, Debug, PartialEq)]
pub enum EntityChange {
    /// Entity snapshot or membership created/updated.
    Upsert {
        /// Hydrated entity.
        entity: Box<Entity>,
        /// Unavailability reason when not currently playable.
        unavailable: Option<Unavailability>,
    },
    /// Entity left this user's sync set (for example transient retention expired).
    Tombstone {
        /// Canonical wire id removed from the user's sync set.
        id: String,
        /// Monotonic sequence number of the removal.
        seq: u64,
    },
    /// Two canonical entities were merged; clients rewrite references from
    /// `from_id` to `to_id`.
    Alias {
        /// Superseded canonical wire id.
        from_id: String,
        /// Surviving canonical wire id.
        to_id: String,
        /// Monotonic sequence number of the alias.
        seq: u64,
    },
}

/// One keyset-paginated page from the per-user `entities` sync domain.
#[derive(Clone, Debug, PartialEq)]
pub struct EntitySyncPage {
    /// Highest committed global entity/snapshot counter visible in this snapshot.
    pub latest_seq: u64,
    /// Cursor to pass on the next call.
    pub next_cursor: SyncCursor,
    /// Whether more changes remain after `next_cursor`.
    pub has_more: bool,
    /// `true` when the client must clear synced remote entities and re-bootstrap.
    pub reset_required: bool,
    /// Ordered changes (`Upsert`, `Tombstone`, `Alias`).
    pub changes: Vec<EntityChange>,
}
