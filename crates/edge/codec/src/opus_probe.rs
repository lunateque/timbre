//! Header probing and seek planning for Ogg Opus containers without allocating
//! an Opus PCM decoder.

use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::time::Duration;

use timbre_kernel::Fallible;

use crate::failures;
use crate::ogg_seek::{ParsedOpusHead, bisect_ogg_page, find_last_granule, read_opus_headers};
use crate::scan::duration_to_samples;

pub(crate) const OPUS_RATE_U32: u32 = 48_000;
const PREROLL_SAMPLES_48K: u64 = 3_840; // 80 ms (4 * 20 ms) per RFC 7845 section 4.6
const MAX_DISCARD_SAMPLES_48K: u64 = 10 * 48_000;

/// Metadata probed from an Ogg Opus container without decoding audio.
pub(crate) struct OpusProbe {
    pub(crate) head: ParsedOpusHead,
    pub(crate) serial: u32,
    pub(crate) audio_start: u64,
    pub(crate) file_len: u64,
    pub(crate) total_samples_48k: Option<u64>,
}

/// Container seek plan shared by `HEAD` probing and `OpusFileDecoder::open`.
pub(crate) struct OpusSeekPlan {
    pub(crate) probe: OpusProbe,
    pub(crate) seek_offset: u64,
    pub(crate) start_granule: u64,
    pub(crate) target_granule: u64,
    pub(crate) max_discard_remaining: u64,
    pub(crate) actual_start_sample: u64,
    pub(crate) eof: bool,
}

/// Probe `OpusHead`, `serial`, `audio_start`, and exact total duration.
pub(crate) fn probe_opus(file: &mut File) -> Fallible<OpusProbe> {
    let file_len = file.metadata().map_err(failures::io)?.len();
    let (head, serial, audio_start) = read_opus_headers(file)?;
    let total_samples_48k = find_last_granule(file, serial, audio_start, file_len)?
        .map(|g| g.saturating_sub(u64::from(head.pre_skip)));
    file.seek(SeekFrom::Start(audio_start))
        .map_err(failures::io)?;

    Ok(OpusProbe {
        head,
        serial,
        audio_start,
        file_len,
        total_samples_48k,
    })
}

/// Probe an Ogg Opus file and compute the clamped seek plan for `time_offset`
/// without allocating any PCM decoder state.
pub(crate) fn plan_opus_seek(file: &mut File, time_offset: Duration) -> Fallible<OpusSeekPlan> {
    let probe = probe_opus(file)?;
    let pre_skip = u64::from(probe.head.pre_skip);
    let target_sample = duration_to_samples(time_offset, OPUS_RATE_U32)?;

    if let Some(total) = probe.total_samples_48k
        && target_sample >= total
    {
        let end_granule = pre_skip.saturating_add(total);
        return Ok(OpusSeekPlan {
            probe,
            seek_offset: 0,
            start_granule: end_granule,
            target_granule: end_granule,
            max_discard_remaining: 0,
            actual_start_sample: total,
            eof: true,
        });
    }

    let target_granule = pre_skip
        .checked_add(target_sample)
        .ok_or_else(|| failures::invalid("opus target granule overflow"))?;
    let (seek_offset, start_granule) = if target_sample == 0 {
        (probe.audio_start, 0u64)
    } else {
        let seek_granule = target_granule.saturating_sub(PREROLL_SAMPLES_48K);
        if seek_granule <= pre_skip {
            (probe.audio_start, 0u64)
        } else {
            bisect_ogg_page(
                file,
                probe.serial,
                probe.audio_start,
                probe.file_len,
                seek_granule,
            )?
        }
    };

    // Clamp `target_granule` to the bounded discard window so `actual_start`
    // and `content_length` match the first sample the decoder actually emits.
    let max_discard = MAX_DISCARD_SAMPLES_48K.saturating_add(pre_skip);
    let effective_target = target_granule.min(start_granule.saturating_add(max_discard));
    let actual_start_sample = effective_target.saturating_sub(pre_skip);

    Ok(OpusSeekPlan {
        probe,
        seek_offset,
        start_granule,
        target_granule: effective_target,
        max_discard_remaining: max_discard,
        actual_start_sample,
        eof: false,
    })
}
