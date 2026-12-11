//! Wire JSON deserialization for `timbre-provider-v1` item, locate, and link
//! responses into validated kernel types.

use crate::failures::{PluginFailure, ProtocolViolation};
use crate::ops_meta::{ExtractedMeta, extract};
use crate::protocol::WireDelivery;
use serde::Deserialize;
use timbre_kernel::entity::{
    ArtistCreditRef, Delivery, EntityKind, EntityRef, EntitySnapshot, MAX_INLINE_ARTISTS,
    ProviderId, SnapshotScope,
};
use timbre_kernel::providers::{LinkStart, ProviderItem};
use timbre_kernel::{Fallible, Secret};

/// Initial JSON header sent before `DATA` frames on a `timed` stream RPC.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct TimedOpenHeader {
    /// Optional wire MIME type override.
    #[serde(default)]
    pub mime: Option<String>,
    /// Canonical container identifier.
    pub container: String,
    /// Canonical codec identifier.
    pub codec: String,
    /// Actual start offset in milliseconds after container/segment alignment.
    #[serde(default)]
    pub actual_start_ms: u64,
    /// Optional total duration in milliseconds.
    #[serde(default)]
    pub duration_ms: Option<u64>,
    /// Optional seekability flag.
    #[serde(default)]
    pub seekable: Option<bool>,
}

/// Non-secret account label and secret credential returned by `account.complete_link`.
#[derive(Clone, Debug)]
pub struct CompletedLink {
    /// Non-secret display name for the linked account, if reported.
    pub display: Option<String>,
    /// Serialized credential payload wrapped in [`Secret`].
    pub credential: Secret<String>,
}

/// Refreshed upstream artwork URL returned by `art.url`.
#[derive(Clone, Debug)]
pub struct ArtUrlResolved {
    /// Upstream signed artwork URL (never logged).
    pub url: Secret<String>,
    /// Optional expiration timestamp in Unix milliseconds.
    pub expires_at_ms: Option<u64>,
}

#[derive(Deserialize)]
pub(crate) struct WireSearchResp {
    #[serde(default)]
    pub(crate) items: Vec<WireItem>,
    #[serde(default)]
    pub(crate) total: Option<u64>,
    #[serde(default)]
    pub(crate) has_more: bool,
    #[serde(default)]
    pub(crate) degraded: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct WireFetchResp {
    #[serde(default)]
    pub(crate) items: Vec<WireItem>,
}

#[derive(Deserialize)]
pub(crate) struct WireCollectionPageResp {
    #[serde(default)]
    pub(crate) items: Vec<WireItem>,
    #[serde(default)]
    pub(crate) total: Option<u64>,
    #[serde(default)]
    pub(crate) has_more: bool,
}

#[derive(Deserialize)]
pub(crate) struct WireArtistCredit {
    id: String,
    name: String,
    #[serde(default)]
    role: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct WireItem {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    native: Option<String>,
    kind: String,
    title: String,
    #[serde(default)]
    artists: Vec<WireArtistCredit>,
    #[serde(default)]
    album_ref: Option<String>,
    #[serde(default)]
    album_name: Option<String>,
    #[serde(default)]
    duration_ms: Option<u64>,
    #[serde(default)]
    isrc: Option<String>,
    #[serde(default)]
    art_key: Option<String>,
    #[serde(default)]
    art_url: Option<String>,
    #[serde(default)]
    art_url_expires_at_ms: Option<u64>,
    #[serde(default)]
    explicit: Option<bool>,
    #[serde(default)]
    track_number: Option<u32>,
    #[serde(default)]
    disc_number: Option<u32>,
    #[serde(default)]
    year: Option<u32>,
    #[serde(default)]
    region: Option<String>,
    #[serde(default)]
    playable_formats: Vec<String>,
    #[serde(default)]
    provider_liked: Option<bool>,
    #[serde(default = "default_delivery")]
    delivery: WireDelivery,
    #[serde(default)]
    scope: Option<String>,
    #[serde(flatten)]
    rest: serde_json::Map<String, serde_json::Value>,
}

const fn default_delivery() -> WireDelivery {
    WireDelivery::Bytes
}

#[derive(Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(crate) enum WireLinkStart {
    OauthUrl {
        url: String,
        state: String,
    },
    DeviceCode {
        verification_url: String,
        user_code: String,
        expires_in_secs: u64,
        poll_token: String,
    },
    TokenPrompt {
        instructions: String,
    },
}

#[derive(Deserialize)]
pub(crate) struct WireCompleteLink {
    #[serde(default)]
    pub(crate) display: Option<String>,
    pub(crate) credential: String,
}

#[derive(Deserialize)]
pub(crate) struct WireArtUrl {
    pub(crate) url: String,
    #[serde(default)]
    pub(crate) expires_at_ms: Option<u64>,
}

pub(crate) fn parse_item(provider: &ProviderId, raw: WireItem) -> Fallible<ProviderItem> {
    let kind = match raw.kind.as_str() {
        "track" => EntityKind::Track,
        "album" => EntityKind::Album,
        "artist" => EntityKind::Artist,
        "playlist" => EntityKind::Playlist,
        _ => return Err(malformed()),
    };
    let entity_ref = if let Some(native) = raw.native.as_deref() {
        EntityRef::remote(provider.clone(), kind, native).map_err(|_| malformed())?
    } else if let Some(wire_id) = raw.id.as_deref() {
        let parsed = EntityRef::parse_wire(kind, wire_id).map_err(|_| malformed())?;
        if parsed.source.provider() != Some(provider) {
            return Err(malformed());
        }
        parsed
    } else {
        return Err(malformed());
    };
    let artists = raw
        .artists
        .into_iter()
        .take(MAX_INLINE_ARTISTS)
        .map(|a| ArtistCreditRef {
            id: a.id,
            name: a.name,
            role: a.role.filter(|r| !r.trim().is_empty()),
        })
        .collect();
    // Only an explicit `public` may be shared; anything else may carry a
    // private playlist or personal availability.
    let scope = match raw.scope.as_deref() {
        Some("public") => SnapshotScope::Public,
        _ => SnapshotScope::Account,
    };
    let ExtractedMeta {
        meta,
        archivable,
        unknown,
    } = extract(raw.rest);
    let snapshot = EntitySnapshot {
        title: raw.title,
        artists,
        album_ref: raw.album_ref,
        album_name: raw.album_name,
        duration_ms: raw.duration_ms,
        isrc: raw.isrc,
        art_id: None,
        explicit: raw.explicit,
        track_number: raw.track_number,
        disc_number: raw.disc_number,
        year: raw.year,
        region: raw.region,
        playable_formats: raw.playable_formats,
        provider_liked: raw.provider_liked,
        meta,
        archivable,
        rev: 0,
    };
    Ok(ProviderItem {
        entity_ref,
        snapshot,
        delivery: Delivery::from(raw.delivery),
        scope,
        art_key: raw.art_key.filter(|k| !k.is_empty()),
        art_url: raw.art_url.filter(|u| !u.is_empty()).map(Secret::new),
        art_url_expires_at_ms: raw.art_url_expires_at_ms,
        unknown_fields: unknown,
    })
}

pub(crate) fn parse_link_start(raw: WireLinkStart) -> LinkStart {
    match raw {
        WireLinkStart::OauthUrl { url, state } => LinkStart::OAuthUrl { url, state },
        WireLinkStart::DeviceCode {
            verification_url,
            user_code,
            expires_in_secs,
            poll_token,
        } => LinkStart::DeviceCode {
            verification_url,
            user_code,
            expires_in_secs,
            poll_token,
        },
        WireLinkStart::TokenPrompt { instructions } => LinkStart::TokenPrompt { instructions },
    }
}

pub(crate) fn malformed() -> Box<dyn timbre_kernel::Failure> {
    PluginFailure::protocol(ProtocolViolation::MalformedPayload)
}
