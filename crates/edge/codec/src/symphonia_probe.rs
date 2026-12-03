//! Symphonia container probing, extension hints, timestamp conversion, and
//! raw MP3/ADTS exact-sample scanning.

use std::fs::File;

use symphonia::core::audio::Channels;
use symphonia::core::codecs::audio::AudioCodecParameters;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::well_known::{FORMAT_ID_ADTS, FORMAT_ID_MP3};
use symphonia::core::formats::{FormatId, FormatOptions, FormatReader, TrackType};
use symphonia::core::io::{MediaSourceStream, MediaSourceStreamOptions};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::units::{TimeBase, Timestamp};
use timbre_kernel::Fallible;

use crate::dsp::validate_audio_params;
use crate::failures;
use crate::scan::{Mp3Scan, scan_adts_samples, scan_mp3_if_headerless};

pub(crate) struct TrackInfo {
    pub(crate) track_id: u32,
    pub(crate) params: AudioCodecParameters,
    pub(crate) sample_rate: u32,
    pub(crate) channels: u8,
    pub(crate) num_frames: Option<u64>,
    pub(crate) time_base: Option<TimeBase>,
    pub(crate) start_ts: Timestamp,
}

pub(crate) fn open_format(
    file: File,
    container_hint: &str,
) -> Fallible<(Box<dyn FormatReader>, TrackInfo)> {
    let mss = MediaSourceStream::new(Box::new(file), MediaSourceStreamOptions::default());
    let mut hint = Hint::new();
    if let Some(ext) = normalize_container_hint(container_hint) {
        hint.with_extension(ext);
    }
    let format = symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(|e| failures::unsupported(format!("unrecognized container: {e}")))?;

    let track = format
        .default_track(TrackType::Audio)
        .ok_or_else(|| failures::unsupported("container has no audio track"))?
        .clone();
    let params = track
        .codec_params
        .as_ref()
        .and_then(|cp| cp.audio())
        .ok_or_else(|| failures::unsupported("track is not audio"))?
        .clone();

    let sample_rate = params
        .sample_rate
        .ok_or_else(|| failures::invalid("audio track missing sample rate"))?;
    let raw_channels = params
        .channels
        .as_ref()
        .map(Channels::count)
        .ok_or_else(|| failures::invalid("audio track missing channel layout"))?;
    let channels = u8::try_from(raw_channels)
        .map_err(|_| failures::invalid("audio track channel count exceeds u8"))?;
    validate_audio_params(sample_rate, channels)?;

    Ok((
        format,
        TrackInfo {
            track_id: track.id,
            params,
            sample_rate,
            channels,
            num_frames: track.num_frames,
            time_base: track.time_base,
            start_ts: track.start_ts,
        },
    ))
}

pub(crate) fn resolve_raw_exact(
    format_id: FormatId,
    num_frames: Option<u64>,
    scan_handle: Option<File>,
    need_exact: bool,
) -> Fallible<Option<u64>> {
    if !need_exact || !matches!(format_id, FORMAT_ID_MP3 | FORMAT_ID_ADTS) {
        return Ok(num_frames);
    }
    let Some(mut file) = scan_handle else {
        return Ok(None);
    };
    scan_confirmed_raw(format_id, num_frames, &mut file)
}

pub(crate) fn scan_confirmed_raw(
    format_id: FormatId,
    num_frames: Option<u64>,
    file: &mut File,
) -> Fallible<Option<u64>> {
    if format_id == FORMAT_ID_MP3 {
        match scan_mp3_if_headerless(file)? {
            Mp3Scan::HasHeaderTag => Ok(num_frames),
            Mp3Scan::ExactSamples(n) => Ok(Some(n)),
            Mp3Scan::Unknown => Ok(None),
        }
    } else {
        scan_adts_samples(file)
    }
}

/// Convert a Symphonia track timestamp (relative to `start_ts`) into sample frames.
pub(crate) fn ts_to_samples(
    ts: Timestamp,
    start_ts: Timestamp,
    time_base: Option<TimeBase>,
    sample_rate: u32,
) -> u64 {
    let Ok(delta) = u64::try_from(ts.get().saturating_sub(start_ts.get())) else {
        return 0;
    };
    let Some(tb) = time_base else {
        return delta;
    };
    let numer = tb.numer.get();
    let denom = tb.denom.get();
    if numer == 1 && denom == sample_rate {
        return delta;
    }
    let num = u128::from(delta)
        .saturating_mul(u128::from(numer))
        .saturating_mul(u128::from(sample_rate));
    u64::try_from(num / u128::from(denom).max(1)).unwrap_or(u64::MAX)
}

/// Map canonical container identifiers to Symphonia file-extension hints.
fn normalize_container_hint(hint: &str) -> Option<&'static str> {
    match hint.to_ascii_lowercase().as_str() {
        "flac" => Some("flac"),
        "mp3" | "mpeg" => Some("mp3"),
        "wav" | "wave" | "riff" => Some("wav"),
        "aiff" | "aif" => Some("aiff"),
        "caf" => Some("caf"),
        "mp4" | "m4a" | "isomp4" | "alac" => Some("m4a"),
        "ogg" | "oga" | "vorbis" => Some("ogg"),
        "mkv" | "mka" | "webm" => Some("mkv"),
        "aac" | "adts" => Some("aac"),
        _ => None,
    }
}
