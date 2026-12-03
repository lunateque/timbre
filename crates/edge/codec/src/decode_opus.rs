//! Ogg Opus file decoder (`opus-pure`) with Ogg page bisection seek and
//! RFC 7845 section 4.6 80 ms preroll.

use std::collections::VecDeque;
use std::fs::File;
use std::io::{Seek, SeekFrom};
use std::time::Duration;

use opus_pure::{MAX_PACKET_SAMPLES, OpusDecoder, OpusMSDecoder};
use timbre_kernel::Fallible;

use crate::failures;
pub(crate) use crate::ogg_seek::is_ogg_opus;
use crate::ogg_seek::{
    ParsedOpusHead, bisect_ogg_page, find_last_granule, read_opus_headers, read_page_at_cursor,
    vorbis_to_smpte,
};
use crate::scan::duration_to_samples;

const OPUS_RATE_U32: u32 = 48_000;
const OPUS_RATE_I32: i32 = 48_000;
const PREROLL_SAMPLES_48K: u64 = 3_840; // 80 ms (4 * 20 ms) per RFC 7845 section 4.6
const MAX_DISCARD_SAMPLES_48K: u64 = 10 * 48_000;
const MAX_CONSECUTIVE_ERRORS: u32 = 64;
const MAX_SKIPPED_PAGES: u32 = 1024;
const MAX_PACKET_BYTES: usize = 16 * 1024 * 1024;
const HEADER_TYPE_CONTINUED: u8 = 0x01;
const HEADER_TYPE_EOS: u8 = 0x04;

/// Metadata probed from an Ogg Opus container without decoding audio.
pub(crate) struct OpusProbe {
    pub(crate) head: ParsedOpusHead,
    pub(crate) serial: u32,
    pub(crate) audio_start: u64,
    pub(crate) file_len: u64,
    pub(crate) total_samples_48k: Option<u64>,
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

enum CoreDecoder {
    Standard { dec: Box<OpusDecoder>, gain: f32 },
    Multistream { dec: OpusMSDecoder, gain: f32 },
}

fn linear_gain(output_gain_q8: i16) -> f32 {
    if output_gain_q8 == 0 {
        1.0
    } else {
        #[expect(
            clippy::cast_possible_truncation,
            reason = "linear replay gain factor is stored as f32"
        )]
        {
            10.0f64.powf(f64::from(output_gain_q8) / (256.0 * 20.0)) as f32
        }
    }
}

impl CoreDecoder {
    fn from_head(head: &ParsedOpusHead) -> Fallible<Self> {
        let gain = linear_gain(head.output_gain_q8);
        if head.mapping_family == 0 {
            let dec = OpusDecoder::new(OPUS_RATE_I32, usize::from(head.channels))
                .map_err(|e| failures::invalid(format!("opus decoder init: {e}")))?;
            Ok(Self::Standard {
                dec: Box::new(dec),
                gain,
            })
        } else {
            let dec = OpusMSDecoder::new(
                OPUS_RATE_I32,
                usize::from(head.channels),
                head.mapping_family,
            )
            .map_err(|e| failures::invalid(format!("opus ms decoder init: {e}")))?;
            Ok(Self::Multistream { dec, gain })
        }
    }

    fn decode(
        &mut self,
        packet: &[u8],
        channels: usize,
        out: &mut [f32],
    ) -> Result<usize, opus_pure::Error> {
        let (n, gain) = match self {
            Self::Standard { dec, gain } => (dec.decode(packet, MAX_PACKET_SAMPLES, out)?, *gain),
            Self::Multistream { dec, gain } => {
                (dec.decode(packet, MAX_PACKET_SAMPLES, out)?, *gain)
            }
        };
        if (gain - 1.0).abs() > f32::EPSILON
            && let Some(slice) = out.get_mut(..n * channels)
        {
            for s in slice {
                *s *= gain;
            }
        }
        Ok(n)
    }
}

struct QueuedPacket {
    data: Vec<u8>,
    page_granule: i64,
    is_last_on_eos: bool,
}

/// Streaming Ogg Opus file decoder supporting page-bisection seek + preroll.
pub(crate) struct OpusFileDecoder {
    file: File,
    serial: u32,
    channels: u8,
    mapping_family: u8,
    decoder: CoreDecoder,
    target_granule: u64,
    cur_granule: u64,
    max_discard_remaining: u64,
    partial_packet: Vec<u8>,
    pending_packets: VecDeque<QueuedPacket>,
    saw_eos: bool,
    consecutive_errors: u32,
    block_buf: Vec<f32>,
    eof: bool,
    total_samples_48k: Option<u64>,
    actual_start_sample: u64,
}

impl OpusFileDecoder {
    /// Open an Ogg Opus file and seek to `time_offset` (bisect + 80 ms preroll).
    pub(crate) fn open(mut file: File, time_offset: Duration) -> Fallible<Self> {
        let probe = probe_opus(&mut file)?;
        let decoder = CoreDecoder::from_head(&probe.head)?;
        let pre_skip = u64::from(probe.head.pre_skip);
        let target_sample = duration_to_samples(time_offset, OPUS_RATE_U32)?;
        let ch = usize::from(probe.head.channels);

        if let Some(total) = probe.total_samples_48k
            && target_sample >= total
        {
            return Ok(Self {
                file,
                serial: probe.serial,
                channels: probe.head.channels,
                mapping_family: probe.head.mapping_family,
                decoder,
                target_granule: pre_skip.saturating_add(total),
                cur_granule: pre_skip.saturating_add(total),
                max_discard_remaining: 0,
                partial_packet: Vec::new(),
                pending_packets: VecDeque::new(),
                saw_eos: true,
                consecutive_errors: 0,
                block_buf: vec![0.0f32; MAX_PACKET_SAMPLES * ch],
                eof: true,
                total_samples_48k: probe.total_samples_48k,
                actual_start_sample: total,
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
                    &mut file,
                    probe.serial,
                    probe.audio_start,
                    probe.file_len,
                    seek_granule,
                )?
            }
        };

        file.seek(SeekFrom::Start(seek_offset))
            .map_err(failures::io)?;
        Ok(Self {
            file,
            serial: probe.serial,
            channels: probe.head.channels,
            mapping_family: probe.head.mapping_family,
            decoder,
            target_granule,
            cur_granule: start_granule,
            max_discard_remaining: MAX_DISCARD_SAMPLES_48K.saturating_add(pre_skip),
            partial_packet: Vec::new(),
            pending_packets: VecDeque::new(),
            saw_eos: false,
            consecutive_errors: 0,
            block_buf: vec![0.0f32; MAX_PACKET_SAMPLES * ch],
            eof: false,
            total_samples_48k: probe.total_samples_48k,
            actual_start_sample: target_sample,
        })
    }

    pub(crate) const fn channels(&self) -> u8 {
        self.channels
    }

    pub(crate) const fn sample_rate() -> u32 {
        OPUS_RATE_U32
    }

    pub(crate) const fn total_samples(&self) -> Option<u64> {
        self.total_samples_48k
    }

    pub(crate) const fn actual_start_sample(&self) -> u64 {
        self.actual_start_sample
    }

    /// Decode the next chunk of interleaved 48 kHz PCM into `out`.
    pub(crate) fn read_next_pcm(&mut self, out: &mut Vec<f32>) -> Fallible<bool> {
        out.clear();
        if self.eof {
            return Ok(false);
        }
        let ch = usize::from(self.channels);
        while out.is_empty() {
            let Some(pkt) = self.next_packet()? else {
                self.eof = true;
                return Ok(false);
            };
            let decoded_frames =
                if let Ok(n) = self.decoder.decode(&pkt.data, ch, &mut self.block_buf) {
                    self.consecutive_errors = 0;
                    n
                } else {
                    self.consecutive_errors += 1;
                    if self.consecutive_errors >= MAX_CONSECUTIVE_ERRORS {
                        return Err(failures::invalid("opus exceeded decode error limit"));
                    }
                    continue;
                };
            let frames_u64 = u64::try_from(decoded_frames).unwrap_or(0);
            let pkt_start = self.cur_granule;
            let mut pkt_end = pkt_start.saturating_add(frames_u64);
            self.cur_granule = pkt_end;

            if pkt.is_last_on_eos && pkt.page_granule >= 0 {
                let eos_g = u64::try_from(pkt.page_granule).unwrap_or(pkt_end);
                pkt_end = pkt_end.min(eos_g);
            }

            if pkt_end <= self.target_granule {
                if self.max_discard_remaining < frames_u64 {
                    self.target_granule = self.cur_granule;
                } else {
                    self.max_discard_remaining -= frames_u64;
                }
                continue;
            }

            let skip_frames = usize::try_from(self.target_granule.saturating_sub(pkt_start))
                .unwrap_or(0)
                .min(decoded_frames);
            let keep_end = usize::try_from(pkt_end.saturating_sub(pkt_start))
                .unwrap_or(decoded_frames)
                .min(decoded_frames);
            if keep_end > skip_frames
                && let Some(slice) = self.block_buf.get(skip_frames * ch..keep_end * ch)
            {
                if self.mapping_family == 1 && ch > 2 {
                    vorbis_to_smpte(slice, ch, out);
                } else {
                    out.extend_from_slice(slice);
                }
            }
        }
        Ok(true)
    }

    fn next_packet(&mut self) -> Fallible<Option<QueuedPacket>> {
        let mut skipped_pages = 0u32;
        loop {
            if let Some(pkt) = self.pending_packets.pop_front() {
                return Ok(Some(pkt));
            }
            if self.saw_eos {
                return Ok(None);
            }
            let Some(page) = read_page_at_cursor(&mut self.file)? else {
                self.saw_eos = true;
                return Ok(None);
            };
            if page.serial != self.serial {
                skipped_pages += 1;
                if skipped_pages >= MAX_SKIPPED_PAGES {
                    return Err(failures::invalid(
                        "too many consecutive non-audio Ogg pages",
                    ));
                }
                continue;
            }
            let is_cont = (page.header_type & HEADER_TYPE_CONTINUED) != 0;
            let is_eos = (page.header_type & HEADER_TYPE_EOS) != 0;
            if is_cont && self.partial_packet.is_empty() {
                let mut offset = 0usize;
                let mut seg_idx = 0usize;
                while let Some(&lace) = page.segments.get(seg_idx) {
                    offset += usize::from(lace);
                    seg_idx += 1;
                    if lace < 255 {
                        break;
                    }
                }
                self.queue_segments(
                    page.segments.get(seg_idx..).unwrap_or(&[]),
                    page.payload.get(offset..).unwrap_or(&[]),
                    page.granule,
                    is_eos,
                )?;
            } else {
                if !is_cont {
                    self.partial_packet.clear();
                }
                self.queue_segments(&page.segments, &page.payload, page.granule, is_eos)?;
            }
            if is_eos {
                self.saw_eos = true;
            }
            if self.pending_packets.is_empty() && !self.saw_eos {
                skipped_pages += 1;
                if skipped_pages >= MAX_SKIPPED_PAGES {
                    return Err(failures::invalid("too many consecutive empty Ogg pages"));
                }
            }
        }
    }

    fn queue_segments(
        &mut self,
        segments: &[u8],
        payload: &[u8],
        granule: i64,
        is_eos: bool,
    ) -> Fallible<()> {
        let mut off = 0usize;
        let mut completed_in_page = 0usize;
        for &lace in segments {
            let len = usize::from(lace);
            let Some(chunk) = payload.get(off..off + len) else {
                return Err(failures::invalid("ogg page payload truncated"));
            };
            off += len;
            if self.partial_packet.len().saturating_add(len) > MAX_PACKET_BYTES {
                return Err(failures::invalid("ogg opus packet exceeds 16 MiB cap"));
            }
            self.partial_packet.extend_from_slice(chunk);
            if lace < 255 {
                let data = std::mem::take(&mut self.partial_packet);
                if !data.is_empty() {
                    self.pending_packets.push_back(QueuedPacket {
                        data,
                        page_granule: granule,
                        is_last_on_eos: false,
                    });
                    completed_in_page += 1;
                }
            }
        }
        if is_eos
            && completed_in_page > 0
            && let Some(last) = self.pending_packets.back_mut()
        {
            last.is_last_on_eos = true;
        }
        Ok(())
    }
}
