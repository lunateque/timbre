//! Streaming Ogg Opus encoder with optional exact-length CBR mode.

use std::sync::OnceLock;

use opus_pure::{Application, MAX_PACKET_BYTES, OpusEncoder, RateControl};
use timbre_kernel::Fallible;

use crate::failures;
use crate::ogg::{OggOpusMuxer, PACKET_SAMPLES_48K, exact_cbr_stream_bytes};

const OPUS_RATE: i32 = 48_000;
const FRAME_SAMPLES: usize = 960;
const MAX_EXACT_PAD_PACKETS: u64 = 500; // 10 s at 20 ms/packet (<= 640 KiB)

/// Exact per-packet byte length produced by Opus CBR for 20 ms frames at 48 kHz.
pub fn cbr_packet_bytes(bitrate_kbps: u32) -> usize {
    let target_bits = u64::from(bitrate_kbps).saturating_mul(20);
    usize::try_from((target_bits + 4) / 8).unwrap_or(1).max(1)
}

/// Lookahead pre-skip in 48 kHz samples for `Application::Audio` (cached).
///
/// # Errors
/// Returns `codec.encode` if the Opus encoder fails to initialize.
pub fn audio_pre_skip(channels: u8) -> Fallible<u16> {
    static PRE_SKIP_MONO: OnceLock<u16> = OnceLock::new();
    static PRE_SKIP_STEREO: OnceLock<u16> = OnceLock::new();
    let slot = if channels <= 1 {
        &PRE_SKIP_MONO
    } else {
        &PRE_SKIP_STEREO
    };
    if let Some(&cached) = slot.get() {
        return Ok(cached);
    }
    let ch = usize::from(channels.clamp(1, 2));
    let enc = OpusEncoder::new(OPUS_RATE, ch, Application::Audio)
        .map_err(|e| failures::encode(format!("opus probe init: {e}")))?;
    let lookahead = u16::try_from(enc.lookahead())
        .map_err(|_| failures::encode("opus lookahead out of u16 range"))?;
    let _ = slot.set(lookahead);
    Ok(lookahead)
}

/// Exact packet count, final granule, and byte size for CBR Ogg Opus output.
pub fn plan_cbr_opus(
    expected_48k_samples: u64,
    pre_skip: u16,
    bitrate_kbps: u32,
) -> Option<(u64, u64, u64)> {
    let pkt_bytes = cbr_packet_bytes(bitrate_kbps);
    if expected_48k_samples == 0 {
        let total_bytes = exact_cbr_stream_bytes(0, pkt_bytes)?;
        return Some((0, 0, total_bytes));
    }
    let final_granule = expected_48k_samples.checked_add(u64::from(pre_skip))?;
    if final_granule > i64::MAX.cast_unsigned() {
        return None;
    }
    let packet_count = final_granule.div_ceil(PACKET_SAMPLES_48K);
    let total_bytes = exact_cbr_stream_bytes(packet_count, pkt_bytes)?;
    Some((packet_count, final_granule, total_bytes))
}

/// Streaming 48 kHz Opus encoder writing framed Ogg Opus bytes.
pub(crate) struct StreamingOpusEncoder {
    encoder: OpusEncoder,
    muxer: OggOpusMuxer,
    channels: usize,
    pre_skip: u16,
    exact_cbr: bool,
    expected_pkt_bytes: usize,
    target_packets: Option<u64>,
    target_granule: Option<u64>,
    emitted_packets: u64,
    total_input_frames: u64,
    length_mismatch: bool,
    pending_pcm: Vec<f32>,
    packet_buf: Vec<u8>,
    padded_buf: Vec<u8>,
    finished: bool,
}

impl StreamingOpusEncoder {
    /// Construct the encoder and write the `OpusHead` + `OpusTags` pages into `out`.
    ///
    /// # Errors
    /// Returns `codec.encode` if the Opus encoder cannot be initialized.
    pub(crate) fn new(
        channels: u8,
        input_sample_rate: u32,
        bitrate_kbps: u32,
        exact_target: Option<(u64, u64)>,
        serial: u32,
        out: &mut Vec<u8>,
    ) -> Fallible<Self> {
        let ch = usize::from(channels);
        let mut encoder = OpusEncoder::new(OPUS_RATE, ch, Application::Audio)
            .map_err(|e| failures::encode(format!("opus init: {e}")))?;
        let max_kbps = if channels <= 1 { 300 } else { 510 };
        let kbps = bitrate_kbps.clamp(6, max_kbps);
        encoder.bitrate_bps = i32::try_from(kbps.saturating_mul(1000))
            .map_err(|_| failures::encode("opus bitrate overflow"))?;
        encoder.use_dtx = false;
        let exact_cbr = exact_target.is_some();
        encoder.rate_control = if exact_cbr {
            RateControl::Cbr
        } else {
            RateControl::ConstrainedVbr
        };
        let pre_skip = u16::try_from(encoder.lookahead())
            .map_err(|_| failures::encode("opus lookahead out of range"))?;
        let muxer = OggOpusMuxer::new(channels, pre_skip, input_sample_rate, serial, out);
        let (target_packets, target_granule) = match exact_target {
            Some((k, g)) => (Some(k), Some(g)),
            None => (None, None),
        };
        Ok(Self {
            encoder,
            muxer,
            channels: ch,
            pre_skip,
            exact_cbr,
            expected_pkt_bytes: cbr_packet_bytes(kbps),
            target_packets,
            target_granule,
            emitted_packets: 0,
            total_input_frames: 0,
            length_mismatch: false,
            pending_pcm: Vec::with_capacity(FRAME_SAMPLES * ch * 2),
            packet_buf: vec![0u8; MAX_PACKET_BYTES],
            padded_buf: Vec::with_capacity(MAX_PACKET_BYTES),
            finished: false,
        })
    }

    /// Push interleaved 48 kHz PCM samples and emit completed Ogg pages into `out`.
    ///
    /// # Errors
    /// Returns `codec.encode` if packet encoding or muxing fails.
    pub(crate) fn push_pcm(&mut self, interleaved: &[f32], out: &mut Vec<u8>) -> Fallible<()> {
        if self.finished || interleaved.is_empty() {
            return Ok(());
        }
        let frames = interleaved.len() / self.channels;
        if frames == 0 {
            return Ok(());
        }
        let sample_count = frames * self.channels;
        if let Some(slice) = interleaved.get(..sample_count) {
            self.pending_pcm.extend_from_slice(slice);
        }
        self.total_input_frames = self
            .total_input_frames
            .saturating_add(u64::try_from(frames).unwrap_or(0));
        self.drain_full_frames(out)
    }

    /// Flush encoder lookahead delay, enforce exact-length backstop if active,
    /// and emit the final EOS page into `out`.
    ///
    /// # Errors
    /// Returns `codec.encode` if final packet encoding or muxing fails.
    pub(crate) fn finish(&mut self, out: &mut Vec<u8>) -> Fallible<()> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;

        if self.total_input_frames > 0 {
            let flush_zeros = usize::from(self.pre_skip) * self.channels;
            self.pending_pcm
                .resize(self.pending_pcm.len() + flush_zeros, 0.0);
            self.drain_full_frames(out)?;
            if !self.pending_pcm.is_empty() {
                let block_samples = FRAME_SAMPLES * self.channels;
                self.pending_pcm.resize(block_samples, 0.0);
                self.drain_full_frames(out)?;
            }
        }

        if let Some(target_k) = self.target_packets {
            if self.emitted_packets < target_k {
                let shortfall = target_k - self.emitted_packets;
                if shortfall > MAX_EXACT_PAD_PACKETS {
                    return Err(failures::invalid(
                        "container duration mismatch exceeds Opus padding cap",
                    ));
                }
                self.length_mismatch = true;
                let silence = vec![0.0f32; FRAME_SAMPLES * self.channels];
                while self.emitted_packets < target_k {
                    self.encode_one_frame(&silence, out)?;
                }
            }
            let final_granule = self.target_granule.unwrap_or(0);
            self.muxer.finish(final_granule, out);
        } else {
            let final_granule = if self.total_input_frames == 0 {
                0
            } else {
                self.total_input_frames
                    .saturating_add(u64::from(self.pre_skip))
            };
            self.muxer.finish(final_granule, out);
        }
        Ok(())
    }

    /// Whether the exact-length backstop had to pad or truncate the stream.
    pub(crate) const fn length_mismatch(&self) -> bool {
        self.length_mismatch
    }

    /// Whether the encoder already reached its exact-length packet budget.
    pub(crate) fn at_exact_limit(&self) -> bool {
        self.target_packets
            .is_some_and(|target| self.emitted_packets >= target)
    }

    fn drain_full_frames(&mut self, out: &mut Vec<u8>) -> Fallible<()> {
        let block_samples = FRAME_SAMPLES * self.channels;
        let mut consumed = 0usize;
        while self.pending_pcm.len().saturating_sub(consumed) >= block_samples {
            if let Some(target_k) = self.target_packets
                && self.emitted_packets >= target_k
            {
                self.length_mismatch = true;
                self.pending_pcm.clear();
                return Ok(());
            }
            let frame = self
                .pending_pcm
                .get(consumed..consumed + block_samples)
                .map_or_default(<[f32]>::to_vec);
            self.encode_one_frame(&frame, out)?;
            consumed += block_samples;
        }
        if consumed > 0 {
            self.pending_pcm.drain(..consumed);
        }
        Ok(())
    }

    fn encode_one_frame(&mut self, block: &[f32], out: &mut Vec<u8>) -> Fallible<()> {
        let n = self
            .encoder
            .encode(block, FRAME_SAMPLES, &mut self.packet_buf)
            .map_err(|e| failures::encode(format!("opus encode: {e}")))?;
        let raw = self
            .packet_buf
            .get(..n)
            .ok_or_else(|| failures::encode("opus encoder returned invalid packet length"))?;

        if self.exact_cbr && n != self.expected_pkt_bytes {
            pad_opus_code0(raw, self.expected_pkt_bytes, &mut self.padded_buf)?;
            self.muxer
                .push_packet(&self.padded_buf, PACKET_SAMPLES_48K, out)?;
        } else {
            self.muxer.push_packet(raw, PACKET_SAMPLES_48K, out)?;
        }
        self.emitted_packets = self.emitted_packets.saturating_add(1);
        Ok(())
    }
}

/// Defensively pad a single-frame (code 0) Opus packet to `target_len` bytes
/// using RFC 6716 section 3.2.5 code-3 padding.
fn pad_opus_code0(packet: &[u8], target_len: usize, out: &mut Vec<u8>) -> Fallible<()> {
    let Some((&toc, payload)) = packet.split_first() else {
        return Err(failures::encode("empty opus packet"));
    };
    if packet.len() > target_len {
        return Err(failures::encode(format!(
            "opus CBR packet {} exceeds target {}",
            packet.len(),
            target_len
        )));
    }
    if (toc & 0x03) != 0 {
        return Err(failures::encode(
            "unexpected non-code-0 opus packet in CBR padding guard",
        ));
    }
    let diff = target_len - packet.len();
    out.clear();
    out.reserve(target_len);
    out.push((toc & 0xFC) | 0x03);
    if diff == 1 {
        // Code 3, 1 frame, no padding byte needed (frame-count byte itself adds 1 byte).
        out.push(0x01);
        out.extend_from_slice(payload);
        return Ok(());
    }
    // Code 3, 1 frame, padding flag set.
    out.push(0x41);
    let mut rem = diff - 1;
    let mut zero_pad = 0usize;
    while rem > 255 {
        out.push(255);
        zero_pad += 254;
        rem -= 255;
    }
    let last_len =
        u8::try_from(rem - 1).map_err(|_| failures::encode("opus padding remainder overflow"))?;
    out.push(last_len);
    zero_pad += rem - 1;
    out.extend_from_slice(payload);
    out.resize(out.len() + zero_pad, 0);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_length_padding_cap_rejects_excessive_shortfall() {
        let mut out = Vec::new();
        let target_k = MAX_EXACT_PAD_PACKETS + 10;
        let target_g = target_k * PACKET_SAMPLES_48K;
        let mut enc =
            StreamingOpusEncoder::new(1, 48_000, 128, Some((target_k, target_g)), 1, &mut out)
                .unwrap();
        let err = enc.finish(&mut out).unwrap_err();
        assert_eq!(err.code(), failures::INVALID);
    }
}
