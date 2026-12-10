//! Effective streaming profile resolution: request overrides > calling
//! device's `StreamProfile` (verified owned by the caller) > `[api]` default.

use crate::log_events::DEVICE_PROFILE_UNREADABLE;
use crate::support::settings;
use std::path::PathBuf;
use std::time::Duration;
use timbre_kernel::catalog::MediaSource;
use timbre_kernel::directory::{Directory, StreamFormat, StreamProfile};
use timbre_kernel::media::{CodecProfile, PlaybackDecision};
use timbre_kernel::{Ctx, log};

pub(crate) async fn effective(ctx: &Ctx, asked: StreamProfile) -> StreamProfile {
    let complete = asked.format == Some(StreamFormat::Raw)
        || (asked.max_bitrate_kbps.is_some() && asked.format.is_some());
    let device = if complete {
        StreamProfile::default()
    } else {
        of_device(ctx).await
    };
    asked.or(device.or(settings(ctx).default_stream))
}

async fn of_device(ctx: &Ctx) -> StreamProfile {
    let Some(principal) = ctx.principal() else {
        return StreamProfile::default();
    };
    let user = principal.user().clone();
    let (Some(device), Some(directory)) = (
        principal.device().map(str::to_owned),
        ctx.ports().get::<dyn Directory>(),
    ) else {
        return StreamProfile::default();
    };
    let work = ctx.clone();
    let id = device.clone();
    let outcome = ctx
        .blocking(move || {
            let owner = directory.owner_of_device(&work, &id)?;
            if owner.as_ref() != Some(&user) {
                return Ok(None);
            }
            directory.device(&work, &id)
        })
        .await;
    let failure = match outcome {
        Ok(Ok(found)) => return found.map_or_else(StreamProfile::default, |d| d.stream),
        Ok(Err(failure)) | Err(failure) => failure,
    };
    log!(
        ctx,
        warn,
        DEVICE_PROFILE_UNREADABLE,
        device = device.as_str(),
        code = failure.code().as_str()
    );
    StreamProfile::default()
}

pub(crate) fn remote_media_source(verdict: &PlaybackDecision) -> MediaSource {
    match verdict {
        PlaybackDecision::DirectPlay {
            container,
            codec,
            bitrate_kbps,
            sample_rate,
            channels,
        } => MediaSource {
            path: PathBuf::new(),
            container: container.clone(),
            codec: codec.clone(),
            bitrate_kbps: *bitrate_kbps,
            sample_rate: *sample_rate,
            channels: *channels,
            bit_depth: None,
            duration: Duration::ZERO,
            size: 0,
        },
        PlaybackDecision::Transcode {
            codec,
            container,
            bitrate_kbps,
            sample_rate,
            channels,
            ..
        } => MediaSource {
            path: PathBuf::new(),
            container: (*container).to_owned(),
            codec: codec.codec_name().to_owned(),
            bitrate_kbps: Some(*bitrate_kbps),
            sample_rate: Some(*sample_rate),
            channels: Some(*channels),
            bit_depth: None,
            duration: Duration::ZERO,
            size: 0,
        },
    }
}

/// Map short client codec names (e.g. `"flac"`, `"opus"`, `"aac"`, `"alac"`,
/// `"pcm"`) to canonical `(container, codec)` pairs stored by `library`.
pub(crate) fn expand_codec_profiles(codecs: &[String]) -> Vec<CodecProfile> {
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
