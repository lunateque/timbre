//! Deterministic fixed-packets-per-page Ogg Opus muxer (RFC 3533 and RFC 7845).
//!
//! Uses a fixed cadence (`PACKETS_PER_PAGE = 25`, 500 ms at 20 ms/packet) for
//! both VBR and CBR Opus streams so CBR output size has an exact closed-form
//! byte length and the final EOS page always carries RFC 7845 section 4.4
//! end-trim on the final audio page (never a trailing empty EOS page when at
//! least one audio packet was written).

use timbre_kernel::Fallible;

use crate::failures;

/// Capture pattern starting every Ogg page.
pub const CAPTURE_PATTERN: [u8; 4] = *b"OggS";
/// Fixed Ogg page header size before the segment lacing table.
pub const PAGE_HEADER_LEN: usize = 27;
/// Maximum lacing entries per Ogg page (RFC 3533).
pub const MAX_SEGMENTS: usize = 255;
/// Packets packed per audio Ogg page (25 * 20 ms = 500 ms).
pub const PACKETS_PER_PAGE: usize = 25;
/// Fixed Opus packet duration at 48 kHz granule clock (20 ms).
pub const PACKET_SAMPLES_48K: u64 = 960;

const HEADER_TYPE_BOS: u8 = 0x02;
const HEADER_TYPE_EOS: u8 = 0x04;
const OPUS_HEAD_LEN: usize = 19;
const OPUS_VENDOR: &[u8] = b"timbre";
// "OpusTags" (8) + vendor_len (4) + "timbre" (6) + comment_count (4) = 22.
const OPUS_TAGS_LEN: usize = 8 + 4 + OPUS_VENDOR.len() + 4;
// Page 0 (27 + 1 + 19 = 47) + Page 1 (27 + 1 + 22 = 50) = 97.
const HEADER_PAGES_BYTES: u64 = 97;
// Bare empty EOS page for a 0-packet stream (27 header + 1 zero-length segment).
const EMPTY_EOS_PAGE_BYTES: u64 = 28;

const OGG_CRC_POLY: u32 = 0x04c1_1db7;
const OGG_CRC_TABLE: [u32; 256] = build_crc_table();

const fn build_crc_table() -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut index = 0u32;
    let mut tail = table.as_mut_slice();
    while let [entry, rest @ ..] = tail {
        let mut r = index << 24;
        let mut bit = 0;
        while bit < 8 {
            r = if r & 0x8000_0000 != 0 {
                (r << 1) ^ OGG_CRC_POLY
            } else {
                r << 1
            };
            bit += 1;
        }
        *entry = r;
        index += 1;
        tail = rest;
    }
    table
}

/// Update a running RFC 3533 Ogg CRC-32 checksum with `data`.
pub fn ogg_crc32_update(mut crc: u32, data: &[u8]) -> u32 {
    for &byte in data {
        let idx = usize::from(u8::try_from(crc >> 24).unwrap_or(0) ^ byte);
        let entry = OGG_CRC_TABLE.get(idx).copied().unwrap_or(0);
        crc = (crc << 8) ^ entry;
    }
    crc
}

/// Compute the non-reflected RFC 3533 Ogg CRC-32 checksum.
pub fn ogg_crc32(data: &[u8]) -> u32 {
    ogg_crc32_update(0, data)
}

/// Compute an Ogg page CRC-32 with the checksum field zeroed, without allocating.
pub(crate) fn ogg_crc32_page(header_27: &[u8], segments: &[u8], payload: &[u8]) -> u32 {
    let mut crc = ogg_crc32_update(0, header_27.get(..22).unwrap_or(&[]));
    crc = ogg_crc32_update(crc, &[0u8; 4]);
    crc = ogg_crc32_update(crc, header_27.get(26..27).unwrap_or(&[]));
    crc = ogg_crc32_update(crc, segments);
    ogg_crc32_update(crc, payload)
}

/// Number of Ogg lacing bytes required for a packet of `len` bytes.
pub const fn lacing_count(len: usize) -> usize {
    (len / 255) + 1
}

/// Closed-form total Ogg Opus byte length for `packet_count` fixed-size CBR
/// packets of `packet_bytes` each.
pub fn exact_cbr_stream_bytes(packet_count: u64, packet_bytes: usize) -> Option<u64> {
    if packet_count == 0 {
        return Some(HEADER_PAGES_BYTES + EMPTY_EOS_PAGE_BYTES);
    }
    let segs_per_pkt = lacing_count(packet_bytes);
    if segs_per_pkt.saturating_mul(PACKETS_PER_PAGE) > MAX_SEGMENTS {
        return None;
    }
    let per_page = u64::try_from(PACKETS_PER_PAGE).ok()?;
    let pages = packet_count.div_ceil(per_page);
    let page_headers = pages.checked_mul(u64::try_from(PAGE_HEADER_LEN).ok()?)?;
    let per_pkt = u64::try_from(segs_per_pkt.checked_add(packet_bytes)?).ok()?;
    let body = packet_count.checked_mul(per_pkt)?;
    HEADER_PAGES_BYTES
        .checked_add(page_headers)?
        .checked_add(body)
}

/// Streaming Ogg Opus muxer emitting headers and fixed-cadence audio pages.
#[derive(Debug)]
pub struct OggOpusMuxer {
    serial: u32,
    sequence: u32,
    pending_packets: usize,
    pending_segments: Vec<u8>,
    pending_payload: Vec<u8>,
    cumulative_granule: u64,
    finished: bool,
}

impl OggOpusMuxer {
    /// Start a new Ogg Opus bitstream, writing `OpusHead` and `OpusTags` into `out`.
    pub fn new(
        channels: u8,
        pre_skip: u16,
        input_sample_rate: u32,
        serial: u32,
        out: &mut Vec<u8>,
    ) -> Self {
        let mut head = Vec::with_capacity(OPUS_HEAD_LEN);
        head.extend_from_slice(b"OpusHead");
        head.push(1); // version
        head.push(channels);
        head.extend_from_slice(&pre_skip.to_le_bytes());
        head.extend_from_slice(&input_sample_rate.to_le_bytes());
        head.extend_from_slice(&0i16.to_le_bytes()); // output gain
        head.push(0); // mapping family 0

        let mut tags = Vec::with_capacity(OPUS_TAGS_LEN);
        tags.extend_from_slice(b"OpusTags");
        let vendor_len = u32::try_from(OPUS_VENDOR.len()).unwrap_or(0);
        tags.extend_from_slice(&vendor_len.to_le_bytes());
        tags.extend_from_slice(OPUS_VENDOR);
        tags.extend_from_slice(&0u32.to_le_bytes());

        let mut muxer = Self {
            serial,
            sequence: 0,
            pending_packets: 0,
            pending_segments: Vec::with_capacity(MAX_SEGMENTS),
            pending_payload: Vec::with_capacity(8192),
            cumulative_granule: 0,
            finished: false,
        };
        muxer.emit_page(
            HEADER_TYPE_BOS,
            0,
            &[u8::try_from(OPUS_HEAD_LEN).unwrap_or(19)],
            &head,
            out,
        );
        muxer.emit_page(
            0,
            0,
            &[u8::try_from(OPUS_TAGS_LEN).unwrap_or(22)],
            &tags,
            out,
        );
        muxer
    }

    /// Push one completed Opus packet with duration `duration_48k` samples at 48 kHz.
    ///
    /// Flushes a full page before buffering the next packet so the final page
    /// remains buffered until [`finish`](Self::finish) stamps `EOS` and end-trim.
    ///
    /// # Errors
    /// Returns `codec.encode` if the packet requires more than 255 Ogg segments.
    pub fn push_packet(
        &mut self,
        packet: &[u8],
        duration_48k: u64,
        out: &mut Vec<u8>,
    ) -> Fallible<()> {
        if self.finished {
            return Ok(());
        }
        let segs = lacing_count(packet.len());
        if segs > MAX_SEGMENTS {
            return Err(failures::encode(
                "opus packet exceeds single Ogg page lacing limit",
            ));
        }
        if self.pending_packets > 0
            && (self.pending_packets >= PACKETS_PER_PAGE
                || self.pending_segments.len() + segs > MAX_SEGMENTS)
        {
            self.flush_pending(0, self.cumulative_granule, out);
        }
        let mut rem = packet.len();
        while rem >= 255 {
            self.pending_segments.push(255);
            rem -= 255;
        }
        self.pending_segments.push(u8::try_from(rem).unwrap_or(0));
        self.pending_payload.extend_from_slice(packet);
        self.pending_packets += 1;
        self.cumulative_granule = self.cumulative_granule.saturating_add(duration_48k);
        Ok(())
    }

    /// Emit the final EOS page, trimming its granule position to `final_granule`.
    ///
    /// When no audio packets were pushed, emits a valid empty EOS page (`granule = 0`).
    pub fn finish(&mut self, final_granule: u64, out: &mut Vec<u8>) {
        if self.finished {
            return;
        }
        self.finished = true;
        if self.pending_packets == 0 {
            self.emit_page(HEADER_TYPE_EOS, 0, &[0], &[], out);
        } else {
            let trimmed = final_granule.min(self.cumulative_granule);
            self.flush_pending(HEADER_TYPE_EOS, trimmed, out);
        }
    }

    fn flush_pending(&mut self, header_type: u8, granule: u64, out: &mut Vec<u8>) {
        let segs = std::mem::take(&mut self.pending_segments);
        let payload = std::mem::take(&mut self.pending_payload);
        self.pending_packets = 0;
        self.emit_page(header_type, granule, &segs, &payload, out);
        self.pending_segments = segs;
        self.pending_segments.clear();
        self.pending_payload = payload;
        self.pending_payload.clear();
    }

    fn emit_page(
        &mut self,
        header_type: u8,
        granule: u64,
        segments: &[u8],
        payload: &[u8],
        out: &mut Vec<u8>,
    ) {
        let start = out.len();
        out.extend_from_slice(&CAPTURE_PATTERN);
        out.push(0); // stream structure version
        out.push(header_type);
        out.extend_from_slice(&granule.to_le_bytes());
        out.extend_from_slice(&self.serial.to_le_bytes());
        out.extend_from_slice(&self.sequence.to_le_bytes());
        out.extend_from_slice(&[0u8; 4]); // CRC placeholder
        out.push(u8::try_from(segments.len()).unwrap_or(0));
        out.extend_from_slice(segments);
        out.extend_from_slice(payload);

        let crc = out.get(start..).map_or(0, ogg_crc32);
        if let Some(slot) = out.get_mut(start + 22..start + 26) {
            slot.copy_from_slice(&crc.to_le_bytes());
        }
        self.sequence = self.sequence.wrapping_add(1);
    }
}
