//! Remote stream probing (`probe_head`), opening (`open`), short-lived locator
//! cache, and [`ByteSource`] implementation backed by plugin `read` / `timed`
//! RPCs with per-`(user, provider)` read permits.

use crate::failures::ProvidersFailure;
use crate::permits::PermitChunks;
use crate::service::ProvidersCore;
use std::collections::HashMap;
use std::pin::Pin;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};
use timbre_edge_crypto::sha256;
use timbre_edge_plugin::{LocateOutcome, LocateProxied, LocateTimed};
use timbre_kernel::entity::{EntityRef, ProviderId};
use timbre_kernel::http::Chunks;
use timbre_kernel::identity::UserName;
use timbre_kernel::media::{AssetValidator, ByteSpan};
use timbre_kernel::providers::{
    ByteSource, FormatPref, Opened, SourceMeta, StreamHead, TimedStream,
};
use timbre_kernel::{BoxFuture, Ctx, Fallible};

/// Timeout for unary `locate` RPCs.
const LOCATE_TIMEOUT: Duration = Duration::from_secs(10);
/// Initial header/handshake timeout for opening a plugin `read` or `timed` stream.
const STREAM_OPEN_TIMEOUT: Duration = Duration::from_secs(15);
/// Short TTL for cached `locate` responses so `HEAD` + `GET` reuse one RPC.
const LOCATOR_TTL: Duration = Duration::from_secs(300);
/// Maximum entries kept in the in-memory locator cache.
const LOCATOR_CACHE_CAP: usize = 2_048;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct LocatorKey {
    user: UserName,
    track: EntityRef,
}

#[derive(Clone)]
struct LocatorEntry {
    outcome: LocateOutcome,
    inserted_at: Instant,
}

/// Short-lived per-`(user, track)` cache of plugin `locate` responses.
#[derive(Default)]
pub(crate) struct LocatorCache {
    entries: Mutex<HashMap<LocatorKey, LocatorEntry>>,
}

impl LocatorCache {
    pub(crate) fn get(&self, user: &UserName, track: &EntityRef) -> Option<LocateOutcome> {
        let key = LocatorKey {
            user: user.clone(),
            track: track.clone(),
        };
        let now = Instant::now();
        let mut guard = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = guard.get(&key) {
            if now.duration_since(entry.inserted_at) < LOCATOR_TTL {
                return Some(entry.outcome.clone());
            }
            guard.remove(&key);
        }
        None
    }

    pub(crate) fn put(&self, user: &UserName, track: &EntityRef, outcome: LocateOutcome) {
        let now = Instant::now();
        let mut guard = self.entries.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.len() >= LOCATOR_CACHE_CAP {
            guard.retain(|_, v| now.duration_since(v.inserted_at) < LOCATOR_TTL);
            if guard.len() >= LOCATOR_CACHE_CAP
                && let Some(first) = guard.keys().next().cloned()
            {
                guard.remove(&first);
            }
        }
        guard.insert(
            LocatorKey {
                user: user.clone(),
                track: track.clone(),
            },
            LocatorEntry {
                outcome,
                inserted_at: now,
            },
        );
    }

    pub(crate) fn invalidate_user_provider(&self, user: &UserName, provider: &ProviderId) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|k, _| !(&k.user == user && k.track.source.provider() == Some(provider)));
    }

    pub(crate) fn invalidate_user(&self, user: &UserName) {
        self.entries
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .retain(|k, _| &k.user != user);
    }
}

/// Probe remote stream metadata (`HEAD`) without starting a data stream or
/// acquiring a stream read permit.
pub(crate) async fn probe_head(
    core: &Arc<ProvidersCore>,
    ctx: &Ctx,
    user: &UserName,
    track: &EntityRef,
    accept: &[FormatPref],
) -> Fallible<StreamHead> {
    let outcome = locate_cached(core, ctx, user, track, accept).await?;
    Ok(match outcome {
        LocateOutcome::Proxied(p) => StreamHead::Bytes(build_source_meta(track, &p)),
        LocateOutcome::Timed(t) => StreamHead::Timed {
            mime: t.mime,
            container: t.container,
            codec: t.codec,
            duration: t.duration_ms.map(Duration::from_millis),
            seekable: t.seekable,
        },
        LocateOutcome::ClientDrm(ticket) => StreamHead::ClientDrm(ticket),
    })
}

/// Open a remote track for playback (`Bytes`, `Timed`, or `ClientDrm`).
pub(crate) async fn open_track(
    core: &Arc<ProvidersCore>,
    ctx: &Ctx,
    user: &UserName,
    track: EntityRef,
    accept: &[FormatPref],
    offset: Duration,
) -> Fallible<Opened> {
    let outcome = locate_cached(core, ctx, user, &track, accept).await?;
    match outcome {
        LocateOutcome::Proxied(proxied) => {
            let meta = build_source_meta(&track, &proxied);
            let source = PluginByteSource {
                core: Arc::clone(core),
                user: user.clone(),
                track,
                meta,
            };
            Ok(Opened::Bytes(Box::new(source)))
        }
        LocateOutcome::Timed(timed) => open_timed(core, ctx, user, &track, timed, offset).await,
        LocateOutcome::ClientDrm(ticket) => Ok(Opened::ClientDrm(ticket)),
    }
}

async fn locate_cached(
    core: &Arc<ProvidersCore>,
    ctx: &Ctx,
    user: &UserName,
    track: &EntityRef,
    accept: &[FormatPref],
) -> Fallible<LocateOutcome> {
    let Some(provider) = track.source.provider() else {
        return Err(
            ProvidersFailure::BadRequest("Expected a remote track entity reference.").boxed(),
        );
    };
    if let Some(hit) = core.locators.get(user, track) {
        return Ok(hit);
    }
    let client = core.supervisor.client(provider)?;
    let account = core.require_account_if_needed(ctx, user, provider).await?;
    let outcome = client
        .locate(account, track, accept, LOCATE_TIMEOUT)
        .await?;
    core.locators.put(user, track, outcome.clone());
    Ok(outcome)
}

async fn open_timed(
    core: &Arc<ProvidersCore>,
    ctx: &Ctx,
    user: &UserName,
    track: &EntityRef,
    located: LocateTimed,
    offset: Duration,
) -> Fallible<Opened> {
    let Some(provider) = track.source.provider() else {
        return Err(
            ProvidersFailure::BadRequest("Expected a remote track entity reference.").boxed(),
        );
    };
    let client = core.supervisor.client(provider)?;
    let account = core.require_account_if_needed(ctx, user, provider).await?;
    let permit = core.permits()?.try_acquire(user, provider)?;
    let offset_ms = u64::try_from(offset.as_millis()).unwrap_or(u64::MAX);
    let (header, stream) = client
        .timed_stream(account, track, offset_ms, STREAM_OPEN_TIMEOUT)
        .await?;
    let body: Pin<Box<dyn Chunks + Send + Sync>> = Box::pin(PermitChunks::new(stream, permit));
    Ok(Opened::Timed(TimedStream {
        mime: header.mime.unwrap_or(located.mime),
        container: header.container,
        codec: header.codec,
        actual_start: Duration::from_millis(header.actual_start_ms),
        duration: header
            .duration_ms
            .or(located.duration_ms)
            .map(Duration::from_millis),
        seekable: header.seekable.unwrap_or(located.seekable),
        body,
    }))
}

struct PluginByteSource {
    core: Arc<ProvidersCore>,
    user: UserName,
    track: EntityRef,
    meta: SourceMeta,
}

impl ByteSource for PluginByteSource {
    fn meta(&self) -> &SourceMeta {
        &self.meta
    }

    fn read(
        &self,
        ctx: &Ctx,
        span: ByteSpan,
    ) -> BoxFuture<Fallible<Pin<Box<dyn Chunks + Send + Sync>>>> {
        let core = Arc::clone(&self.core);
        let user = self.user.clone();
        let track = self.track.clone();
        let format_id = self.meta.format_id.clone();
        let ctx = ctx.clone();
        Box::pin(async move {
            let Some(provider) = track.source.provider() else {
                return Err(ProvidersFailure::BadRequest(
                    "Expected a remote track entity reference.",
                )
                .boxed());
            };
            let client = core.supervisor.client(provider)?;
            let account = core
                .require_account_if_needed(&ctx, &user, provider)
                .await?;
            let permit = core.permits()?.try_acquire(&user, provider)?;
            let stream = client
                .read_stream(
                    account,
                    &track,
                    span.start(),
                    span.len(),
                    Some(&format_id),
                    STREAM_OPEN_TIMEOUT,
                )
                .await?;
            let chunks: Pin<Box<dyn Chunks + Send + Sync>> =
                Box::pin(PermitChunks::new(stream, permit));
            Ok(chunks)
        })
    }
}

fn build_source_meta(track: &EntityRef, p: &LocateProxied) -> SourceMeta {
    let wire_id = track.encode_wire();
    let mut hash_input = Vec::with_capacity(wire_id.len() + p.format.len() + 24);
    hash_input.extend_from_slice(b"timbre.stream.v1\0");
    hash_input.extend_from_slice(wire_id.as_bytes());
    hash_input.push(0);
    hash_input.extend_from_slice(p.format.as_bytes());
    hash_input.push(0);
    hash_input.extend_from_slice(&p.size.to_be_bytes());
    let digest = sha256(&hash_input);
    let validator = AssetValidator::from_bytes(&digest.as_bytes()[..16]);

    SourceMeta {
        size: p.size,
        container: p.container.clone(),
        codec: p.codec.clone(),
        mime: p.mime.clone(),
        validator,
        format_id: p.format.clone(),
        bitrate_kbps: p.bitrate_kbps,
        sample_rate: p.sample_rate,
        channels: p.channels,
        bit_depth: p.bit_depth,
        duration: p.duration_ms.map_or(Duration::ZERO, Duration::from_millis),
    }
}
