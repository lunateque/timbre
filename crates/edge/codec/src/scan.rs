//! Time-offset arithmetic and bounded header-only frame scanners for headerless
//! MP3 and raw ADTS streams.

use std::fs::File;
use std::io::{Read, Seek, SeekFrom};
use std::time::Duration;

use rusty_aac::{adts_raw_blocks, parse_adts};
use rusty_mp3::header::FrameHeader;
use timbre_kernel::Fallible;

use crate::failures;

const MAX_SCAN_BYTES: u64 = 16 * 1024 * 1024;
const MAX_SCAN_FRAMES: u64 = 250_000;
const SCAN_BUF_LEN: usize = 64 * 1024;

/// Convert a duration offset into exact sample frames at `sample_rate` with
/// checked `u128` arithmetic.
///
/// # Errors
/// Returns `codec.invalid` if the resulting sample offset overflows `u64`.
pub(crate) fn duration_to_samples(offset: Duration, sample_rate: u32) -> Fallible<u64> {
    let sr = u128::from(sample_rate);
    let secs = u128::from(offset.as_secs())
        .checked_mul(sr)
        .ok_or_else(|| failures::invalid("time offset seconds overflow"))?;
    let subsec = u128::from(offset.subsec_nanos())
        .checked_mul(sr)
        .map(|v| v / 1_000_000_000)
        .ok_or_else(|| failures::invalid("time offset subsec overflow"))?;
    let total = secs
        .checked_add(subsec)
        .ok_or_else(|| failures::invalid("time offset sample overflow"))?;
    u64::try_from(total).map_err(|_| failures::invalid("time offset exceeds u64 sample range"))
}

/// Skip any leading `ID3v2` tags and return the byte offset where audio begins.
fn skip_id3v2(file: &mut File) -> Fallible<u64> {
    let mut pos = 0u64;
    file.seek(SeekFrom::Start(0)).map_err(failures::io)?;
    let mut hdr = [0u8; 10];
    for _ in 0..8 {
        if read_exact_or_short(file, &mut hdr)? < 10 {
            break;
        }
        let Some(tag) = hdr.get(..3) else {
            break;
        };
        let b3 = hdr.get(3).copied().unwrap_or(0xFF);
        let b4 = hdr.get(4).copied().unwrap_or(0xFF);
        let b5 = hdr.get(5).copied().unwrap_or(0);
        let size_bytes = hdr.get(6..10).unwrap_or(&[]);
        if tag != b"ID3" || b3 == 0xFF || b4 == 0xFF || size_bytes.iter().any(|&b| (b & 0x80) != 0)
        {
            break;
        }
        let body_len = size_bytes
            .iter()
            .fold(0u64, |acc, &b| (acc << 7) | u64::from(b));
        let footer = if (b5 & 0x10) != 0 { 10u64 } else { 0u64 };
        let Some(next_pos) = pos
            .checked_add(10)
            .and_then(|v| v.checked_add(body_len))
            .and_then(|v| v.checked_add(footer))
        else {
            break;
        };
        pos = next_pos;
        file.seek(SeekFrom::Start(pos)).map_err(failures::io)?;
    }
    file.seek(SeekFrom::Start(pos)).map_err(failures::io)?;
    Ok(pos)
}

/// Result of inspecting an MP3 file's framing for exact sample count.
pub(crate) enum Mp3Scan {
    /// A Xing/Info/VBRI tag is present; trust the container demuxer's count.
    HasHeaderTag,
    /// Headerless MP3 scanned exact total decoded sample frames.
    ExactSamples(u64),
    /// Could not determine an exact count within scan bounds.
    Unknown,
}

/// Scan a raw MP3 file's frame headers (bounded) if no Xing/Info/VBRI tag exists.
///
/// Always rewinds `file` back to offset 0 before returning.
pub(crate) fn scan_mp3_if_headerless(file: &mut File) -> Fallible<Mp3Scan> {
    let result = scan_mp3_inner(file);
    let _ = file.seek(SeekFrom::Start(0));
    result
}

struct Mp3ScanState {
    first_header: Option<FrameHeader>,
    total_frames: u64,
    total_samples: u64,
}

enum ChunkVerdict {
    Continue(usize, bool),
    Done(Mp3Scan),
}

fn scan_mp3_chunk(avail: &[u8], eof: bool, state: &mut Mp3ScanState) -> ChunkVerdict {
    let mut pos = 0usize;
    let mut need_more = false;
    while pos + 4 <= avail.len() {
        let Some(rest) = avail.get(pos..) else {
            break;
        };
        if state.first_header.is_some()
            && (rest.starts_with(b"TAG")
                || rest.starts_with(b"APETAGEX")
                || rest.starts_with(b"ID3"))
        {
            return ChunkVerdict::Done(Mp3Scan::ExactSamples(state.total_samples));
        }
        let Some(raw4) = rest.first_chunk::<4>() else {
            break;
        };
        let Ok(hdr) = FrameHeader::parse(*raw4) else {
            pos += 1;
            continue;
        };
        if let Some(first) = &state.first_header
            && (hdr.version != first.version || hdr.sample_rate != first.sample_rate)
        {
            pos += 1;
            continue;
        }
        let frame_size = hdr.frame_size();
        if frame_size < 4 {
            pos += 1;
            continue;
        }
        if pos + frame_size > avail.len() {
            if eof {
                pos = avail.len();
            } else {
                need_more = true;
            }
            break;
        }
        if state.first_header.is_none() {
            if let Some(frame_bytes) = avail.get(pos..pos + frame_size)
                && has_xing_or_vbri(&hdr, frame_bytes)
            {
                return ChunkVerdict::Done(Mp3Scan::HasHeaderTag);
            }
            // Confirm a matching second frame (or trailing tag / EOF) before
            // committing `first_header`, preventing false 4-byte sync lock-on.
            let next_off = pos + frame_size;
            if next_off < avail.len() {
                let Some(next_rest) = avail.get(next_off..) else {
                    break;
                };
                if next_rest.len() < 4 && !eof {
                    need_more = true;
                    break;
                }
                let ok_follow = next_rest.starts_with(b"TAG")
                    || next_rest.starts_with(b"APETAGEX")
                    || next_rest.starts_with(b"ID3")
                    || next_rest
                        .first_chunk::<4>()
                        .and_then(|raw| FrameHeader::parse(*raw).ok())
                        .is_some_and(|n| {
                            n.version == hdr.version && n.sample_rate == hdr.sample_rate
                        });
                if !ok_follow {
                    pos += 1;
                    continue;
                }
            } else if !eof {
                need_more = true;
                break;
            }
            state.first_header = Some(hdr.clone());
        }
        state.total_frames = state.total_frames.saturating_add(1);
        if state.total_frames > MAX_SCAN_FRAMES {
            return ChunkVerdict::Done(Mp3Scan::Unknown);
        }
        let spf = u64::try_from(hdr.version.samples_per_frame()).unwrap_or(0);
        state.total_samples = state.total_samples.saturating_add(spf);
        pos += frame_size;
    }
    ChunkVerdict::Continue(pos, need_more)
}

fn scan_mp3_inner(file: &mut File) -> Fallible<Mp3Scan> {
    let file_len = file.metadata().map_err(failures::io)?.len();
    if file_len > MAX_SCAN_BYTES {
        return Ok(Mp3Scan::Unknown);
    }
    let start = skip_id3v2(file)?;
    let mut buf = vec![0u8; SCAN_BUF_LEN];
    let mut filled = 0usize;
    let mut eof = false;
    let mut scanned_bytes = start;
    let mut state = Mp3ScanState {
        first_header: None,
        total_frames: 0,
        total_samples: 0,
    };

    loop {
        if !eof && filled < SCAN_BUF_LEN / 2 {
            let n = read_some(file, &mut buf, filled)?;
            if n == 0 {
                eof = true;
            } else {
                filled += n;
            }
        }
        let Some(avail) = buf.get(..filled) else {
            break;
        };
        let (pos, need_more) = match scan_mp3_chunk(avail, eof, &mut state) {
            ChunkVerdict::Done(verdict) => return Ok(verdict),
            ChunkVerdict::Continue(p, m) => (p, m),
        };

        scanned_bytes = scanned_bytes.saturating_add(u64::try_from(pos).unwrap_or(0));
        if scanned_bytes > MAX_SCAN_BYTES {
            return Ok(Mp3Scan::Unknown);
        }
        if pos > 0 {
            buf.copy_within(pos..filled, 0);
            filled -= pos;
        }
        if eof {
            break;
        }
        if !need_more && pos == 0 {
            if filled >= SCAN_BUF_LEN {
                return Ok(Mp3Scan::Unknown);
            }
            let n = read_some(file, &mut buf, filled)?;
            if n == 0 {
                eof = true;
            } else {
                filled += n;
            }
        }
    }

    if state.total_frames > 0 {
        Ok(Mp3Scan::ExactSamples(state.total_samples))
    } else {
        Ok(Mp3Scan::Unknown)
    }
}

fn has_xing_or_vbri(hdr: &FrameHeader, frame: &[u8]) -> bool {
    let crc = if hdr.crc_protected { 2 } else { 0 };
    let xing_off = 4 + crc + hdr.side_info_len();
    if let Some(tag) = frame.get(xing_off..xing_off + 4)
        && (tag == b"Xing" || tag == b"Info")
    {
        return true;
    }
    frame.get(36..40) == Some(b"VBRI".as_slice())
}

/// Bounded header-only frame scan for raw ADTS `.aac` streams.
///
/// Always rewinds `file` back to offset 0 before returning.
pub(crate) fn scan_adts_samples(file: &mut File) -> Fallible<Option<u64>> {
    let result = scan_adts_inner(file);
    let _ = file.seek(SeekFrom::Start(0));
    result
}

fn scan_adts_inner(file: &mut File) -> Fallible<Option<u64>> {
    let file_len = file.metadata().map_err(failures::io)?.len();
    if file_len > MAX_SCAN_BYTES {
        return Ok(None);
    }
    let start = skip_id3v2(file)?;
    let mut buf = vec![0u8; SCAN_BUF_LEN];
    let mut filled = 0usize;
    let mut eof = false;
    let mut scanned = start;
    let mut frames = 0u64;
    let mut samples = 0u64;
    let mut expected_sig: Option<(u32, u16)> = None;

    loop {
        if !eof && filled < SCAN_BUF_LEN / 2 {
            let n = read_some(file, &mut buf, filled)?;
            if n == 0 {
                eof = true;
            } else {
                filled += n;
            }
        }
        let mut pos = 0usize;
        let mut need_more = false;
        while pos + 7 <= filled {
            let Some(hdr_slice) = buf.get(pos..pos + 7) else {
                break;
            };
            let Ok(hdr) = parse_adts(hdr_slice) else {
                return Ok(None);
            };
            let flen = hdr.frame_length;
            let hlen = hdr.header_len;
            if flen <= hlen {
                return Ok(None);
            }
            if pos + flen > filled {
                if eof || flen > SCAN_BUF_LEN {
                    return Ok(None);
                }
                need_more = true;
                break;
            }
            let sig = (hdr.sample_rate, hdr.channels);
            if let Some(prev) = expected_sig {
                if prev != sig {
                    return Ok(None);
                }
            } else {
                expected_sig = Some(sig);
            }
            frames = frames.saturating_add(1);
            if frames > MAX_SCAN_FRAMES {
                return Ok(None);
            }
            let blocks = 1u64.saturating_add(u64::from(adts_raw_blocks(hdr_slice)));
            samples = samples.saturating_add(blocks.saturating_mul(1024));
            pos += flen;
        }
        scanned = scanned.saturating_add(u64::try_from(pos).unwrap_or(0));
        if scanned > MAX_SCAN_BYTES {
            return Ok(None);
        }
        if pos > 0 {
            buf.copy_within(pos..filled, 0);
            filled -= pos;
        }
        if eof {
            break;
        }
        if !need_more && pos == 0 {
            if filled >= SCAN_BUF_LEN {
                return Ok(None);
            }
            let n = read_some(file, &mut buf, filled)?;
            if n == 0 {
                eof = true;
            } else {
                filled += n;
            }
        }
    }

    if frames > 0 {
        Ok(Some(samples))
    } else {
        Ok(None)
    }
}

fn read_exact_or_short(file: &mut File, buf: &mut [u8]) -> Fallible<usize> {
    let mut total = 0usize;
    while total < buf.len() {
        let Some(slice) = buf.get_mut(total..) else {
            break;
        };
        let n = file.read(slice).map_err(failures::io)?;
        if n == 0 {
            break;
        }
        total += n;
    }
    Ok(total)
}

fn read_some(file: &mut File, buf: &mut [u8], filled: usize) -> Fallible<usize> {
    let Some(dst) = buf.get_mut(filled..) else {
        return Ok(0);
    };
    file.read(dst).map_err(failures::io)
}
