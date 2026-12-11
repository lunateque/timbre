//! Binary audio streaming endpoints: `stream` and `download`.

use crate::support::{from_failure, missing, unavailable};
use crate::{profile, remote};
use std::time::Duration;
use timbre_edge_byteserve::{
    ServeOptions, serve_asset, serve_timed, serve_timed_head, serve_transcoded,
};
use timbre_edge_subsonic::error;
use timbre_edge_subsonic::format::respond_error;
use timbre_edge_subsonic::params;
use timbre_kernel::catalog::Catalog;
use timbre_kernel::directory::{StreamFormat, StreamProfile};
use timbre_kernel::http::{Method, Request, Response};
use timbre_kernel::media::{Media, OpenedStream, StreamProbe, TargetCodec, TranscodeRequest};
use timbre_kernel::{BoxFuture, Ctx, Fallible};

pub(crate) fn stream(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let ctx = remote::scoped(ctx);
        let Some(media) = ctx.ports().get::<dyn Media>() else {
            return Ok(unavailable(&ctx, &req));
        };
        let Some(wire_id) = params::required_str(&req, "id").map(str::to_owned) else {
            return Ok(missing(&ctx, &req, "Required parameter `id` is missing."));
        };
        let Some(id) = remote::track_raw(&ctx, &wire_id).map(str::to_owned) else {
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

        let is_remote = remote::is_remote_raw(&id);
        let should_transcode = if force_raw && time_offset_secs == 0 {
            false
        } else if requested_codec.is_some() || time_offset_secs > 0 {
            true
        } else if let Some(cap) = max_bitrate {
            is_remote || needs_bitrate_transcode(&ctx, &id, cap).await
        } else {
            false
        };

        if !should_transcode {
            return Ok(serve_original(&ctx, &req, media.as_ref(), &id, client).await);
        }

        let codec = requested_codec.unwrap_or(TargetCodec::Opus);
        let head_only = req.method == Method::Head;
        let transcode_req = TranscodeRequest {
            track_id: id.clone(),
            codec,
            bitrate_kbps: max_bitrate,
            max_sample_rate: None,
            max_channels: None,
            time_offset: Duration::from_secs(time_offset_secs),
            estimate_content_length,
            head_only,
            client,
        };
        let client = transcode_req.client.clone();
        match media.transcode(&ctx, transcode_req).await {
            Ok(transcoded) => Ok(serve_transcoded(transcoded, head_only)),
            // A remote track without a linked local file plays as the
            // provider delivers it; a timed delivery seeks on its own.
            Err(failure)
                if is_remote && failure.code().as_str() == REMOTE_TRANSCODE_UNSUPPORTED =>
            {
                let offset = Duration::from_secs(time_offset_secs);
                Ok(serve_remote(&ctx, &req, media.as_ref(), &id, offset, client).await)
            }
            Err(failure) => Ok(from_failure(&ctx, &req, &*failure)),
        }
    })
}

async fn serve_original(
    ctx: &Ctx,
    req: &Request,
    media: &dyn Media,
    id: &str,
    client: Option<String>,
) -> Response {
    if remote::is_remote_raw(id) {
        return serve_remote(ctx, req, media, id, Duration::ZERO, client).await;
    }
    match media.open(ctx, id).await {
        Ok(asset) => serve_asset(
            req,
            asset,
            &ServeOptions {
                client,
                download_filename: None,
            },
        ),
        Err(failure) => from_failure(ctx, req, &*failure),
    }
}

/// The failure code the stream module answers a transcode of a remote
/// track with when no local file is linked to it.
const REMOTE_TRANSCODE_UNSUPPORTED: &str = "stream.remote_transcode_unsupported";

async fn serve_remote(
    ctx: &Ctx,
    req: &Request,
    media: &dyn Media,
    id: &str,
    offset: Duration,
    client: Option<String>,
) -> Response {
    let opts = ServeOptions {
        client,
        download_filename: None,
    };
    if req.method == Method::Head {
        return match media.head_stream(ctx, id).await {
            Ok(StreamProbe::Asset(asset)) => serve_asset(req, asset, &opts),
            Ok(StreamProbe::Timed { mime }) => serve_timed_head(&mime),
            Err(failure) => from_failure(ctx, req, &*failure),
        };
    }
    match media.open_stream(ctx, id, offset).await {
        Ok(OpenedStream::Asset(asset)) => serve_asset(req, asset, &opts),
        Ok(OpenedStream::Timed(timed)) => serve_timed(timed),
        Err(failure) => from_failure(ctx, req, &*failure),
    }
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
        let ctx = remote::scoped(ctx);
        let Some(media) = ctx.ports().get::<dyn Media>() else {
            return Ok(unavailable(&ctx, &req));
        };
        let Some(wire_id) = params::required_str(&req, "id").map(str::to_owned) else {
            return Ok(missing(&ctx, &req, "Required parameter `id` is missing."));
        };
        let Some(id) = remote::track_raw(&ctx, &wire_id).map(str::to_owned) else {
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
