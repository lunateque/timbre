//! Wire DTOs and conversions for `/api/v1/entities` and `entities` delta sync.

use crate::model_meta::{ItemMetaWire, item_meta_wire};
use crate::model_providers::ProviderArtistWire;
use serde::Serialize;
use timbre_kernel::entity::{
    ArtistCreditRef, Entity, EntityChange, EntitySyncPage, LinkOrigin, SourceLinkInfo,
    Unavailability,
};

/// One linked source on a canonical entity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EntitySourceLinkWire {
    /// Owning source (`"local"` or provider id).
    pub source: String,
    /// Provider-local native id.
    pub native: String,
    /// Audio delivery class (`"bytes"`, `"timed"`, `"client_drm"`).
    pub delivery: &'static str,
    /// How the link was created (`"origin"`, `"user"`, `"isrc"`, `"mbid"`, `"provider_xref"`, `"suggested"`).
    pub origin: &'static str,
    /// Match confidence (`0..=100`).
    pub confidence: u8,
    /// Optional human-readable quality hint.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality_hint: Option<String>,
}

/// Wire representation of one stored canonical remote [`Entity`].
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EntityWire {
    /// Permanent canonical wire id (`<provider>~<native>`).
    pub id: String,
    /// Entity kind (`"track"`, `"album"`, `"artist"`, `"playlist"`).
    pub kind: &'static str,
    /// Display title.
    pub title: String,
    /// Inline credited artists.
    pub artists: Vec<ProviderArtistWire>,
    /// Parent album wire id when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_ref: Option<String>,
    /// Parent album title when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album_name: Option<String>,
    /// Duration in milliseconds when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    /// ISRC when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub isrc: Option<String>,
    /// Opaque artwork id (`pa~<32-hex>` or `al-...`) when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub art_id: Option<String>,
    /// Explicit content flag when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explicit: Option<bool>,
    /// Track number within disc when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub track_number: Option<u32>,
    /// Disc number when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disc_number: Option<u32>,
    /// Release year when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub year: Option<u32>,
    /// Account-scoped storefront/region when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    /// Account-scoped playable format labels.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub playable_formats: Vec<String>,
    /// Account-scoped upstream liked flag when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_liked: Option<bool>,
    /// Extended metadata keys.
    #[serde(flatten)]
    pub meta: ItemMetaWire,
    /// The source allows archiving the full original into the library.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub archivable: bool,
    /// Snapshot revision number.
    pub rev: u64,
    /// Per-user sync sequence number.
    pub seq: u64,
    /// Linked audio sources for this canonical entity.
    pub sources: Vec<EntitySourceLinkWire>,
    /// Runtime unavailability reason when no source is currently playable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unavailable: Option<&'static str>,
}

/// Response for `GET /api/v1/entities?ids=...`.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EntitiesBatchWire {
    /// Resolved entities (present or unavailable with preserved snapshot).
    pub entities: Vec<EntityWire>,
    /// Input ids that were unknown for the requesting user.
    pub missing: Vec<String>,
}

/// Response for `POST /api/v1/entities/{id}/archive`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct ArchiveWire {
    /// Canonical entity id the archived file now plays under.
    pub id: String,
    /// Local catalog track id of the archived file.
    pub track_id: String,
    /// Size of the archived file in bytes.
    pub bytes: u64,
    /// An earlier archive was indexed again without downloading.
    pub reused: bool,
}

/// Removed entity reported in `entities` delta sync.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EntityTombstoneWire {
    /// Per-user sequence number of the removal.
    pub seq: u64,
    /// Canonical entity id removed from the user's sync set.
    pub id: String,
}

/// Canonical merge redirect reported in `entities` delta sync.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct EntityAliasWire {
    /// Per-user sequence number of the alias redirect.
    pub seq: u64,
    /// Superseded canonical wire id.
    pub from_id: String,
    /// Surviving canonical wire id.
    pub to_id: String,
}

/// Keyset-paginated per-user `entities` delta sync page.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct EntitySyncWire {
    /// Highest committed per-user entity sequence number.
    pub latest_seq: u64,
    /// Cursor to pass as `entities_since` on the next call.
    pub next_cursor: String,
    /// Whether further changes follow `next_cursor`.
    pub has_more: bool,
    /// `true` when the client must clear synced entities and re-bootstrap from `0`.
    pub reset_required: bool,
    /// Created or updated entities.
    pub upserts: Vec<EntityWire>,
    /// Removed entities.
    pub tombstones: Vec<EntityTombstoneWire>,
    /// Canonical merge redirects.
    pub aliases: Vec<EntityAliasWire>,
}

/// Convert a kernel [`Entity`] and optional [`Unavailability`] into wire JSON.
pub fn entity_wire(entity: Entity, unavailable: Option<Unavailability>) -> EntityWire {
    let s = entity.snapshot;
    EntityWire {
        id: entity.canonical_id,
        kind: entity.kind.as_str(),
        title: s.title,
        artists: s
            .artists
            .into_iter()
            .map(|ArtistCreditRef { id, name, role }| ProviderArtistWire { id, name, role })
            .collect(),
        album_ref: s.album_ref,
        album_name: s.album_name,
        duration_ms: s.duration_ms,
        isrc: s.isrc,
        art_id: s.art_id,
        explicit: s.explicit,
        track_number: s.track_number,
        disc_number: s.disc_number,
        year: s.year,
        region: s.region,
        playable_formats: s.playable_formats,
        provider_liked: s.provider_liked,
        meta: item_meta_wire(s.meta),
        archivable: s.archivable,
        rev: s.rev,
        seq: entity.seq,
        sources: entity.sources.into_iter().map(source_link_wire).collect(),
        unavailable: unavailable.map(Unavailability::as_str),
    }
}

/// Convert a kernel [`EntitySyncPage`] into its wire representation.
pub fn entity_sync_wire(page: EntitySyncPage) -> EntitySyncWire {
    let mut upserts = Vec::new();
    let mut tombstones = Vec::new();
    let mut aliases = Vec::new();
    for change in page.changes {
        match change {
            EntityChange::Upsert {
                entity,
                unavailable,
            } => upserts.push(entity_wire(*entity, unavailable)),
            EntityChange::Tombstone { id, seq } => tombstones.push(EntityTombstoneWire { seq, id }),
            EntityChange::Alias {
                from_id,
                to_id,
                seq,
            } => aliases.push(EntityAliasWire {
                seq,
                from_id,
                to_id,
            }),
        }
    }
    EntitySyncWire {
        latest_seq: page.latest_seq,
        next_cursor: page.next_cursor.encode(),
        has_more: page.has_more,
        reset_required: page.reset_required,
        upserts,
        tombstones,
        aliases,
    }
}

fn source_link_wire(link: SourceLinkInfo) -> EntitySourceLinkWire {
    let origin = match link.origin {
        LinkOrigin::Origin => "origin",
        LinkOrigin::User => "user",
        LinkOrigin::Isrc => "isrc",
        LinkOrigin::Mbid => "mbid",
        LinkOrigin::ProviderXref => "provider_xref",
        LinkOrigin::Suggested => "suggested",
    };
    EntitySourceLinkWire {
        source: link.source.as_str().to_owned(),
        native: link.native.as_str().to_owned(),
        delivery: link.delivery.as_str(),
        origin,
        confidence: link.confidence,
        quality_hint: link.quality_hint,
    }
}
