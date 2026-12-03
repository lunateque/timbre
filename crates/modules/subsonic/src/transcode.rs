//! OpenSubsonic `transcoding` extension endpoints (`getTranscodeDecision`
//! and `getTranscodeStream`).

use crate::log_events::TRANSCODE_TOKEN_REJECTED;
use crate::support::{actor, from_failure, missing, state, unavailable};
use crate::token::TranscodeSpec;
use std::time::Duration;
use timbre_edge_byteserve::serve_transcoded;
use timbre_edge_subsonic::client_info::{parse_client_info, to_capabilities};
use timbre_edge_subsonic::error;
use timbre_edge_subsonic::format::{respond, respond_error};
use timbre_edge_subsonic::ids;
use timbre_edge_subsonic::model::{Payload, StreamDetailsWire, TranscodeDecisionWire};
use timbre_edge_subsonic::params;
use timbre_kernel::catalog::{Catalog, MediaSource};
use timbre_kernel::http::{Method, Request, Response};
use timbre_kernel::media::{Media, PlaybackDecision, TranscodeReason, TranscodeRequest};
use timbre_kernel::{BoxFuture, Ctx, Fallible, log};

pub(crate) fn get_transcode_decision(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let Some(user) = actor(&ctx) else {
            return Ok(respond_error(
                &ctx,
                &req,
                error::FORBIDDEN,
                "User is not authorized for the given operation.",
            ));
        };
        let Some(media) = ctx.ports().get::<dyn Media>() else {
            return Ok(unavailable(&ctx, &req));
        };
        let Some(catalog) = ctx.ports().get::<dyn Catalog>() else {
            return Ok(unavailable(&ctx, &req));
        };
        let Some(wire_media_id) = params::required_str(&req, "mediaId").map(str::to_owned) else {
            return Ok(missing(
                &ctx,
                &req,
                "Required parameter `mediaId` is missing.",
            ));
        };
        let Some(media_id) = ids::parse_track(&wire_media_id).map(str::to_owned) else {
            return Ok(respond_error(
                &ctx,
                &req,
                error::NOT_FOUND,
                "Requested data was not found.",
            ));
        };
        let Some(media_type) = params::required_str(&req, "mediaType").map(str::to_owned) else {
            return Ok(missing(
                &ctx,
                &req,
                "Required parameter `mediaType` is missing.",
            ));
        };
        if !media_type.eq_ignore_ascii_case("song") {
            return Ok(missing(&ctx, &req, "Only `mediaType=song` is supported."));
        }
        let body_bytes = req.body.as_bytes().unwrap_or(&[]);
        let info = match parse_client_info(body_bytes) {
            Ok(info) => info,
            Err(msg) => return Ok(missing(&ctx, &req, msg)),
        };
        let caps = to_capabilities(&info);

        let work_ctx = ctx.clone();
        let src_id = media_id.clone();
        let source = match ctx
            .blocking(move || catalog.media_source(&work_ctx, &src_id))
            .await?
        {
            Ok(src) => src,
            Err(failure) => return Ok(from_failure(&ctx, &req, &*failure)),
        };

        let decision = match media.decide(&ctx, &media_id, caps).await {
            Ok(dec) => dec,
            Err(failure) => return Ok(from_failure(&ctx, &req, &*failure)),
        };

        let wire = build_decision_wire(&ctx, &user, &media_id, source_details(&source), &decision);

        Ok(respond(&ctx, &req, Payload::TranscodeDecision(wire)))
    })
}

fn build_decision_wire(
    ctx: &Ctx,
    user: &timbre_kernel::identity::UserName,
    media_id: &str,
    source_stream: StreamDetailsWire,
    decision: &PlaybackDecision,
) -> TranscodeDecisionWire {
    match *decision {
        PlaybackDecision::DirectPlay { .. } => TranscodeDecisionWire {
            can_direct_play: true,
            can_transcode: false,
            transcode_reason: Vec::new(),
            error_reason: None,
            transcode_params: None,
            source_stream,
            transcode_stream: None,
        },
        PlaybackDecision::Transcode {
            codec,
            container,
            bitrate_kbps,
            sample_rate,
            channels,
            reason,
        } => {
            let spec = TranscodeSpec {
                codec,
                bitrate_kbps,
                sample_rate,
                channels,
            };
            let token = state(ctx).ok().and_then(|s| {
                s.module()
                    .token_key
                    .get()
                    .map(|k| k.sign(user, media_id, &spec))
            });
            TranscodeDecisionWire {
                can_direct_play: false,
                can_transcode: token.is_some(),
                transcode_reason: vec![reason_label(reason).to_owned()],
                error_reason: None,
                transcode_params: token,
                source_stream,
                transcode_stream: Some(StreamDetailsWire {
                    protocol: "http".to_owned(),
                    container: container.to_owned(),
                    codec: codec.codec_name().to_owned(),
                    audio_channels: Some(channels),
                    audio_bitrate: Some(u64::from(bitrate_kbps).saturating_mul(1000)),
                    audio_samplerate: Some(sample_rate),
                    audio_bitdepth: None,
                }),
            }
        }
    }
}

pub(crate) fn get_transcode_stream(ctx: Ctx, req: Request) -> BoxFuture<Fallible<Response>> {
    Box::pin(async move {
        let Some(user) = actor(&ctx) else {
            return Ok(respond_error(
                &ctx,
                &req,
                error::FORBIDDEN,
                "User is not authorized for the given operation.",
            ));
        };
        let Some(media) = ctx.ports().get::<dyn Media>() else {
            return Ok(unavailable(&ctx, &req));
        };
        let Some(wire_media_id) = params::required_str(&req, "mediaId").map(str::to_owned) else {
            return Ok(missing(
                &ctx,
                &req,
                "Required parameter `mediaId` is missing.",
            ));
        };
        let Some(media_id) = ids::parse_track(&wire_media_id).map(str::to_owned) else {
            return Ok(respond_error(
                &ctx,
                &req,
                error::NOT_FOUND,
                "Requested data was not found.",
            ));
        };
        if let Some(mt) = params::opt_str(&req, "mediaType")
            && !mt.eq_ignore_ascii_case("song")
        {
            return Ok(missing(&ctx, &req, "Only `mediaType=song` is supported."));
        }
        let Some(raw_token) = params::required_str(&req, "transcodeParams").map(str::to_owned)
        else {
            return Ok(missing(
                &ctx,
                &req,
                "Required parameter `transcodeParams` is missing.",
            ));
        };
        let spec = state(&ctx).ok().and_then(|s| {
            s.module()
                .token_key
                .get()
                .and_then(|key| key.verify(&user, &media_id, &raw_token))
        });
        let Some(spec) = spec else {
            let clipped: String = media_id.chars().take(64).collect();
            log!(
                ctx,
                warn,
                TRANSCODE_TOKEN_REJECTED,
                user = user.as_str(),
                media_id = clipped.as_str()
            );
            return Ok(missing(&ctx, &req, "Invalid or expired `transcodeParams`."));
        };
        let offset_secs = match params::opt_u64(&req, "offset").and_then(|v| match v {
            Some(s) => Ok(Some(s)),
            None => params::opt_u64(&req, "timeOffset"),
        }) {
            Ok(v) => v.unwrap_or(0),
            Err(_) => return Ok(missing(&ctx, &req, "Invalid `offset` parameter.")),
        };
        let head_only = req.method == Method::Head;
        let client = params::opt_str(&req, "c").map(str::to_owned);
        let transcode_req = TranscodeRequest {
            track_id: media_id,
            codec: spec.codec,
            bitrate_kbps: Some(spec.bitrate_kbps),
            max_sample_rate: Some(spec.sample_rate),
            max_channels: Some(spec.channels),
            time_offset: Duration::from_secs(offset_secs),
            estimate_content_length: false,
            head_only,
            client,
        };
        match media.transcode(&ctx, transcode_req).await {
            Ok(transcoded) => Ok(serve_transcoded(transcoded, head_only)),
            Err(failure) => Ok(from_failure(&ctx, &req, &*failure)),
        }
    })
}

fn source_details(source: &MediaSource) -> StreamDetailsWire {
    StreamDetailsWire {
        protocol: "http".to_owned(),
        container: source.container.clone(),
        codec: source.codec.clone(),
        audio_channels: source.channels,
        audio_bitrate: source
            .bitrate_kbps
            .map(|kbps| u64::from(kbps).saturating_mul(1000)),
        audio_samplerate: source.sample_rate,
        audio_bitdepth: source.bit_depth,
    }
}

const fn reason_label(reason: TranscodeReason) -> &'static str {
    match reason {
        TranscodeReason::UnsupportedContainer => "AudioContainerNotSupported",
        TranscodeReason::UnsupportedCodec => "AudioCodecNotSupported",
        TranscodeReason::BitrateExceeded => "AudioBitrateNotSupported",
        TranscodeReason::ChannelsExceeded => "AudioChannelsNotSupported",
        TranscodeReason::SampleRateExceeded => "AudioSamplerateNotSupported",
    }
}
