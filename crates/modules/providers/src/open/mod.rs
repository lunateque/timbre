//! Remote stream probing (`probe_head`), opening (`open_track`), locator
//! caching, plugin-proxied `read`/`timed` RPCs, and direct HTTP/HLS streaming.

mod cache;
mod hls;
mod http;
mod range_util;

pub(crate) use cache::LocatorCache;

use crate::failures::ProvidersFailure;
use crate::permits::PermitChunks;
use crate::service::ProvidersCore;
use cache::ResolvedHttpMeta;
use hls::open_hls;
use http::{HttpByteSource, build_http_source_meta, resolve_http_meta};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;
use timbre_edge_crypto::sha256;
use timbre_edge_plugin::{LocateOutcome, LocateProxied, LocateTimed, UnavailableReason};
use timbre_kernel::entity::EntityRef;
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

/// Probe remote stream metadata (`HEAD`) without starting an audio stream or
/// acquiring a stream read permit.
pub(crate) async fn probe_head(
    core: &Arc<ProvidersCore>,
    ctx: &Ctx,
    user: &UserName,
    track: &EntityRef,
    accept: &[FormatPref],
) -> Fallible<StreamHead> {
    let (outcome, cached_http) = locate_cached(core, ctx, user, track, accept).await?;
    match outcome {
        LocateOutcome::Proxied(p) => Ok(StreamHead::Bytes(build_source_meta(track, &p))),
        LocateOutcome::Timed(t) => Ok(StreamHead::Timed {
            mime: t.mime,
            container: t.container,
            codec: t.codec,
            duration: t.duration_ms.map(Duration::from_millis),
            seekable: t.seekable,
        }),
        LocateOutcome::Http(h) => {
            let (resolved_loc, resolved_meta) =
                resolve_http_meta(core, ctx, user, track, accept, cached_http, &h).await?;
            Ok(StreamHead::Bytes(build_http_source_meta(
                track,
                &resolved_loc,
                resolved_meta.size,
            )))
        }
        LocateOutcome::Hls(h) => Ok(StreamHead::Timed {
            mime: h.mime,
            container: h.container,
            codec: h.codec,
            duration: h.duration_ms.map(Duration::from_millis),
            seekable: h.seekable,
        }),
        LocateOutcome::ClientDrm(ticket) => Ok(StreamHead::ClientDrm(ticket)),
        LocateOutcome::Unavailable(reason) => {
            Err(ProvidersFailure::TrackUnavailable { reason }.boxed())
        }
    }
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
    let (outcome, cached_http) = locate_cached(core, ctx, user, &track, accept).await?;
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
        LocateOutcome::Http(http_loc) => {
            let (resolved_loc, resolved_meta) =
                resolve_http_meta(core, ctx, user, &track, accept, cached_http, &http_loc).await?;
            let source = HttpByteSource::new(
                Arc::clone(core),
                user.clone(),
                track,
                accept.to_vec(),
                resolved_loc,
                resolved_meta,
            );
            Ok(Opened::Bytes(Box::new(source)))
        }
        LocateOutcome::Hls(hls_loc) => {
            open_hls(core, ctx, user, &track, accept, hls_loc, offset).await
        }
        LocateOutcome::ClientDrm(ticket) => Ok(Opened::ClientDrm(ticket)),
        LocateOutcome::Unavailable(reason) => {
            Err(ProvidersFailure::TrackUnavailable { reason }.boxed())
        }
    }
}

async fn locate_cached(
    core: &Arc<ProvidersCore>,
    ctx: &Ctx,
    user: &UserName,
    track: &EntityRef,
    accept: &[FormatPref],
) -> Fallible<(LocateOutcome, Option<ResolvedHttpMeta>)> {
    let located = match core.locators.get(user, track) {
        Some(hit) => hit,
        None => (
            locate_fresh(core, ctx, user, track, accept, None).await?,
            None,
        ),
    };
    if let Some(provider) = track.source.provider() {
        match &located.0 {
            LocateOutcome::Unavailable(UnavailableReason::PreviewOnly) => {
                core.fallbacks.note_refusal(user, track);
            }
            LocateOutcome::Unavailable(_) | LocateOutcome::ClientDrm(_) => {}
            _ => core.fallbacks.clear_refusal(user, provider),
        }
    }
    Ok(located)
}

pub(super) async fn locate_fresh(
    core: &Arc<ProvidersCore>,
    ctx: &Ctx,
    user: &UserName,
    track: &EntityRef,
    accept: &[FormatPref],
    variant: Option<&str>,
) -> Fallible<LocateOutcome> {
    let Some(provider) = track.source.provider() else {
        return Err(
            ProvidersFailure::BadRequest("Expected a remote track entity reference.").boxed(),
        );
    };
    let client = core.supervisor.client(provider)?;
    let account = core.require_account_if_needed(ctx, user, provider).await?;
    let outcome = client
        .locate_variant(account, track, accept, variant, LOCATE_TIMEOUT)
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
    build_source_meta_parts(
        track,
        p.size,
        &p.format,
        &p.mime,
        &p.container,
        &p.codec,
        p.bitrate_kbps,
        p.sample_rate,
        p.channels,
        p.bit_depth,
        p.duration_ms,
    )
}

#[expect(
    clippy::too_many_arguments,
    reason = "shared validator/meta builder for proxied and direct HTTP streams"
)]
pub(super) fn build_source_meta_parts(
    track: &EntityRef,
    size: u64,
    format: &str,
    mime: &str,
    container: &str,
    codec: &str,
    bitrate_kbps: Option<u32>,
    sample_rate: Option<u32>,
    channels: Option<u8>,
    bit_depth: Option<u8>,
    duration_ms: Option<u64>,
) -> SourceMeta {
    let wire_id = track.encode_wire();
    let mut hash_input = Vec::with_capacity(wire_id.len() + format.len() + 24);
    hash_input.extend_from_slice(b"timbre.stream.v1\0");
    hash_input.extend_from_slice(wire_id.as_bytes());
    hash_input.push(0);
    hash_input.extend_from_slice(format.as_bytes());
    hash_input.push(0);
    hash_input.extend_from_slice(&size.to_be_bytes());
    let digest = sha256(&hash_input);
    let validator = AssetValidator::from_bytes(&digest.as_bytes()[..16]);

    SourceMeta {
        size,
        container: container.to_owned(),
        codec: codec.to_owned(),
        mime: mime.to_owned(),
        validator,
        format_id: format.to_owned(),
        bitrate_kbps,
        sample_rate,
        channels,
        bit_depth,
        duration: duration_ms.map_or(Duration::ZERO, Duration::from_millis),
    }
}
