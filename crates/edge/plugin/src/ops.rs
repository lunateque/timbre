//! Typed `timbre-provider-v1` RPC methods on [`PluginClient`].
//!
//! Keeps JSON wire encoding inside `timbre-edge-plugin` so std-only modules
//! such as `timbre-providers` never depend on `serde_json`.

use crate::failures::PluginFailure;
use crate::ops_locate::{LocateOutcome, UnavailableReason, WireLocateResp, parse_locate};
use crate::ops_parse::{
    ArtUrlResolved, CompletedLink, TimedOpenHeader, WireArtUrl, WireCollectionPageResp,
    WireCompleteLink, WireFetchResp, WireLinkStart, WireSearchResp, malformed, parse_item,
    parse_link_start,
};
use crate::rpc::{DataStream, PluginAccount};
use crate::supervisor::PluginClient;
use serde::Serialize;
use serde::de::DeserializeOwned;
use std::time::Duration;
use timbre_kernel::Fallible;
use timbre_kernel::entity::{EntityRef, ProviderId};
use timbre_kernel::providers::{
    CollectionKind, FormatPref, LinkCompletion, LinkStart, ProviderItem, SearchQuery,
};

/// Typed result of a provider plugin `search` RPC.
#[derive(Clone, Debug)]
pub struct PluginSearchOutcome {
    /// Returned catalog items.
    pub items: Vec<ProviderItem>,
    /// Optional total hit count reported by upstream.
    pub total: Option<u64>,
    /// Whether further pages follow.
    pub has_more: bool,
    /// Optional non-fatal degradation notice.
    pub degraded: Option<String>,
}

/// Typed result of a provider plugin `collections` or `collection_items` RPC.
#[derive(Clone, Debug)]
pub struct PluginCollectionPage {
    /// Returned collection or item snapshots.
    pub items: Vec<ProviderItem>,
    /// Optional total item count.
    pub total: Option<u64>,
    /// Whether further pages follow.
    pub has_more: bool,
}

#[derive(Serialize)]
struct FormatPrefWire<'a> {
    container: &'a str,
    codec: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_bitrate_kbps: Option<u32>,
}

fn decode_value<T: DeserializeOwned>(value: serde_json::Value) -> Fallible<T> {
    serde_json::from_value(value).map_err(|_| malformed())
}

impl PluginClient {
    /// Execute a typed `search` RPC against the plugin.
    ///
    /// # Errors
    /// Returns `plugin.*` transport, RPC, timeout, or protocol errors.
    pub async fn search(
        &self,
        provider: &ProviderId,
        account: Option<PluginAccount>,
        query: &SearchQuery,
        limit: usize,
        offset: usize,
        deadline: Duration,
    ) -> Fallible<PluginSearchOutcome> {
        let kinds: Vec<&str> = query.kinds.iter().map(|k| k.as_str()).collect();
        let params = serde_json::json!({
            "query": query.text,
            "kinds": kinds,
            "limit": limit,
            "offset": offset,
        });
        let value = self.call("search", account, params, deadline).await?;
        let wire: WireSearchResp = decode_value(value)?;
        let mut items = Vec::with_capacity(wire.items.len());
        for raw in wire.items {
            items.push(parse_item(provider, raw)?);
        }
        Ok(PluginSearchOutcome {
            items,
            total: wire.total,
            has_more: wire.has_more,
            degraded: wire.degraded,
        })
    }

    /// Execute a typed `fetch` RPC for one or more entity references.
    ///
    /// # Errors
    /// Returns `plugin.*` transport, RPC, timeout, or protocol errors.
    pub async fn fetch(
        &self,
        provider: &ProviderId,
        account: Option<PluginAccount>,
        refs: &[EntityRef],
        deadline: Duration,
    ) -> Fallible<Vec<ProviderItem>> {
        let wire_refs: Vec<String> = refs.iter().map(EntityRef::encode_wire).collect();
        let kinds: Vec<&str> = refs.iter().map(|r| r.kind.as_str()).collect();
        let params = serde_json::json!({ "refs": wire_refs, "kinds": kinds });
        let value = self.call("fetch", account, params, deadline).await?;
        let wire: WireFetchResp = decode_value(value)?;
        let mut items = Vec::with_capacity(wire.items.len());
        for raw in wire.items {
            items.push(parse_item(provider, raw)?);
        }
        Ok(items)
    }

    /// Execute a typed `collections` RPC for a user's remote playlists/collections.
    ///
    /// # Errors
    /// Returns `plugin.*` transport, RPC, timeout, or protocol errors.
    pub async fn collections(
        &self,
        provider: &ProviderId,
        account: Option<PluginAccount>,
        kind: CollectionKind,
        limit: usize,
        offset: usize,
        deadline: Duration,
    ) -> Fallible<PluginCollectionPage> {
        let params = serde_json::json!({
            "collection_kind": kind.as_str(),
            "limit": limit,
            "offset": offset,
        });
        let value = self.call("collections", account, params, deadline).await?;
        let wire: WireCollectionPageResp = decode_value(value)?;
        let mut items = Vec::with_capacity(wire.items.len());
        for raw in wire.items {
            items.push(parse_item(provider, raw)?);
        }
        Ok(PluginCollectionPage {
            items,
            total: wire.total,
            has_more: wire.has_more,
        })
    }

    /// Execute a typed `collection_items` RPC for one remote playlist/collection.
    ///
    /// # Errors
    /// Returns `plugin.*` transport, RPC, timeout, or protocol errors.
    pub async fn collection_items(
        &self,
        provider: &ProviderId,
        account: Option<PluginAccount>,
        collection: &EntityRef,
        limit: usize,
        offset: usize,
        deadline: Duration,
    ) -> Fallible<PluginCollectionPage> {
        let params = serde_json::json!({
            "collection": collection.encode_wire(),
            "native": collection.native.as_str(),
            "kind": collection.kind.as_str(),
            "limit": limit,
            "offset": offset,
        });
        let value = self
            .call("collection_items", account, params, deadline)
            .await?;
        let wire: WireCollectionPageResp = decode_value(value)?;
        let mut items = Vec::with_capacity(wire.items.len());
        for raw in wire.items {
            items.push(parse_item(provider, raw)?);
        }
        Ok(PluginCollectionPage {
            items,
            total: wire.total,
            has_more: wire.has_more,
        })
    }

    /// Execute a typed `locate` RPC to probe playback metadata without opening
    /// a data stream.
    ///
    /// # Errors
    /// Returns `plugin.*` transport, RPC, timeout, or protocol errors.
    pub async fn locate(
        &self,
        account: Option<PluginAccount>,
        track: &EntityRef,
        accept: &[FormatPref],
        deadline: Duration,
    ) -> Fallible<LocateOutcome> {
        self.locate_variant(account, track, accept, None, deadline)
            .await
    }

    /// Execute a typed `locate` RPC with an optional opaque `variant` pin (used
    /// when re-resolving an expired signed stream URL mid-playback).
    ///
    /// Closed `unavailable.*` plugin error codes map into
    /// [`LocateOutcome::Unavailable`]; unrecognized plugin `ERR` codes on
    /// `locate` are clamped to HTTP `502` so plugins cannot pick arbitrary
    /// response statuses.
    ///
    /// # Errors
    /// Returns `plugin.*` transport, RPC, timeout, or protocol errors.
    pub async fn locate_variant(
        &self,
        account: Option<PluginAccount>,
        track: &EntityRef,
        accept: &[FormatPref],
        variant: Option<&str>,
        deadline: Duration,
    ) -> Fallible<LocateOutcome> {
        let accept_wire: Vec<FormatPrefWire<'_>> = accept
            .iter()
            .map(|pref| FormatPrefWire {
                container: &pref.container,
                codec: &pref.codec,
                max_bitrate_kbps: pref.max_bitrate_kbps,
            })
            .collect();
        let mut params = serde_json::json!({
            "id": track.encode_wire(),
            "native": track.native.as_str(),
            "accept": accept_wire,
        });
        if let Some(pin) = variant
            && let Some(map) = params.as_object_mut()
        {
            map.insert(
                "variant".to_owned(),
                serde_json::Value::String(pin.to_owned()),
            );
        }
        match self
            .call_classified("locate", account, params, deadline)
            .await?
        {
            Ok(value) => {
                let wire: WireLocateResp = decode_value(value)?;
                parse_locate(wire)
            }
            Err(env) => {
                if let Some(reason) = UnavailableReason::from_remote_code(&env.code) {
                    return Ok(LocateOutcome::Unavailable(reason));
                }
                // A stream error status reaches media clients, so only statuses
                // they act on pass through; anything else stays a 502.
                let mut failure = env.into_failure();
                if let PluginFailure::RpcError { status, .. } = &mut failure
                    && !matches!(*status, 401 | 403 | 404 | 410 | 429)
                {
                    *status = 502;
                }
                Err(failure.boxed())
            }
        }
    }

    /// Open a streaming byte-range `read` RPC for `[offset, offset + len)`.
    ///
    /// # Errors
    /// Returns `plugin.*` transport, RPC, busy, timeout, or protocol errors.
    pub async fn read_stream(
        &self,
        account: Option<PluginAccount>,
        track: &EntityRef,
        offset: u64,
        len: u64,
        format: Option<&str>,
        deadline: Duration,
    ) -> Fallible<DataStream> {
        let mut params = serde_json::json!({
            "id": track.encode_wire(),
            "native": track.native.as_str(),
            "offset": offset,
            "len": len,
        });
        if let Some(fmt) = format
            && let Some(map) = params.as_object_mut()
        {
            map.insert(
                "format".to_owned(),
                serde_json::Value::String(fmt.to_owned()),
            );
        }
        let (_meta, stream) = self.call_stream("read", account, params, deadline).await?;
        Ok(stream)
    }

    /// Open a time-seekable `timed` stream RPC starting near `offset_ms`.
    ///
    /// # Errors
    /// Returns `plugin.*` transport, RPC, busy, timeout, or protocol errors.
    pub async fn timed_stream(
        &self,
        account: Option<PluginAccount>,
        track: &EntityRef,
        offset_ms: u64,
        deadline: Duration,
    ) -> Fallible<(TimedOpenHeader, DataStream)> {
        let params = serde_json::json!({
            "id": track.encode_wire(),
            "native": track.native.as_str(),
            "offset_ms": offset_ms,
        });
        let (meta, stream) = self.call_stream("timed", account, params, deadline).await?;
        let header: TimedOpenHeader = decode_value(meta)?;
        Ok((header, stream))
    }

    /// Execute `account.begin_link` against the plugin, passing the client's
    /// loopback `redirect_uri` when it has one.
    ///
    /// # Errors
    /// Returns `plugin.*` transport, RPC, timeout, or protocol errors.
    pub async fn begin_link(
        &self,
        method: Option<&str>,
        redirect_uri: Option<&str>,
        deadline: Duration,
    ) -> Fallible<LinkStart> {
        let mut params = serde_json::Map::new();
        if let Some(m) = method {
            params.insert("method".to_owned(), m.into());
        }
        if let Some(uri) = redirect_uri {
            params.insert("redirect_uri".to_owned(), uri.into());
        }
        let params = serde_json::Value::Object(params);
        let value = self
            .call("account.begin_link", None, params, deadline)
            .await?;
        let wire: WireLinkStart = decode_value(value)?;
        Ok(parse_link_start(wire))
    }

    /// Execute `account.complete_link` against the plugin.
    ///
    /// # Errors
    /// Returns `plugin.*` transport, RPC, timeout, or protocol errors.
    pub async fn complete_link(
        &self,
        completion: &LinkCompletion,
        deadline: Duration,
    ) -> Fallible<CompletedLink> {
        let mut params = serde_json::json!({
            "method": completion.method,
            "secret": completion.secret.expose(),
        });
        if let Some(state) = &completion.state
            && let Some(map) = params.as_object_mut()
        {
            map.insert("state".to_owned(), serde_json::Value::String(state.clone()));
        }
        let value = self
            .call("account.complete_link", None, params, deadline)
            .await?;
        let wire: WireCompleteLink = decode_value(value)?;
        if wire.credential.is_empty() {
            return Err(malformed());
        }
        Ok(CompletedLink {
            display: wire.display,
            credential: timbre_kernel::Secret::new(wire.credential),
        })
    }

    /// Request a fresh signed upstream artwork URL for `art_key` via `art.url`.
    ///
    /// # Errors
    /// Returns `plugin.*` transport, RPC, timeout, or protocol errors.
    pub async fn resolve_art_url(
        &self,
        account: Option<PluginAccount>,
        art_key: &str,
        deadline: Duration,
    ) -> Fallible<ArtUrlResolved> {
        let params = serde_json::json!({ "art_key": art_key });
        let value = self.call("art.url", account, params, deadline).await?;
        let wire: WireArtUrl = decode_value(value)?;
        if wire.url.is_empty() {
            return Err(malformed());
        }
        Ok(ArtUrlResolved {
            url: timbre_kernel::Secret::new(wire.url),
            expires_at_ms: wire.expires_at_ms,
        })
    }
}
