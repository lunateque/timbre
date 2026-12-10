//! Byte-level HLS container sniffing, leading `ID3v2` stripping for packed audio
//! (`Mp3` / `Adts`), canonical `#EXT-X-MAP` identity, and fMP4 HE-AAC guard.

use super::HlsContainer;
use crate::url::ParsedUrl;
use timbre_kernel::media::ByteSpan;

/// Maximum leading `ID3v2` tag size stripped per segment (2 MiB).
const MAX_ID3_TAG_BYTES: usize = 2 * 1024 * 1024;
/// Maximum ISO-BMFF recursion depth when inspecting `moov -> ... -> esds`.
const MAX_BOX_DEPTH: usize = 8;

/// Canonical `#EXT-X-MAP` identity ignoring query strings so per-segment CDN
/// signatures do not trigger duplicate initialization segments mid-stream.
pub(crate) fn canonical_init_map_key(
    uri: &str,
    range: Option<ByteSpan>,
) -> (String, Option<ByteSpan>) {
    let base = ParsedUrl::parse(uri).map_or_else(
        |_| uri.split('?').next().unwrap_or(uri).to_owned(),
        |parsed| parsed.redacted_url(),
    );
    (base, range)
}

/// Sniff the audio container family from leading bytes of a fetched init map
/// or media segment, skipping any leading `ID3v2` tags.
pub(crate) fn sniff_container(data: &[u8]) -> Option<HlsContainer> {
    if is_isobmff_box(data) {
        return Some(HlsContainer::Fmp4);
    }
    let body = skip_all_complete_id3(data);
    if body.is_empty() {
        return None;
    }
    if is_mpeg_ts(body) {
        return Some(HlsContainer::MpegTs);
    }
    if is_adts_frame(body) {
        return Some(HlsContainer::Adts);
    }
    if is_mp3_frame(body) {
        return Some(HlsContainer::Mp3);
    }
    None
}

fn is_isobmff_box(data: &[u8]) -> bool {
    let Some(box_type) = data.get(4..8) else {
        return false;
    };
    matches!(box_type, b"ftyp" | b"styp" | b"moov" | b"moof")
}

fn is_mpeg_ts(data: &[u8]) -> bool {
    if data.first() != Some(&0x47) {
        return false;
    }
    if data.len() >= 189 {
        return data.get(188) == Some(&0x47);
    }
    data.len() >= 4 && data.get(1).is_some_and(|b| (b & 0x80) == 0)
}

fn is_adts_frame(data: &[u8]) -> bool {
    let (Some(&b0), Some(&b1), Some(&b2)) = (data.first(), data.get(1), data.get(2)) else {
        return false;
    };
    // 12-bit syncword 0xFFF, layer bits `00`, sampling_frequency_index != 15.
    b0 == 0xFF && (b1 & 0xF6) == 0xF0 && ((b2 >> 2) & 0x0F) != 0x0F
}

fn is_mp3_frame(data: &[u8]) -> bool {
    let (Some(&b0), Some(&b1), Some(&b2)) = (data.first(), data.get(1), data.get(2)) else {
        return false;
    };
    let version_bits = (b1 >> 3) & 0x03;
    let layer_bits = (b1 >> 1) & 0x03;
    let bitrate_idx = (b2 >> 4) & 0x0F;
    let sample_rate_idx = (b2 >> 2) & 0x03;
    b0 == 0xFF
        && (b1 & 0xE0) == 0xE0
        && version_bits != 0x01
        && layer_bits != 0x00
        && bitrate_idx != 0x0F
        && sample_rate_idx != 0x03
}

/// Inspect an fMP4 `#EXT-X-MAP` initialization segment and return `true` if
/// its `mp4a`/`esds` `AudioSpecificConfig` declares HE-AAC (SBR `objectType=5`
/// or PS `objectType=29`, or explicit SBR extension `0x2B7` with SBR present).
pub(crate) fn detect_he_aac_fmp4(init_bytes: &[u8]) -> bool {
    scan_boxes_for_he_aac(init_bytes, 0)
}

fn scan_boxes_for_he_aac(buf: &[u8], depth: usize) -> bool {
    if depth >= MAX_BOX_DEPTH {
        return false;
    }
    let mut pos = 0;
    while pos + 8 <= buf.len() {
        let Some(size_bytes) = buf.get(pos..pos + 4) else {
            break;
        };
        let Some(kind) = buf.get(pos + 4..pos + 8) else {
            break;
        };
        let raw_size = u32::from_be_bytes([
            size_bytes.first().copied().unwrap_or(0),
            size_bytes.get(1).copied().unwrap_or(0),
            size_bytes.get(2).copied().unwrap_or(0),
            size_bytes.get(3).copied().unwrap_or(0),
        ]);
        let (hdr_len, box_len) = if raw_size == 0 {
            (8_usize, buf.len().saturating_sub(pos))
        } else if raw_size == 1 {
            let Some(ext) = buf.get(pos + 8..pos + 16) else {
                break;
            };
            let ext_size = u64::from_be_bytes([
                ext.first().copied().unwrap_or(0),
                ext.get(1).copied().unwrap_or(0),
                ext.get(2).copied().unwrap_or(0),
                ext.get(3).copied().unwrap_or(0),
                ext.get(4).copied().unwrap_or(0),
                ext.get(5).copied().unwrap_or(0),
                ext.get(6).copied().unwrap_or(0),
                ext.get(7).copied().unwrap_or(0),
            ]);
            let Ok(len) = usize::try_from(ext_size) else {
                break;
            };
            (16_usize, len)
        } else {
            (8_usize, usize::try_from(raw_size).unwrap_or(0))
        };
        if box_len < hdr_len || pos.saturating_add(box_len) > buf.len() {
            break;
        }
        let Some(payload) = buf.get(pos + hdr_len..pos + box_len) else {
            break;
        };

        let found = match kind {
            b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" => {
                scan_boxes_for_he_aac(payload, depth + 1)
            }
            b"stsd" => payload
                .get(8..)
                .is_some_and(|entries| scan_boxes_for_he_aac(entries, depth + 1)),
            b"mp4a" | b"enca" => payload
                .get(28..)
                .is_some_and(|children| scan_boxes_for_he_aac(children, depth + 1)),
            b"esds" => payload.get(4..).is_some_and(esds_declares_he_aac),
            _ => false,
        };
        if found {
            return true;
        }
        pos = pos.saturating_add(box_len);
    }
    false
}

fn esds_declares_he_aac(data: &[u8]) -> bool {
    let mut pos = 0;
    while let Some(&tag) = data.get(pos) {
        pos += 1;
        let Some((len, next_pos)) = read_esds_len(data, pos) else {
            return false;
        };
        pos = next_pos;
        let Some(body) = data.get(pos..pos.saturating_add(len)) else {
            return false;
        };
        match tag {
            0x03 => {
                // ES_Descriptor: 2-byte ES_ID + 1-byte flags (+ optional fields).
                let Some(&flags) = body.get(2) else {
                    return false;
                };
                let mut inner = 3_usize;
                if (flags & 0x80) != 0 {
                    inner += 2;
                }
                if (flags & 0x40) != 0 {
                    let url_len = usize::from(body.get(inner).copied().unwrap_or(0));
                    inner += 1 + url_len;
                }
                if (flags & 0x20) != 0 {
                    inner += 2;
                }
                if body.get(inner..).is_some_and(esds_declares_he_aac) {
                    return true;
                }
            }
            0x04 => {
                // DecoderConfigDescriptor: 13 fixed bytes followed by DecoderSpecificInfo.
                if body.get(13..).is_some_and(esds_declares_he_aac) {
                    return true;
                }
            }
            0x05 => return audio_specific_config_is_he_aac(body),
            _ => {}
        }
        pos = pos.saturating_add(len);
    }
    false
}

fn read_esds_len(data: &[u8], start: usize) -> Option<(usize, usize)> {
    let mut len: usize = 0;
    let mut pos = start;
    for _ in 0..4 {
        let &byte = data.get(pos)?;
        pos += 1;
        len = (len << 7) | usize::from(byte & 0x7F);
        if (byte & 0x80) == 0 {
            return Some((len, pos));
        }
    }
    Some((len, pos))
}

fn audio_specific_config_is_he_aac(asc: &[u8]) -> bool {
    let Some(&b0) = asc.first() else {
        return false;
    };
    let obj_type = b0 >> 3;
    if matches!(obj_type, 5 | 29) {
        return true;
    }
    // Check explicit backwards-compatible SBR signaling (`syncExtensionType == 0x2B7`
    // after the base 16-bit AAC-LC AudioSpecificConfig).
    if obj_type == 2 && asc.len() >= 5 {
        let b2 = u16::from(asc.get(2).copied().unwrap_or(0));
        let b3 = u16::from(asc.get(3).copied().unwrap_or(0));
        let sync_ext = (b2 << 3) | (b3 >> 5);
        let ext_obj = b3 & 0x1F;
        let sbr_present = asc.get(4).is_some_and(|&b4| (b4 & 0x80) != 0);
        if sync_ext == 0x02B7 && ext_obj == 5 && sbr_present {
            return true;
        }
    }
    false
}

/// Incremental per-segment stripper that removes RFC 8216 section 3.4 leading `ID3v2`
/// timestamp tags from packed-audio (`Mp3` / `Adts`) HLS segments.
pub(crate) struct Id3Stripper {
    state: StripState,
}

enum StripState {
    HeaderBuf(Vec<u8>),
    Skipping(usize),
    Passthrough,
}

impl Id3Stripper {
    pub(crate) fn new() -> Self {
        Self {
            state: StripState::HeaderBuf(Vec::with_capacity(10)),
        }
    }

    /// Filter one incoming chunk, stripping any leading `ID3v2` tag(s) across
    /// chunk boundaries and returning remaining audio payload bytes.
    pub(crate) fn feed(&mut self, mut chunk: Vec<u8>) -> Vec<u8> {
        if matches!(self.state, StripState::Passthrough) {
            return chunk;
        }
        let mut slice = chunk.as_slice();
        loop {
            match &mut self.state {
                StripState::Passthrough => return slice.to_vec(),
                StripState::Skipping(rem) => {
                    if slice.len() < *rem {
                        *rem -= slice.len();
                        return Vec::new();
                    }
                    let skip = *rem;
                    slice = slice.get(skip..).unwrap_or(&[]);
                    self.state = StripState::HeaderBuf(Vec::with_capacity(10));
                    if slice.is_empty() {
                        return Vec::new();
                    }
                }
                StripState::HeaderBuf(buf) => {
                    let need = 10_usize.saturating_sub(buf.len());
                    let take = need.min(slice.len());
                    buf.extend_from_slice(slice.get(..take).unwrap_or(&[]));
                    slice = slice.get(take..).unwrap_or(&[]);
                    if buf.len() < 10 {
                        return Vec::new();
                    }
                    if let Some(body_len) = parse_id3v2_body_len(buf) {
                        buf.clear();
                        self.state = StripState::Skipping(body_len);
                        if slice.is_empty() {
                            return Vec::new();
                        }
                    } else {
                        let mut out = std::mem::take(buf);
                        out.extend_from_slice(slice);
                        self.state = StripState::Passthrough;
                        chunk.clear();
                        return out;
                    }
                }
            }
        }
    }

    /// Flush any buffered `< 10`-byte non-ID3 tail when a segment hits EOF.
    pub(crate) fn finish(&mut self) -> Vec<u8> {
        match &mut self.state {
            StripState::HeaderBuf(buf) => {
                let out = std::mem::take(buf);
                self.state = StripState::Passthrough;
                out
            }
            StripState::Skipping(_) | StripState::Passthrough => Vec::new(),
        }
    }
}

fn parse_id3v2_body_len(header: &[u8]) -> Option<usize> {
    if header.get(..3) != Some(b"ID3".as_slice()) {
        return None;
    }
    let ver_major = *header.get(3)?;
    let ver_minor = *header.get(4)?;
    let flags = *header.get(5)?;
    if ver_major == 0xFF || ver_minor == 0xFF {
        return None;
    }
    let s0 = *header.get(6)?;
    let s1 = *header.get(7)?;
    let s2 = *header.get(8)?;
    let s3 = *header.get(9)?;
    if ((s0 | s1 | s2 | s3) & 0x80) != 0 {
        return None;
    }
    let syncsafe = (usize::from(s0) << 21)
        | (usize::from(s1) << 14)
        | (usize::from(s2) << 7)
        | usize::from(s3);
    let footer = if (flags & 0x10) != 0 { 10 } else { 0 };
    let body_len = syncsafe.checked_add(footer)?;
    (body_len <= MAX_ID3_TAG_BYTES).then_some(body_len)
}

fn skip_all_complete_id3(mut data: &[u8]) -> &[u8] {
    while let Some(hdr) = data.get(..10) {
        let Some(body_len) = parse_id3v2_body_len(hdr) else {
            break;
        };
        let total = 10_usize.saturating_add(body_len);
        let Some(rest) = data.get(total..) else {
            return &[];
        };
        data = rest;
    }
    data
}
