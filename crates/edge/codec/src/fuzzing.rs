//! Thin, non-panicking fuzzing seam around `opus_pure::OggOpusReader`.

use std::io::Cursor;

use opus_pure::OggOpusReader;

/// Packets and stream metadata read back from an Ogg Opus byte slice.
#[derive(Debug)]
pub struct OggOpusReadback {
    /// Channel count from `OpusHead`.
    pub channels: u8,
    /// Pre-skip sample count from `OpusHead`.
    pub pre_skip: u16,
    /// Decoded audio packets in stream order.
    pub packets: Vec<Vec<u8>>,
    /// Granule position of the last packet page.
    pub last_granule: i64,
    /// Whether the final packet carried the Ogg EOS flag.
    pub saw_eos: bool,
}

/// Parse an Ogg Opus byte stream through `opus_pure::OggOpusReader`.
///
/// # Errors
/// Returns a diagnostic message if header or packet parsing fails.
pub fn read_ogg_opus(bytes: &[u8]) -> Result<OggOpusReadback, String> {
    let mut reader = OggOpusReader::new(Cursor::new(bytes)).map_err(|e| e.to_string())?;
    let channels = reader.head().channel_count;
    let pre_skip = reader.head().pre_skip;
    let mut packets = Vec::new();
    let mut last_granule = 0i64;
    let mut saw_eos = false;
    while let Some(pkt) = reader.read_packet().map_err(|e| e.to_string())? {
        last_granule = pkt.page_granule;
        saw_eos = pkt.end_of_stream;
        packets.push(pkt.data);
    }
    Ok(OggOpusReadback {
        channels,
        pre_skip,
        packets,
        last_granule,
        saw_eos,
    })
}
