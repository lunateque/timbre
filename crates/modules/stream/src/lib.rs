//! Protocol-independent audio streaming, transcoding, and playback negotiation.

#![warn(missing_docs)]

mod config;
mod decide;
mod direct;
pub mod failures;
mod ledger;
pub mod log_events;
mod permits;
mod pull;
mod remote;
mod transcode;

use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use timbre_kernel::catalog::Catalog;
use timbre_kernel::entity::{EntityKind, EntityRef};
use timbre_kernel::media::{
    Asset, ClientCapabilities, Media, OpenedStream, PlaybackDecision, StreamProbe,
    TranscodeRequest, Transcoded,
};
use timbre_kernel::{BoxFuture, Ctx, Fallible, Port, Registry};

use crate::config::Settings;
use crate::decide::decide_source;
use crate::direct::DirectAsset;
use crate::failures::StreamFailure;
use crate::permits::{PermitPool, permit_key, principal_user};
use crate::transcode::run_transcode;

struct Configured {
    settings: Settings,
    direct_pool: Arc<PermitPool>,
    transcode_pool: Arc<PermitPool>,
}

#[derive(Default)]
struct StreamModule {
    configured: OnceLock<Configured>,
}

impl Port for StreamModule {}

impl StreamModule {
    fn configured(&self) -> Fallible<&Configured> {
        self.configured
            .get()
            .ok_or_else(|| StreamFailure::NotConfigured.boxed())
    }
}

trait StreamState: Port {
    fn module(&self) -> &StreamModule;
}

impl StreamState for StreamModule {
    fn module(&self) -> &StreamModule {
        self
    }
}

fn configure(ctx: &Ctx) -> Fallible {
    let holder = ctx
        .ports()
        .get::<dyn StreamState>()
        .ok_or_else(|| StreamFailure::NotConfigured.boxed())?;
    let settings = Settings::load(ctx)?;
    let direct_pool = PermitPool::new(
        "direct",
        settings.max_concurrent_direct,
        settings.max_direct_per_user,
    );
    let transcode_pool = PermitPool::new(
        "transcode",
        settings.max_concurrent_transcodes,
        settings.max_transcodes_per_user,
    );
    let _ = holder.module().configured.set(Configured {
        settings,
        direct_pool,
        transcode_pool,
    });
    Ok(())
}

fn require_catalog(ctx: &Ctx) -> Fallible<Arc<dyn Catalog>> {
    ctx.ports()
        .get::<dyn Catalog>()
        .ok_or_else(|| StreamFailure::CatalogUnavailable.boxed())
}

fn parse_track_ref(track: &str) -> Fallible<EntityRef> {
    EntityRef::parse_wire(EntityKind::Track, track).map_err(|_| StreamFailure::InvalidTrack.boxed())
}

impl Media for StreamModule {
    fn open(&self, ctx: &Ctx, track: &str) -> BoxFuture<Fallible<Box<dyn Asset>>> {
        let ctx = ctx.clone();
        let track_id = track.to_owned();
        let configured = self.configured().map(|c| Arc::clone(&c.direct_pool));

        Box::pin(async move {
            let direct_pool = configured?;
            if let Ok(parsed) = parse_track_ref(&track_id)
                && !parsed.is_local()
            {
                return match remote::open_remote(
                    &ctx,
                    &direct_pool,
                    parsed,
                    track_id,
                    Duration::ZERO,
                )
                .await?
                {
                    OpenedStream::Asset(asset) => Ok(asset),
                    OpenedStream::Timed(_) => {
                        Err(StreamFailure::RemoteTranscodeUnsupported.boxed())
                    }
                };
            }
            open_local(&ctx, &direct_pool, track_id).await
        })
    }

    fn open_stream(
        &self,
        ctx: &Ctx,
        track: &str,
        offset: Duration,
    ) -> BoxFuture<Fallible<OpenedStream>> {
        let ctx = ctx.clone();
        let track_id = track.to_owned();
        let configured = self.configured().map(|c| Arc::clone(&c.direct_pool));

        Box::pin(async move {
            let direct_pool = configured?;
            if let Ok(parsed) = parse_track_ref(&track_id)
                && !parsed.is_local()
            {
                return remote::open_remote(&ctx, &direct_pool, parsed, track_id, offset).await;
            }
            Ok(OpenedStream::Asset(
                open_local(&ctx, &direct_pool, track_id).await?,
            ))
        })
    }

    fn head_stream(&self, ctx: &Ctx, track: &str) -> BoxFuture<Fallible<StreamProbe>> {
        let ctx = ctx.clone();
        let track_id = track.to_owned();
        let configured = self.configured().map(|c| Arc::clone(&c.direct_pool));

        Box::pin(async move {
            let direct_pool = configured?;
            if let Ok(parsed) = parse_track_ref(&track_id)
                && !parsed.is_local()
            {
                return remote::head_remote(&ctx, parsed, track_id).await;
            }
            Ok(StreamProbe::Asset(
                open_local(&ctx, &direct_pool, track_id).await?,
            ))
        })
    }

    fn transcode(&self, ctx: &Ctx, req: TranscodeRequest) -> BoxFuture<Fallible<Transcoded>> {
        let ctx = ctx.clone();
        let configured = self.configured().map(|c| {
            (
                c.settings,
                Arc::clone(&c.direct_pool),
                Arc::clone(&c.transcode_pool),
            )
        });

        Box::pin(async move {
            if let Ok(parsed) = parse_track_ref(&req.track_id)
                && !parsed.is_local()
            {
                return Err(StreamFailure::RemoteTranscodeUnsupported.boxed());
            }
            let (settings, direct_pool, transcode_pool) = configured?;
            let catalog = require_catalog(&ctx)?;
            run_transcode(ctx, catalog, settings, direct_pool, transcode_pool, req).await
        })
    }

    fn decide(
        &self,
        ctx: &Ctx,
        track: &str,
        caps: ClientCapabilities,
    ) -> BoxFuture<Fallible<PlaybackDecision>> {
        let ctx = ctx.clone();
        let track_id = track.to_owned();
        let configured = self.configured().map(|c| c.settings);

        Box::pin(async move {
            let settings = configured?;
            if let Ok(parsed) = parse_track_ref(&track_id)
                && !parsed.is_local()
            {
                return remote::decide_remote(&ctx, parsed).await;
            }
            let catalog = require_catalog(&ctx)?;
            let blocking_ctx = ctx.clone();
            let source = ctx
                .blocking(move || catalog.media_source(&blocking_ctx, &track_id))
                .await??;
            Ok(decide_source(&source, &caps, settings))
        })
    }
}

async fn open_local(
    ctx: &Ctx,
    direct_pool: &Arc<PermitPool>,
    track_id: String,
) -> Fallible<Box<dyn Asset>> {
    let started = Instant::now();
    let catalog = require_catalog(ctx)?;
    let key = permit_key(ctx);
    let user = principal_user(ctx);
    let permit = direct_pool.acquire(ctx, &key)?;
    let hold = Arc::clone(&permit);

    let blocking_ctx = ctx.clone();
    let blocking_track = track_id.clone();
    let (open_res, _hold) = ctx
        .blocking(move || {
            let result = (|| {
                let opened = catalog.open_media(&blocking_ctx, &blocking_track)?;
                let fs_meta = opened
                    .file
                    .metadata()
                    .map_err(|e| StreamFailure::Io(e).boxed())?;
                Ok((opened, fs_meta))
            })();
            // Tuple drops left-to-right on cancellation, closing `File`
            // before `hold` returns the permit.
            (result, hold)
        })
        .await?;
    let (opened, fs_meta) = open_res?;

    let asset = DirectAsset::from_opened(
        ctx.clone(),
        started,
        opened,
        &fs_meta,
        track_id,
        user,
        permit,
    );
    Ok(Box::new(asset) as Box<dyn Asset>)
}

/// Register the `stream` module's `[stream]` config validation and `Media` port.
///
/// # Errors
/// Returns a registration failure if the `Media` port was already registered.
pub fn register(registry: &mut Registry) -> Fallible {
    let module = Arc::new(StreamModule::default());
    registry.config_check(configure);
    registry.provide::<dyn Media>(module.clone())?;
    registry.provide::<dyn StreamState>(module)?;
    Ok(())
}
