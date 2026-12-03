//! Playback negotiation (`DirectPlay` vs `Transcode`) guaranteed consistent
//! with `Media::transcode`.

use timbre_edge_codec::{choose_output_bitrate, choose_output_channels, choose_output_rate};
use timbre_kernel::catalog::MediaSource;
use timbre_kernel::media::{
    ClientCapabilities, CodecProfile, PlaybackDecision, TargetCodec, TranscodeReason,
};

use crate::config::Settings;

/// Decide whether `source` can play directly under `caps` or should be transcoded.
pub(crate) fn decide_source(
    source: &MediaSource,
    caps: &ClientCapabilities,
    settings: Settings,
) -> PlaybackDecision {
    let mut best_reason = TranscodeReason::UnsupportedContainer;

    for profile in &caps.direct_play {
        match match_profile(source, profile, caps) {
            Ok(()) => {
                return PlaybackDecision::DirectPlay {
                    container: source.container.clone(),
                    codec: source.codec.clone(),
                    bitrate_kbps: source.bitrate_kbps,
                    sample_rate: source.sample_rate,
                    channels: source.channels,
                };
            }
            Err(reason) => {
                if reason_rank(reason) > reason_rank(best_reason) {
                    best_reason = reason;
                }
            }
        }
    }

    let src_rate = source.sample_rate.unwrap_or(48_000);
    let src_channels = source.channels.unwrap_or(2);
    // Prefer the first requested target whose output rate stays within `max_sample_rate`.
    let target = caps
        .transcode_targets
        .iter()
        .copied()
        .find(|&candidate| match caps.max_sample_rate {
            Some(cap) => choose_output_rate(src_rate, candidate, Some(cap)) <= cap,
            None => true,
        })
        .or_else(|| caps.transcode_targets.first().copied())
        .unwrap_or(TargetCodec::Opus);
    let sample_rate = choose_output_rate(src_rate, target, caps.max_sample_rate);
    let channels = choose_output_channels(src_channels, caps.max_channels);
    let default_kbps = settings.default_bitrate(target);
    let requested = caps.max_bitrate_kbps.map(|cap| cap.min(default_kbps));
    let bitrate_kbps =
        choose_output_bitrate(target, requested, default_kbps, sample_rate, channels);

    PlaybackDecision::Transcode {
        codec: target,
        container: target.container(),
        bitrate_kbps,
        sample_rate,
        channels,
        reason: best_reason,
    }
}

fn match_profile(
    source: &MediaSource,
    profile: &CodecProfile,
    caps: &ClientCapabilities,
) -> Result<(), TranscodeReason> {
    if !profile.container.eq_ignore_ascii_case(&source.container) {
        return Err(TranscodeReason::UnsupportedContainer);
    }
    if !profile
        .codecs
        .iter()
        .any(|c| c.eq_ignore_ascii_case(&source.codec))
    {
        return Err(TranscodeReason::UnsupportedCodec);
    }
    if let Some(max_br) = min_opt(profile.max_bitrate_kbps, caps.max_bitrate_kbps) {
        let effective_br = source
            .bitrate_kbps
            .or_else(|| estimate_bitrate_kbps(source));
        match effective_br {
            Some(src_br) if src_br <= max_br => {}
            _ => return Err(TranscodeReason::BitrateExceeded),
        }
    }
    if let Some(max_ch) = min_opt(profile.max_channels, caps.max_channels) {
        match source.channels {
            Some(src_ch) if src_ch <= max_ch => {}
            _ => return Err(TranscodeReason::ChannelsExceeded),
        }
    }
    if let Some(max_sr) = min_opt(profile.max_sample_rate, caps.max_sample_rate) {
        match source.sample_rate {
            Some(src_sr) if src_sr <= max_sr => {}
            _ => return Err(TranscodeReason::SampleRateExceeded),
        }
    }
    Ok(())
}

fn estimate_bitrate_kbps(source: &MediaSource) -> Option<u32> {
    let ms = source.duration.as_millis();
    if ms == 0 {
        return None;
    }
    let kbps = u128::from(source.size).saturating_mul(8) / ms;
    u32::try_from(kbps).ok()
}

fn min_opt<T: Ord>(a: Option<T>, b: Option<T>) -> Option<T> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) => Some(x),
        (None, Some(y)) => Some(y),
        (None, None) => None,
    }
}

const fn reason_rank(reason: TranscodeReason) -> u8 {
    match reason {
        TranscodeReason::UnsupportedContainer => 0,
        TranscodeReason::UnsupportedCodec => 1,
        TranscodeReason::BitrateExceeded => 2,
        TranscodeReason::ChannelsExceeded => 3,
        TranscodeReason::SampleRateExceeded => 4,
    }
}
