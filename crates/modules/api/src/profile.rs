//! Effective streaming profile resolution: request overrides > calling
//! device's `StreamProfile` (verified owned by the caller) > `[api]` default.

use crate::log_events::DEVICE_PROFILE_UNREADABLE;
use crate::support::settings;
use std::path::PathBuf;
use std::time::Duration;
use timbre_kernel::catalog::MediaSource;
use timbre_kernel::directory::{Directory, StreamFormat, StreamProfile};
use timbre_kernel::entities::Entities;
use timbre_kernel::entity::{EntityKind, EntityRef, EntitySnapshot};
use timbre_kernel::identity::UserName;
use timbre_kernel::media::{CodecProfile, PlaybackDecision};
use timbre_kernel::providers::Providers;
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

/// The requesting user's snapshot of remote track `id`: the provider browse
/// cache, then the durable entity row, then a provider `fetch` for a track
/// the user has never browsed.
pub(crate) async fn remote_snapshot(ctx: &Ctx, id: &str) -> Option<EntitySnapshot> {
    let user = ctx.principal().map(|p| p.user().clone())?;
    let entity_ref = EntityRef::parse_wire(EntityKind::Track, id).ok()?;
    let providers = ctx.ports().get::<dyn Providers>();
    if let Some(item) = providers
        .as_ref()
        .and_then(|p| p.cached_snapshot(&user, &entity_ref))
    {
        return Some(item.snapshot);
    }
    if let Some(snapshot) = stored_snapshot(ctx, &user, id).await {
        return Some(snapshot);
    }
    let fetched = providers?.fetch(ctx, &user, vec![entity_ref.clone()]).await;
    fetched
        .ok()?
        .into_iter()
        .find(|item| item.entity_ref == entity_ref)
        .map(|item| item.snapshot)
}

async fn stored_snapshot(ctx: &Ctx, user: &UserName, id: &str) -> Option<EntitySnapshot> {
    let entities = ctx.ports().get::<dyn Entities>()?;
    let work_ctx = ctx.clone();
    let user = user.clone();
    let id = id.to_owned();
    let resolved = ctx
        .blocking(move || entities.resolve_stored(&work_ctx, &user, EntityKind::Track, &[&id]))
        .await
        .ok()?
        .ok()?;
    resolved
        .into_iter()
        .next()
        .and_then(|r| r.entity().map(|e| e.snapshot.clone()))
}

/// Fill what a remote probe cannot know (duration, nominal quality) from the
/// track's metadata, preferring the format that matches the probed codec.
pub(crate) fn enrich_remote_source(source: &mut MediaSource, snapshot: &EntitySnapshot) {
    if source.duration.is_zero()
        && let Some(ms) = snapshot.duration_ms
    {
        source.duration = Duration::from_millis(ms);
    }
    let formats = &snapshot.meta.formats;
    let Some(format) = formats
        .iter()
        .find(|f| f.codec.eq_ignore_ascii_case(&source.codec))
        .or_else(|| formats.first())
    else {
        return;
    };
    source.bitrate_kbps = source.bitrate_kbps.or(format.bitrate_kbps);
    source.sample_rate = source.sample_rate.or(format.sample_rate_hz);
    source.bit_depth = source.bit_depth.or(format.bit_depth);
    if source.codec.is_empty() {
        source.codec.clone_from(&format.codec);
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

#[cfg(test)]
mod tests {
    use super::*;
    use timbre_kernel::entity::{AudioFormat, EntityMeta};

    fn format(codec: &str, kbps: u32) -> AudioFormat {
        AudioFormat {
            codec: codec.to_owned(),
            bitrate_kbps: Some(kbps),
            sample_rate_hz: Some(44_100),
            ..AudioFormat::default()
        }
    }

    #[test]
    fn remote_decision_reports_duration_and_quality_of_the_probed_codec() {
        let probe = PlaybackDecision::DirectPlay {
            container: "adts".to_owned(),
            codec: "aac".to_owned(),
            bitrate_kbps: None,
            sample_rate: None,
            channels: None,
        };
        let mut source = remote_media_source(&probe);
        let snapshot = EntitySnapshot {
            duration_ms: Some(210_000),
            meta: EntityMeta {
                formats: vec![format("mp3", 128), format("aac", 256)],
                ..EntityMeta::default()
            },
            ..EntitySnapshot::default()
        };
        enrich_remote_source(&mut source, &snapshot);
        assert_eq!(source.duration, Duration::from_secs(210));
        assert_eq!(source.bitrate_kbps, Some(256));
        assert_eq!(source.sample_rate, Some(44_100));
        assert_eq!(source.codec, "aac");
    }
}
