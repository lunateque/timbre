//! On-the-fly streaming transcode setup, `head_only` probe, and step producer.

use std::sync::Arc;
use std::time::Instant;

use timbre_edge_codec::{TranscodeConfig, TranscodePipeline, probe_head_only};
use timbre_kernel::catalog::Catalog;
use timbre_kernel::media::{TargetCodec, TranscodeRequest, Transcoded};
use timbre_kernel::{Ctx, Fallible, log};

use crate::config::{Settings, TRANSCODE_STEP_BYTES};
use crate::ledger::Ledger;
use crate::log_events;
use crate::permits::{PermitKey, PermitPool, permit_key, principal_user};
use crate::pull::{PullStep, StepProducer, StepStream};

struct TranscodeProducer {
    pipeline: TranscodePipeline,
    track: String,
    codec: &'static str,
}

impl StepProducer for TranscodeProducer {
    fn next_step(&mut self, ctx: &Ctx) -> Fallible<PullStep> {
        let step = self.pipeline.next_step(TRANSCODE_STEP_BYTES)?;
        if step.length_mismatch {
            log!(
                ctx,
                warn,
                log_events::LENGTH_MISMATCH,
                track = self.track.as_str(),
                codec = self.codec
            );
        }
        Ok(PullStep {
            bytes: step.bytes,
            eof: step.eof,
        })
    }
}

/// Execute a `head_only` probe or open and prime a streaming transcode.
pub(crate) async fn run_transcode(
    ctx: Ctx,
    catalog: Arc<dyn Catalog>,
    settings: Settings,
    direct_pool: Arc<PermitPool>,
    transcode_pool: Arc<PermitPool>,
    req: TranscodeRequest,
) -> Fallible<Transcoded> {
    let started = Instant::now();
    let key = permit_key(&ctx);
    let user = principal_user(&ctx);
    let requested_kbps = req
        .bitrate_kbps
        .unwrap_or_else(|| settings.default_bitrate(req.codec));

    if req.head_only {
        // Zero-offset HEAD probes without exact-length scanning (or AAC, which
        // does not scan for an exact length) only read container headers and
        // share `direct_pool` so they stay responsive when `transcode_pool` is
        // full. Seeking HEAD probes and exact-length MP3/Opus HEAD probes scan
        // up to 16-32 MiB of source audio and must be bounded by
        // `transcode_pool`.
        let needs_heavy_probe = !req.time_offset.is_zero()
            || (req.estimate_content_length && !matches!(req.codec, TargetCodec::Aac));
        let head_pool = if needs_heavy_probe {
            transcode_pool
        } else {
            direct_pool
        };
        return run_head_only(
            ctx,
            started,
            catalog,
            head_pool,
            key,
            user,
            requested_kbps,
            req,
        )
        .await;
    }

    let permit = transcode_pool.acquire(&ctx, &key)?;
    let hold = Arc::clone(&permit);
    let blocking_ctx = ctx.clone();
    let track_id = req.track_id.clone();
    let cfg_req = req.clone();

    let (prime_res, _hold) = ctx
        .blocking(move || {
            let result = (|| {
                let opened = catalog.open_media(&blocking_ctx, &track_id)?;
                let cfg = build_codec_config(
                    &cfg_req,
                    requested_kbps,
                    opened.source.container,
                    opened.source.codec,
                );
                TranscodePipeline::open_and_prime(opened.file, &cfg, TRANSCODE_STEP_BYTES)
            })();
            // Tuple drops left-to-right on cancellation, so `result` closes any
            // open file/encoder before `hold` releases the permit.
            (result, hold)
        })
        .await?;
    let (probe, pipeline, first) = prime_res?;

    if first.length_mismatch {
        log!(
            ctx,
            warn,
            log_events::LENGTH_MISMATCH,
            track = req.track_id.as_str(),
            codec = req.codec.codec_name()
        );
    }

    let ledger = Ledger::for_transcode(
        ctx.clone(),
        started,
        &req,
        user,
        probe.output_bitrate_kbps,
        "full",
        probe.content_length,
    );
    let producer = TranscodeProducer {
        pipeline,
        track: req.track_id,
        codec: req.codec.codec_name(),
    };
    let stream = StepStream::primed(
        ctx,
        producer,
        PullStep {
            bytes: first.bytes,
            eof: first.eof,
        },
        ledger,
        permit,
    );
    Ok(Transcoded {
        mime: probe.mime,
        content_length: probe.content_length,
        actual_start: probe.actual_start,
        body: Some(Box::pin(stream)),
    })
}

#[expect(
    clippy::too_many_arguments,
    reason = "carries request state and permit pool forwarded from run_transcode"
)]
async fn run_head_only(
    ctx: Ctx,
    started: Instant,
    catalog: Arc<dyn Catalog>,
    pool: Arc<PermitPool>,
    key: PermitKey,
    user: Option<String>,
    requested_kbps: u32,
    req: TranscodeRequest,
) -> Fallible<Transcoded> {
    let permit = pool.acquire(&ctx, &key)?;
    let hold = Arc::clone(&permit);
    let blocking_ctx = ctx.clone();
    let track_id = req.track_id.clone();
    let cfg_req = req.clone();
    let info = ctx
        .blocking(move || {
            let result = (|| {
                let opened = catalog.open_media(&blocking_ctx, &track_id)?;
                let cfg = build_codec_config(
                    &cfg_req,
                    requested_kbps,
                    opened.source.container,
                    opened.source.codec,
                );
                probe_head_only(opened.file, &cfg)
            })();
            drop(hold);
            result
        })
        .await??;
    drop(permit);

    let mut ledger = Ledger::for_transcode(
        ctx,
        started,
        &req,
        user,
        info.output_bitrate_kbps,
        "head_only",
        Some(0),
    );
    ledger.mark_done();
    drop(ledger);

    Ok(Transcoded {
        mime: info.mime,
        content_length: info.content_length,
        actual_start: info.actual_start,
        body: None,
    })
}

fn build_codec_config(
    req: &TranscodeRequest,
    requested_kbps: u32,
    container_hint: String,
    codec_hint: String,
) -> TranscodeConfig {
    TranscodeConfig {
        target: req.codec,
        bitrate_kbps: requested_kbps,
        max_sample_rate: req.max_sample_rate,
        max_channels: req.max_channels,
        time_offset: req.time_offset,
        estimate_content_length: req.estimate_content_length,
        container_hint,
        codec_hint,
    }
}
