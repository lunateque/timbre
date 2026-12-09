//! Bounded tail verification for exact-length transcode `Content-Length` framing.
//!
//! Before committing a fixed HTTP `Content-Length` on a streaming CBR transcode,
//! containers whose declared duration exceeds the safety margin (`5 s`, half of
//! the encoder backstop cap) are probed near their declared end. If no audio
//! packet reaches within that margin, exact-length mode is disabled and the
//! response falls back cleanly to chunked transfer framing instead of aborting
//! mid-body on premature EOF.

use symphonia::core::formats::{FormatReader, SeekMode, SeekTo};
use symphonia::core::units::{Time, TimeBase};

use crate::decode::samples_to_duration;
use crate::symphonia_probe::{SeekBudget, TrackInfo, ts_to_samples};

/// Shortfalls within this margin stay safely inside both the Opus (`~10 s`) and
/// MP3 (`~12+ s`) exact-length silence-padding backstops.
pub(crate) const TAIL_VERIFY_MARGIN_SECS: u64 = 5;

/// Cap on packets inspected after seeking near the container tail.
const MAX_TAIL_PROBE_PACKETS: u32 = 128;

/// Whether `total_samples` is long enough that a truncated file could exceed
/// the encoder's exact-length padding cap.
pub(crate) fn needs_tail_check(total_samples: u64, sample_rate: u32) -> bool {
    total_samples > TAIL_VERIFY_MARGIN_SECS.saturating_mul(u64::from(sample_rate))
}

/// Probe near `total_samples` to verify that decodable audio actually reaches
/// within [`TAIL_VERIFY_MARGIN_SECS`] of the declared end.
///
/// Consumes part of `budget` and moves `format`'s read cursor; callers must
/// reopen `format` at offset 0 before streaming audio.
pub(crate) fn verify_symphonia_tail(
    format: &mut dyn FormatReader,
    budget: &SeekBudget,
    info: &TrackInfo,
    total_samples: u64,
) -> bool {
    if !needs_tail_check(total_samples, info.sample_rate) {
        return true;
    }
    let margin = TAIL_VERIFY_MARGIN_SECS.saturating_mul(u64::from(info.sample_rate));
    let required = total_samples.saturating_sub(margin);
    let probe_sample = total_samples
        .saturating_sub(u64::from(info.sample_rate))
        .max(required);
    let probe_dur = samples_to_duration(probe_sample, info.sample_rate);
    let Ok(secs_i64) = i64::try_from(probe_dur.as_secs()) else {
        return false;
    };
    let Some(seek_time) = Time::try_new(secs_i64, probe_dur.subsec_nanos()) else {
        return false;
    };

    let seek_req = SeekTo::Time {
        time: seek_time,
        track_id: Some(info.track_id),
    };
    if format.seek(SeekMode::Coarse, seek_req).is_err() || budget.exceeded() {
        return false;
    }

    for _ in 0..MAX_TAIL_PROBE_PACKETS {
        match format.next_packet() {
            Ok(Some(pkt)) => {
                if pkt.track_id != info.track_id || pkt.data.is_empty() {
                    continue;
                }
                let start = ts_to_samples(pkt.pts, info.start_ts, info.time_base, info.sample_rate);
                let dur = dur_to_samples(pkt.dur.get(), info.time_base, info.sample_rate);
                if start.saturating_add(dur) >= required {
                    return true;
                }
            }
            Ok(None) | Err(_) => return false,
        }
    }
    false
}

fn dur_to_samples(dur: u64, time_base: Option<TimeBase>, sample_rate: u32) -> u64 {
    let Some(tb) = time_base else {
        return dur;
    };
    let numer = tb.numer.get();
    let denom = tb.denom.get();
    if numer == 1 && denom == sample_rate {
        return dur;
    }
    let num = u128::from(dur)
        .saturating_mul(u128::from(numer))
        .saturating_mul(u128::from(sample_rate));
    u64::try_from(num / u128::from(denom).max(1)).unwrap_or(u64::MAX)
}
