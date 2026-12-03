//! Ogg page parsing, CRC verification, reverse tail scan, and page bisection
//! seek for Ogg Opus files.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};

use timbre_kernel::Fallible;

use crate::failures;
use crate::ogg::{CAPTURE_PATTERN, MAX_SEGMENTS, PAGE_HEADER_LEN, ogg_crc32_page};

const REVERSE_SCAN_BYTES: u64 = 65_536;
const PAGE_SEARCH_WINDOW: usize = 131_072;
const MAX_CRC_ATTEMPTS_PER_WINDOW: u32 = 64;

/// One CRC-verified Ogg page read sequentially from a file.
pub(crate) struct ParsedPage {
    pub(crate) header_type: u8,
    pub(crate) granule: i64,
    pub(crate) serial: u32,
    pub(crate) segments: Vec<u8>,
    pub(crate) payload: Vec<u8>,
}

/// Read the next Ogg page from `file`'s current cursor position and verify its CRC.
pub(crate) fn read_page_at_cursor(file: &mut File) -> Fallible<Option<ParsedPage>> {
    let mut raw_hdr = [0u8; PAGE_HEADER_LEN];
    let n = read_up_to(file, &mut raw_hdr)?;
    if n == 0 {
        return Ok(None);
    }
    if n < PAGE_HEADER_LEN {
        return Err(failures::invalid("truncated ogg page header"));
    }
    if raw_hdr.get(..4) != Some(CAPTURE_PATTERN.as_slice()) || raw_hdr.get(4) != Some(&0) {
        return Err(failures::invalid("bad ogg page capture pattern or version"));
    }
    let header_type = raw_hdr.get(5).copied().unwrap_or(0);
    let granule = i64::from_le_bytes(read_array_8(&raw_hdr, 6));
    let serial = u32::from_le_bytes(read_array_4(&raw_hdr, 14));
    let expected_crc = u32::from_le_bytes(read_array_4(&raw_hdr, 22));
    let seg_count = usize::from(raw_hdr.get(26).copied().unwrap_or(0));
    if seg_count == 0 || seg_count > MAX_SEGMENTS {
        return Err(failures::invalid("invalid ogg segment count"));
    }
    let mut segments = vec![0u8; seg_count];
    if read_up_to(file, &mut segments)? < seg_count {
        return Err(failures::invalid("truncated ogg segment table"));
    }
    let payload_len: usize = segments.iter().map(|&s| usize::from(s)).sum();
    let mut payload = vec![0u8; payload_len];
    if read_up_to(file, &mut payload)? < payload_len {
        return Err(failures::invalid("truncated ogg page payload"));
    }
    if ogg_crc32_page(&raw_hdr, &segments, &payload) != expected_crc {
        return Err(failures::invalid("ogg page CRC mismatch"));
    }
    Ok(Some(ParsedPage {
        header_type,
        granule,
        serial,
        segments,
        payload,
    }))
}

/// Reverse-scan up to 64 KiB from EOF for the final valid granule position of `serial`.
pub(crate) fn find_last_granule(
    file: &mut File,
    serial: u32,
    audio_start: u64,
    file_len: u64,
) -> Fallible<Option<u64>> {
    if file_len <= audio_start {
        return Ok(None);
    }
    let start = file_len.saturating_sub(REVERSE_SCAN_BYTES).max(audio_start);
    let len = usize::try_from(file_len - start).unwrap_or(0);
    file.seek(SeekFrom::Start(start)).map_err(failures::io)?;
    let mut buf = vec![0u8; len];
    let n = read_up_to(file, &mut buf)?;
    let slice = buf.get(..n).unwrap_or(&[]);

    let mut pos = slice.len().saturating_sub(PAGE_HEADER_LEN);
    let mut crc_attempts = 0u32;
    loop {
        if crc_attempts >= MAX_CRC_ATTEMPTS_PER_WINDOW {
            break;
        }
        if let Some((granule, _, _)) =
            parse_verified_page_in_slice(slice, pos, serial, &mut crc_attempts)
        {
            return Ok(u64::try_from(granule).ok());
        }
        if pos == 0 {
            break;
        }
        pos -= 1;
    }
    Ok(None)
}

/// Bisect `[audio_start, file_len]` to find a non-continued page boundary whose
/// preceding page ended with `granule <= seek_granule`.
pub(crate) fn bisect_ogg_page(
    file: &mut File,
    serial: u32,
    audio_start: u64,
    file_len: u64,
    seek_granule: u64,
) -> Fallible<(u64, u64)> {
    let mut lo = audio_start;
    let mut hi = file_len;
    let mut best_offset = audio_start;
    let mut best_granule = 0u64;

    for _ in 0..40 {
        if hi.saturating_sub(lo) < 4096 {
            break;
        }
        let mid = lo + (hi - lo) / 2;
        let Some((page_off, page_end, granule, ends_packet)) =
            find_page_from(file, serial, mid, hi)?
        else {
            hi = mid;
            continue;
        };
        if granule <= seek_granule {
            if ends_packet {
                best_offset = page_end;
                best_granule = granule;
            }
            lo = page_end;
        } else {
            hi = page_off;
        }
    }
    Ok((best_offset, best_granule))
}

fn find_page_from(
    file: &mut File,
    serial: u32,
    start: u64,
    limit: u64,
) -> Fallible<Option<(u64, u64, u64, bool)>> {
    if start >= limit {
        return Ok(None);
    }
    let window = usize::try_from(limit - start)
        .unwrap_or(PAGE_SEARCH_WINDOW)
        .min(PAGE_SEARCH_WINDOW);
    file.seek(SeekFrom::Start(start)).map_err(failures::io)?;
    let mut buf = vec![0u8; window];
    let n = read_up_to(file, &mut buf)?;
    let slice = buf.get(..n).unwrap_or(&[]);

    let mut pos = 0usize;
    let mut crc_attempts = 0u32;
    while pos + PAGE_HEADER_LEN <= slice.len() && crc_attempts < MAX_CRC_ATTEMPTS_PER_WINDOW {
        if let Some((granule, total_len, ends_packet)) =
            parse_verified_page_in_slice(slice, pos, serial, &mut crc_attempts)
        {
            let page_off = start.saturating_add(u64::try_from(pos).unwrap_or(0));
            let page_end = page_off.saturating_add(total_len);
            if let Ok(g) = u64::try_from(granule) {
                return Ok(Some((page_off, page_end, g, ends_packet)));
            }
        }
        pos += 1;
    }
    Ok(None)
}

fn parse_verified_page_in_slice(
    slice: &[u8],
    pos: usize,
    target_serial: u32,
    crc_attempts: &mut u32,
) -> Option<(i64, u64, bool)> {
    let hdr = slice.get(pos..pos + PAGE_HEADER_LEN)?;
    if hdr.get(..4) != Some(CAPTURE_PATTERN.as_slice()) || hdr.get(4) != Some(&0) {
        return None;
    }
    let serial = u32::from_le_bytes(read_array_4(hdr, 14));
    if serial != target_serial {
        return None;
    }
    let granule = i64::from_le_bytes(read_array_8(hdr, 6));
    if granule < 0 {
        return None;
    }
    let seg_count = usize::from(*hdr.get(26)?);
    if seg_count == 0 || seg_count > MAX_SEGMENTS {
        return None;
    }
    let segs_start = pos + PAGE_HEADER_LEN;
    let segs = slice.get(segs_start..segs_start + seg_count)?;
    let payload_len: usize = segs.iter().map(|&s| usize::from(s)).sum();
    let payload_start = segs_start + seg_count;
    let payload = slice.get(payload_start..payload_start + payload_len)?;
    let total = PAGE_HEADER_LEN + seg_count + payload_len;
    if *crc_attempts >= MAX_CRC_ATTEMPTS_PER_WINDOW {
        return None;
    }
    *crc_attempts += 1;
    let expected_crc = u32::from_le_bytes(read_array_4(hdr, 22));
    if ogg_crc32_page(hdr, segs, payload) != expected_crc {
        return None;
    }
    let ends_packet = segs.last().is_some_and(|&s| s < 255);
    Some((granule, u64::try_from(total).ok()?, ends_packet))
}

fn read_array_4(slice: &[u8], off: usize) -> [u8; 4] {
    slice
        .get(off..off + 4)
        .and_then(|s| s.first_chunk::<4>())
        .copied()
        .unwrap_or([0u8; 4])
}

fn read_array_8(slice: &[u8], off: usize) -> [u8; 8] {
    slice
        .get(off..off + 8)
        .and_then(|s| s.first_chunk::<8>())
        .copied()
        .unwrap_or([0u8; 8])
}

pub(crate) fn read_up_to(file: &mut File, buf: &mut [u8]) -> Fallible<usize> {
    let mut total = 0usize;
    while total < buf.len() {
        let Some(dst) = buf.get_mut(total..) else {
            break;
        };
        let n = file.read(dst).map_err(failures::io)?;
        if n == 0 {
            break;
        }
        total += n;
    }
    Ok(total)
}

/// Sniff whether `file` starts with an Ogg page whose first packet is `OpusHead`.
/// Always rewinds `file` back to offset 0.
pub(crate) fn is_ogg_opus(file: &mut File) -> Fallible<bool> {
    file.seek(SeekFrom::Start(0)).map_err(failures::io)?;
    let mut buf = [0u8; 64];
    let n = read_up_to(file, &mut buf)?;
    file.seek(SeekFrom::Start(0)).map_err(failures::io)?;
    if n < PAGE_HEADER_LEN + 9 || buf.get(..4) != Some(CAPTURE_PATTERN.as_slice()) {
        return Ok(false);
    }
    let seg_count = usize::from(buf.get(26).copied().unwrap_or(0));
    let pkt_start = PAGE_HEADER_LEN.saturating_add(seg_count);
    Ok(buf.get(pkt_start..pkt_start + 8) == Some(b"OpusHead".as_slice()))
}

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

/// Parse `OpusHead` (page 0) and skip bounded `OpusTags` pages without
/// materializing tag strings. Leaves `file` positioned at `audio_start`.
pub(crate) fn read_opus_headers(file: &mut File) -> Fallible<(ParsedOpusHead, u32, u64)> {
    file.seek(SeekFrom::Start(0)).map_err(failures::io)?;
    let p0 = read_page_at_cursor(file)?.ok_or_else(|| failures::invalid("empty ogg opus file"))?;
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
        let page = read_page_at_cursor(file)?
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

/// Convert Vorbis/Ogg Opus family-1 channel order into SMPTE order for BS.775 downmix.
pub(crate) fn vorbis_to_smpte(input: &[f32], ch: usize, out: &mut Vec<f32>) {
    out.reserve(input.len());
    for frame in input.chunks_exact(ch) {
        let g = |i: usize| frame.get(i).copied().unwrap_or(0.0);
        match ch {
            3 => out.extend_from_slice(&[g(0), g(2), g(1)]),
            5 => out.extend_from_slice(&[g(0), g(2), g(1), g(3), g(4)]),
            6 => out.extend_from_slice(&[g(0), g(2), g(1), g(5), g(3), g(4)]),
            7 => out.extend_from_slice(&[g(0), g(2), g(1), g(6), g(5), g(3), g(4)]),
            8 => out.extend_from_slice(&[g(0), g(2), g(1), g(7), g(3), g(4), g(5), g(6)]),
            _ => out.extend_from_slice(frame),
        }
    }
}
