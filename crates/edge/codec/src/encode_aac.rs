//! Streaming AAC-LC encoder emitting ADTS frames via `rusty_aac`.
//!
//! Uses `AacEncoder::set_streaming(true)` (2-frame lookahead, single-threaded,
//! bounded RAM). Because ADTS frame lengths vary slightly around the target
//! bitrate, AAC streams always use chunked transfer (`content_length = None`).

use rusty_aac::{AacEncoder, AacEncoderConfig, AdtsHeader, Error as AacError, write_adts_header};
use timbre_kernel::Fallible;

use crate::failures;

const ADTS_HEADER_LEN: usize = 7;
const MAX_ADTS_FRAME_LEN: usize = 8191;

/// Streaming AAC-LC encoder producing ADTS-framed bytes.
pub(crate) struct StreamingAacEncoder {
    encoder: AacEncoder,
    sample_rate: u32,
    channels: u16,
    saw_samples: bool,
    finished: bool,
}

impl StreamingAacEncoder {
    /// Create a streaming AAC-LC encoder for `sample_rate`, `channels` (`1..=2`), and `bitrate_kbps`.
    pub(crate) fn new(sample_rate: u32, channels: u8, bitrate_kbps: u32) -> Self {
        let kbps = bitrate_kbps.clamp(32, 320);
        let mut encoder = AacEncoder::new(AacEncoderConfig {
            bitrate_bps: kbps.saturating_mul(1000),
            ..Default::default()
        });
        encoder.set_streaming(true);
        Self {
            encoder,
            sample_rate,
            channels: u16::from(channels.clamp(1, 2)),
            saw_samples: false,
            finished: false,
        }
    }

    /// Push interleaved PCM samples and drain ready ADTS frames into `out`.
    ///
    /// # Errors
    /// Returns `codec.encode` if AAC encoding fails.
    pub(crate) fn push_pcm(&mut self, interleaved: &[f32], out: &mut Vec<u8>) -> Fallible<()> {
        if self.finished || interleaved.is_empty() {
            return Ok(());
        }
        let ch = usize::from(self.channels);
        let aligned = (interleaved.len() / ch) * ch;
        if aligned == 0 {
            return Ok(());
        }
        let Some(slice) = interleaved.get(..aligned) else {
            return Ok(());
        };
        self.saw_samples = true;
        self.encoder
            .push_pcm(slice, self.channels, self.sample_rate)
            .map_err(|e| failures::encode(format!("aac push_pcm: {e}")))?;
        self.drain_packets(out, false)
    }

    /// Flush buffered lookahead frames and drain remaining ADTS packets into `out`.
    ///
    /// # Errors
    /// Returns `codec.encode` if AAC draining fails.
    pub(crate) fn finish(&mut self, out: &mut Vec<u8>) -> Fallible<()> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        if !self.saw_samples {
            return Ok(());
        }
        self.encoder.finish();
        self.drain_packets(out, true)
    }

    fn drain_packets(&mut self, out: &mut Vec<u8>, finishing: bool) -> Fallible<()> {
        loop {
            match self.encoder.next_packet() {
                Ok(pkt) => {
                    let frame_length = pkt.data.len().saturating_add(ADTS_HEADER_LEN);
                    if frame_length > MAX_ADTS_FRAME_LEN {
                        return Err(failures::encode(
                            "aac packet exceeds 13-bit ADTS frame limit",
                        ));
                    }
                    let hdr = write_adts_header(&AdtsHeader {
                        object_type: 2,
                        sample_rate: self.sample_rate,
                        channels: self.channels,
                        frame_length,
                        header_len: ADTS_HEADER_LEN,
                    });
                    out.extend_from_slice(&hdr);
                    out.extend_from_slice(&pkt.data);
                }
                Err(AacError::Again) if !finishing => return Ok(()),
                Err(AacError::Eof) => return Ok(()),
                Err(err) => return Err(failures::encode(format!("aac drain: {err}"))),
            }
        }
    }
}
