//! Audio streaming, playback decision, and transcoding endpoints.

use crate::profile;
use crate::support::{ApiError, client_label, from_failure, path_param};
use std::time::Duration;
use timbre_edge_api::convert::stream_decision_wire;
use timbre_edge_api::envelope::{MAX_CODEC_ARRAY_LEN, json_ok, parse_optional_json_body};
use timbre_edge_api::model_stream::StreamDecisionRequest;
use timbre_edge_api::params;
use timbre_edge_byteserve::{ServeOptions, serve_asset, serve_transcoded};
use timbre_kernel::catalog::{Catalog, MediaSource};
use timbre_kernel::directory::{StreamFormat, StreamProfile};
use timbre_kernel::http::{Method, Request, Response};
use timbre_kernel::media::{
    ClientCapabilities, CodecProfile, Media, TargetCodec, TranscodeRequest,
};
use timbre_kernel::{BoxFuture, Ctx, Fallible};

/// Maximum direct-play codec entries accepted in one decision request.
const MAX_CODEC_ENTRIES: usize = MAX_CODEC_ARRAY_LEN;

/// `GET` and `HEAD /api/v1/stream/{id}`.
pub(crate) fn direct(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let Some(media) = ctx.ports().get::<dyn Media>() else {
            return Ok(
                ApiError::unavailable("Streaming service is not available.").into_response(&ctx)
            );
        };
        let id = match path_param(&req, "id") {
            Ok(id) => id.to_owned(),
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let client = Some(client_label(&req));
        match media.open(&ctx, &id).await {
            Ok(asset) => Ok(serve_asset(
                &req,
                asset,
                &ServeOptions {
                    client,
                    download_filename: None,
                },
            )),
            Err(failure) => Ok(from_failure(&ctx, &*failure)),
        }
    })
}

/// `POST /api/v1/stream/{id}/decision`.
pub(crate) fn decision(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let Some(media) = ctx.ports().get::<dyn Media>() else {
            return Ok(
                ApiError::unavailable("Streaming service is not available.").into_response(&ctx)
            );
        };
        let Some(catalog) = ctx.ports().get::<dyn Catalog>() else {
            return Ok(
                ApiError::unavailable("Catalog service is not available.").into_response(&ctx)
            );
        };
        let id = match path_param(&req, "id") {
            Ok(id) => id.to_owned(),
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let body: StreamDecisionRequest = match parse_optional_json_body(&req) {
            Ok(body) => body,
            Err(err) => return Ok(ApiError::from(err).into_response(&ctx)),
        };
        let parsed = match validate_decision_request(&body) {
            Ok(parsed) => parsed,
            Err(err) => return Ok(err.into_response(&ctx)),
        };

        let work_ctx = ctx.clone();
        let src_id = id.clone();
        let source = match ctx
            .blocking(move || catalog.media_source(&work_ctx, &src_id))
            .await
        {
            Ok(Ok(source)) => source,
            Ok(Err(failure)) | Err(failure) => return Ok(from_failure(&ctx, &*failure)),
        };

        let effective = profile::effective(
            &ctx,
            StreamProfile {
                max_bitrate_kbps: body.max_bitrate_kbps,
                format: None,
            },
        )
        .await;
        let caps = build_capabilities(&body, &parsed, &source, effective);

        match media.decide(&ctx, &id, caps).await {
            Ok(verdict) => Ok(json_ok(&stream_decision_wire(&source, &verdict))),
            Err(failure) => Ok(from_failure(&ctx, &*failure)),
        }
    })
}

/// `GET` and `HEAD /api/v1/stream/{id}/transcode`.
pub(crate) fn transcode(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let Some(media) = ctx.ports().get::<dyn Media>() else {
            return Ok(
                ApiError::unavailable("Streaming service is not available.").into_response(&ctx)
            );
        };
        let id = match path_param(&req, "id") {
            Ok(id) => id.to_owned(),
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let parsed = match parse_transcode_query(&req) {
            Ok(parsed) => parsed,
            Err(err) => return Ok(err.into_response(&ctx)),
        };
        let asked = StreamProfile {
            max_bitrate_kbps: parsed.bitrate,
            format: parsed.codec.map(StreamFormat::Transcode),
        };
        let effective = profile::effective(&ctx, asked).await;
        let codec = parsed
            .codec
            .or(match effective.format {
                Some(StreamFormat::Transcode(c)) => Some(c),
                Some(StreamFormat::Raw) | None => None,
            })
            .unwrap_or(TargetCodec::Opus);
        let bitrate_kbps = parsed.bitrate.or(effective.max_bitrate_kbps);
        let head_only = req.method == Method::Head;
        let transcode_req = TranscodeRequest {
            track_id: id,
            codec,
            bitrate_kbps,
            max_sample_rate: parsed.max_sample_rate,
            max_channels: parsed.max_channels,
            time_offset: Duration::from_millis(parsed.offset_ms),
            estimate_content_length: parsed.estimate_length,
            head_only,
            client: Some(client_label(&req)),
        };
        match media.transcode(&ctx, transcode_req).await {
            Ok(transcoded) => Ok(serve_transcoded(transcoded, head_only)),
            Err(failure) => Ok(from_failure(&ctx, &*failure)),
        }
    })
}

struct TranscodeQuery {
    codec: Option<TargetCodec>,
    bitrate: Option<u32>,
    offset_ms: u64,
    estimate_length: bool,
    max_channels: Option<u8>,
    max_sample_rate: Option<u32>,
}

fn parse_transcode_query(req: &Request) -> Result<TranscodeQuery, ApiError> {
    let codec = match params::opt_str(req, "codec")? {
        Some(raw) => Some(
            TargetCodec::parse(raw)
                .ok_or_else(|| ApiError::invalid_param("Unsupported `codec` parameter."))?,
        ),
        None => None,
    };
    let bitrate = params::opt_u32(req, "bitrate")?;
    if bitrate == Some(0) {
        return Err(ApiError::invalid_param(
            "Query parameter `bitrate` must be positive.",
        ));
    }
    let offset_ms = params::opt_u64(req, "offset_ms")?.unwrap_or(0);
    let estimate_length = params::opt_bool(req, "estimate_length")?.unwrap_or(false);
    let max_channels = params::opt_u8(req, "max_channels")?;
    if max_channels == Some(0) {
        return Err(ApiError::invalid_param(
            "Query parameter `max_channels` must be positive.",
        ));
    }
    let max_sample_rate = params::opt_u32(req, "max_sample_rate")?;
    if max_sample_rate == Some(0) {
        return Err(ApiError::invalid_param(
            "Query parameter `max_sample_rate` must be positive.",
        ));
    }
    Ok(TranscodeQuery {
        codec,
        bitrate,
        offset_ms,
        estimate_length,
        max_channels,
        max_sample_rate,
    })
}

struct ValidatedDecision {
    transcode_targets: Option<Vec<TargetCodec>>,
}

fn validate_decision_request(body: &StreamDecisionRequest) -> Result<ValidatedDecision, ApiError> {
    if body.max_bitrate_kbps == Some(0) {
        return Err(ApiError::invalid_param(
            "Field `max_bitrate_kbps` must be positive.",
        ));
    }
    if body.max_channels == Some(0) {
        return Err(ApiError::invalid_param(
            "Field `max_channels` must be positive.",
        ));
    }
    if body.max_sample_rate == Some(0) {
        return Err(ApiError::invalid_param(
            "Field `max_sample_rate` must be positive.",
        ));
    }
    if body
        .direct_play_codecs
        .as_ref()
        .is_some_and(|list| list.len() > MAX_CODEC_ENTRIES)
    {
        return Err(ApiError::invalid_param(
            "Field `direct_play_codecs` has too many entries.",
        ));
    }
    let transcode_targets = match body.transcode_targets.as_ref() {
        Some(raw) if raw.len() > MAX_CODEC_ENTRIES => {
            return Err(ApiError::invalid_param(
                "Field `transcode_targets` has too many entries.",
            ));
        }
        Some(raw) => {
            let mut targets = Vec::with_capacity(raw.len());
            for label in raw {
                let codec = TargetCodec::parse(label).ok_or_else(|| {
                    ApiError::invalid_param("Unsupported codec in `transcode_targets`.")
                })?;
                targets.push(codec);
            }
            Some(targets)
        }
        None => None,
    };
    Ok(ValidatedDecision { transcode_targets })
}

fn build_capabilities(
    body: &StreamDecisionRequest,
    parsed: &ValidatedDecision,
    source: &MediaSource,
    effective: StreamProfile,
) -> ClientCapabilities {
    let max_bitrate_kbps =
        if body.max_bitrate_kbps.is_none() && effective.format == Some(StreamFormat::Raw) {
            None
        } else {
            body.max_bitrate_kbps.or(effective.max_bitrate_kbps)
        };

    let transcode_targets = match effective.format {
        Some(StreamFormat::Transcode(forced)) => vec![forced],
        Some(StreamFormat::Raw) | None => match parsed.transcode_targets.as_ref() {
            Some(list) if !list.is_empty() => list.clone(),
            _ => vec![TargetCodec::Opus, TargetCodec::Aac, TargetCodec::Mp3],
        },
    };

    let direct_play = match body.direct_play_codecs.as_ref() {
        Some(codecs) => {
            let profiles = expand_codec_profiles(codecs);
            match effective.format {
                Some(StreamFormat::Transcode(target)) => {
                    let wanted = target.codec_name();
                    profiles
                        .into_iter()
                        .filter(|profile| {
                            profile
                                .codecs
                                .iter()
                                .any(|codec| codec.eq_ignore_ascii_case(wanted))
                        })
                        .collect()
                }
                Some(StreamFormat::Raw) | None => profiles,
            }
        }
        None => match effective.format {
            Some(StreamFormat::Raw) => vec![CodecProfile {
                container: source.container.clone(),
                codecs: vec![source.codec.clone()],
                max_bitrate_kbps: None,
                max_channels: None,
                max_sample_rate: None,
            }],
            Some(StreamFormat::Transcode(_)) | None => Vec::new(),
        },
    };

    ClientCapabilities {
        direct_play,
        transcode_targets,
        max_bitrate_kbps,
        max_transcode_bitrate_kbps: max_bitrate_kbps,
        max_channels: body.max_channels,
        max_transcode_channels: body.max_channels,
        max_sample_rate: body.max_sample_rate,
        max_transcode_sample_rate: body.max_sample_rate,
    }
}

/// Map short client codec names (e.g. `"flac"`, `"opus"`, `"aac"`, `"alac"`,
/// `"pcm"`) to canonical `(container, codec)` pairs stored by `library`.
fn expand_codec_profiles(codecs: &[String]) -> Vec<CodecProfile> {
    let mut profiles = Vec::new();
    let mut push = |container: &str, codec: &str| {
        profiles.push(CodecProfile {
            container: container.to_owned(),
            codecs: vec![codec.to_owned()],
            max_bitrate_kbps: None,
            max_channels: None,
            max_sample_rate: None,
        });
    };
    for raw in codecs {
        let lower = raw.trim().to_ascii_lowercase();
        if lower.is_empty() {
            continue;
        }
        match lower.as_str() {
            "flac" => {
                push("flac", "flac");
                push("ogg", "flac");
                push("mp4", "flac");
            }
            "mp3" => {
                push("mp3", "mp3");
                push("mp4", "mp3");
                push("wav", "mp3");
                push("aiff", "mp3");
            }
            "opus" => {
                push("ogg", "opus");
                push("mp4", "opus");
            }
            "vorbis" => push("ogg", "vorbis"),
            "aac" => {
                push("mp4", "aac");
                push("aac", "aac");
            }
            "alac" => {
                push("mp4", "alac");
                push("aiff", "alac");
            }
            "pcm" => {
                push("wav", "pcm");
                push("aiff", "pcm");
            }
            "wav" => push("wav", "pcm"),
            "aiff" => push("aiff", "pcm"),
            "wavpack" => push("wavpack", "wavpack"),
            "ape" => push("ape", "ape"),
            other => push(other, other),
        }
    }
    profiles
}
