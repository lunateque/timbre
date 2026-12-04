//! Binary audio streaming endpoints: `stream` and `download`.

use crate::profile;
use crate::support::{from_failure, missing, unavailable};
use std::time::Duration;
use timbre_edge_byteserve::{ServeOptions, serve_asset, serve_transcoded};
use timbre_edge_subsonic::error;
use timbre_edge_subsonic::format::respond_error;
use timbre_edge_subsonic::ids;
use timbre_edge_subsonic::params;
use timbre_kernel::catalog::Catalog;
use timbre_kernel::directory::{StreamFormat, StreamProfile};
use timbre_kernel::http::{Method, Request, Response};
use timbre_kernel::media::{Media, TargetCodec, TranscodeRequest};
use timbre_kernel::{BoxFuture, Ctx, Fallible};

pub(crate) fn stream(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let Some(media) = ctx.ports().get::<dyn Media>() else {
            return Ok(unavailable(&ctx, &req));
        };
        let Some(wire_id) = params::required_str(&req, "id").map(str::to_owned) else {
            return Ok(missing(&ctx, &req, "Required parameter `id` is missing."));
        };
        let Some(id) = ids::parse_track(&wire_id).map(str::to_owned) else {
            return Ok(respond_error(
                &ctx,
                &req,
                error::NOT_FOUND,
                "Requested data was not found.",
            ));
        };
        // Clients send 0 when their user set no limit, so it leaves the cap to
        // the device and server defaults like an absent parameter does.
        let max_bitrate = match params::opt_u32(&req, "maxBitRate") {
            Ok(Some(0) | None) => None,
            Ok(Some(v)) => Some(v),
            Err(_) => return Ok(missing(&ctx, &req, "Invalid `maxBitRate` parameter.")),
        };
        let time_offset_secs = match params::opt_u64(&req, "timeOffset") {
            Ok(v) => v.unwrap_or(0),
            Err(_) => return Ok(missing(&ctx, &req, "Invalid `timeOffset` parameter.")),
        };
        let estimate_content_length = match params::opt_bool(&req, "estimateContentLength") {
            Ok(v) => v.unwrap_or(false),
            Err(_) => {
                return Ok(missing(
                    &ctx,
                    &req,
                    "Invalid `estimateContentLength` boolean.",
                ));
            }
        };
        let client = params::opt_str(&req, "c").map(str::to_owned);
        let format = match params::opt_str(&req, "format").map(StreamFormat::parse) {
            Some(Some(format)) => Some(format),
            Some(None) => {
                return Ok(missing(
                    &ctx,
                    &req,
                    "Unsupported `format` parameter for transcoding.",
                ));
            }
            None => None,
        };
        let asked = StreamProfile {
            max_bitrate_kbps: max_bitrate,
            format,
        };
        let wanted = profile::effective(&ctx, asked).await;
        let max_bitrate = wanted.max_bitrate_kbps;
        let force_raw = wanted.format == Some(StreamFormat::Raw);
        let requested_codec = match wanted.format {
            Some(StreamFormat::Transcode(codec)) => Some(codec),
            Some(StreamFormat::Raw) | None => None,
        };

        let should_transcode = if force_raw && time_offset_secs == 0 {
            false
        } else if requested_codec.is_some() || time_offset_secs > 0 {
            true
        } else if let Some(cap) = max_bitrate {
            needs_bitrate_transcode(&ctx, &id, cap).await
        } else {
            false
        };

        if !should_transcode {
            return match media.open(&ctx, &id).await {
                Ok(asset) => Ok(serve_asset(
                    &req,
                    asset,
                    &ServeOptions {
                        client,
                        download_filename: None,
                    },
                )),
                Err(failure) => Ok(from_failure(&ctx, &req, &*failure)),
            };
        }

        let codec = requested_codec.unwrap_or(TargetCodec::Opus);
        let head_only = req.method == Method::Head;
        let transcode_req = TranscodeRequest {
            track_id: id,
            codec,
            bitrate_kbps: max_bitrate,
            max_sample_rate: None,
            max_channels: None,
            time_offset: Duration::from_secs(time_offset_secs),
            estimate_content_length,
            head_only,
            client,
        };
        match media.transcode(&ctx, transcode_req).await {
            Ok(transcoded) => Ok(serve_transcoded(transcoded, head_only)),
            Err(failure) => Ok(from_failure(&ctx, &req, &*failure)),
        }
    })
}

async fn needs_bitrate_transcode(ctx: &Ctx, track_id: &str, cap_kbps: u32) -> bool {
    let Some(catalog) = ctx.ports().get::<dyn Catalog>() else {
        return true;
    };
    let work_ctx = ctx.clone();
    let id = track_id.to_owned();
    match ctx
        .blocking(move || catalog.media_source(&work_ctx, &id))
        .await
    {
        Ok(Ok(source)) => source.bitrate_kbps.is_none_or(|br| br > cap_kbps),
        _ => true,
    }
}

pub(crate) fn download(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let Some(media) = ctx.ports().get::<dyn Media>() else {
            return Ok(unavailable(&ctx, &req));
        };
        let Some(wire_id) = params::required_str(&req, "id").map(str::to_owned) else {
            return Ok(missing(&ctx, &req, "Required parameter `id` is missing."));
        };
        let Some(id) = ids::parse_track(&wire_id).map(str::to_owned) else {
            return Ok(respond_error(
                &ctx,
                &req,
                error::NOT_FOUND,
                "Requested data was not found.",
            ));
        };
        let client = params::opt_str(&req, "c").map(str::to_owned);
        let asset = match media.open(&ctx, &id).await {
            Ok(asset) => asset,
            Err(failure) => return Ok(from_failure(&ctx, &req, &*failure)),
        };
        let filename = download_filename(&ctx, &id, &asset.meta().container).await;
        Ok(serve_asset(
            &req,
            asset,
            &ServeOptions {
                client,
                download_filename: Some(filename),
            },
        ))
    })
}

async fn download_filename(ctx: &Ctx, track_id: &str, fallback_ext: &str) -> String {
    if let Some(catalog) = ctx.ports().get::<dyn Catalog>() {
        let work_ctx = ctx.clone();
        let id = track_id.to_owned();
        if let Ok(Ok(track)) = ctx.blocking(move || catalog.track(&work_ctx, &id)).await {
            let ext = if track.suffix.is_empty() {
                fallback_ext.to_owned()
            } else {
                track.suffix
            };
            let title = if track.title.trim().is_empty() {
                format!("track-{track_id}")
            } else {
                track.title
            };
            return format!("{title}.{ext}");
        }
    }
    format!("track-{track_id}.{fallback_ext}")
}
