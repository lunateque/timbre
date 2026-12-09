//! Header probing and seek planning for Ogg Opus containers without allocating
//! an Opus PCM decoder.

use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::time::Duration;

use timbre_kernel::Fallible;

use crate::failures;
use crate::ogg_seek::{bisect_ogg_page, find_last_granule, read_page_at_cursor};
use crate::scan::duration_to_samples;
use crate::tail::{TAIL_VERIFY_MARGIN_SECS, needs_tail_check};

const MAX_OPUS_TAGS_PAGES: usize = 64;
const MAX_OPUS_TAGS_BYTES: usize = 1024 * 1024;
const HEADER_TYPE_BOS: u8 = 0x02;
const VORBIS_LAYOUTS: [(u8, u8, &[u8]); 8] = [
    (1, 0, &[0]),
    (1, 1, &[0, 1]),
    (2, 1, &[0, 2, 1]),
    (2, 2, &[0, 1, 2, 3]),
    (3, 2, &[0, 4, 1, 2, 3]),
    (4, 2, &[0, 4, 1, 2, 3, 5]),
    (4, 3, &[0, 4, 1, 2, 3, 5, 6]),
    (5, 3, &[0, 6, 1, 2, 3, 4, 5, 7]),
];

/// Validated `OpusHead` fields parsed without allocating `OpusTags` comments.
pub(crate) struct ParsedOpusHead {
    pub(crate) channels: u8,
    pub(crate) pre_skip: u16,
    pub(crate) output_gain_q8: i16,
    pub(crate) mapping_family: u8,
}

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
    let mut total_samples_48k = find_last_granule(file, serial, audio_start, file_len)?
        .map(|g| g.saturating_sub(u64::from(head.pre_skip)));
    if let Some(total) = total_samples_48k
        && needs_tail_check(total, OPUS_RATE_U32)
    {
        let pre_skip = u64::from(head.pre_skip);
        let margin = TAIL_VERIFY_MARGIN_SECS.saturating_mul(u64::from(OPUS_RATE_U32));
        let required = total.saturating_sub(margin);
        let probe = total.saturating_sub(u64::from(OPUS_RATE_U32)).max(required);
        let (_, landed) = bisect_ogg_page(
            file,
            serial,
            audio_start,
            file_len,
            pre_skip.saturating_add(probe),
        )?;
        if landed.saturating_sub(pre_skip) < required {
            total_samples_48k = None;
        }
    }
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

/// Parse `OpusHead` (page 0) and skip bounded `OpusTags` pages without
/// materializing tag strings. Leaves `file` positioned at `audio_start`.
fn read_opus_headers(file: &mut File) -> Fallible<(ParsedOpusHead, u32, u64)> {
    file.seek(SeekFrom::Start(0)).map_err(failures::io)?;
    let p0 = read_page_at_cursor(file, false)?
        .ok_or_else(|| failures::invalid("empty ogg opus file"))?;
    if (p0.header_type & HEADER_TYPE_BOS) == 0 {
        return Err(failures::invalid("ogg opus page 0 missing BOS flag"));
    }
    if p0.segments.last().copied().unwrap_or(255) == 255 || p0.payload.len() > 1024 {
        return Err(failures::invalid("invalid ogg opus head page"));
    }
    let head = parse_opus_head(&p0.payload)?;
    let serial = p0.serial;

    let mut total_tags_bytes = 0usize;
    let mut saw_magic = false;
    for _ in 0..MAX_OPUS_TAGS_PAGES {
        let page = read_page_at_cursor(file, false)?
            .ok_or_else(|| failures::invalid("truncated ogg opus tags header"))?;
        if page.serial != serial {
            return Err(failures::invalid("ogg opus tags serial mismatch"));
        }
        if !saw_magic {
            if page.payload.get(..8) != Some(b"OpusTags".as_slice()) {
                return Err(failures::invalid("missing OpusTags header packet"));
            }
            saw_magic = true;
        }
        total_tags_bytes = total_tags_bytes.saturating_add(page.payload.len());
        if total_tags_bytes > MAX_OPUS_TAGS_BYTES {
            return Err(failures::invalid("OpusTags header exceeds 1 MiB cap"));
        }
        if page.segments.last().is_some_and(|&s| s < 255) {
            let audio_start = file.stream_position().map_err(failures::io)?;
            return Ok((head, serial, audio_start));
        }
    }
    Err(failures::invalid("OpusTags spans too many Ogg pages"))
}

fn parse_opus_head(pkt: &[u8]) -> Fallible<ParsedOpusHead> {
    if pkt.len() < 19 || pkt.get(..8) != Some(b"OpusHead".as_slice()) {
        return Err(failures::invalid("missing OpusHead magic"));
    }
    let version = pkt.get(8).copied().unwrap_or(0);
    if (version & 0xF0) != 0 {
        return Err(failures::unsupported("unsupported OpusHead version"));
    }
    let channels = pkt.get(9).copied().unwrap_or(0);
    crate::dsp::validate_audio_params(48_000, channels)?;
    let pre_skip = u16::from_le_bytes(
        pkt.get(10..12)
            .and_then(|s| s.first_chunk::<2>())
            .copied()
            .unwrap_or([0; 2]),
    );
    let output_gain_q8 = i16::from_le_bytes(
        pkt.get(16..18)
            .and_then(|s| s.first_chunk::<2>())
            .copied()
            .unwrap_or([0; 2]),
    );
    let mapping_family = pkt.get(18).copied().unwrap_or(255);
    match mapping_family {
        0 => {
            if channels > 2 || pkt.len() != 19 {
                return Err(failures::invalid("invalid family-0 OpusHead layout"));
            }
        }
        1 => {
            let need = 21 + usize::from(channels);
            if pkt.len() != need {
                return Err(failures::invalid("invalid family-1 OpusHead length"));
            }
            let stream_count = pkt.get(19).copied().unwrap_or(0);
            let coupled_count = pkt.get(20).copied().unwrap_or(0);
            let mapping = pkt.get(21..need).unwrap_or(&[]);
            let expected = VORBIS_LAYOUTS
                .get(usize::from(channels.saturating_sub(1)))
                .ok_or_else(|| failures::unsupported("unsupported surround channel count"))?;
            if (stream_count, coupled_count, mapping) != *expected {
                return Err(failures::unsupported(
                    "unsupported custom Opus channel mapping",
                ));
            }
        }
        _ => {
            return Err(failures::unsupported(format!(
                "unsupported opus channel mapping family {mapping_family}"
            )));
        }
    }
    Ok(ParsedOpusHead {
        channels,
        pre_skip,
        output_gain_q8,
        mapping_family,
    })
}
