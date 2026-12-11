//! Contract fuzz targets for the `radio` module's ICY metadata deinterleaver
//! and its PLS/M3U station playlist parser.

use timbre_radio::fuzzing::{
    MAX_PLAYLIST_BYTES, deinterleave, is_stream_url, playlist_streams, stream_title,
};

/// The documented ICY layout read directly: `interval` audio bytes, one
/// length byte `L`, `L * 16` metadata bytes, repeated. Only complete,
/// non-empty blocks are reported.
fn reference(interval: usize, wire: &[u8]) -> (Vec<u8>, Vec<Vec<u8>>) {
    if interval == 0 {
        return (wire.to_vec(), Vec::new());
    }
    let mut audio = Vec::new();
    let mut blocks = Vec::new();
    let mut at = 0;
    while at < wire.len() {
        let end = (at + interval).min(wire.len());
        audio.extend_from_slice(&wire[at..end]);
        at = end;
        let Some(&length) = wire.get(at) else { break };
        at += 1;
        let size = usize::from(length) * 16;
        if size > 0 && at + size <= wire.len() {
            blocks.push(wire[at..at + size].to_vec());
        }
        at += size;
    }
    (audio, blocks)
}

/// Exercise the deinterleaver: the first two bytes choose `icy-metaint`
/// (0 to 1023), the third a chunk stride, the rest is the upstream wire.
/// Whole, strided and byte-by-byte feeding must agree with each other and
/// with the reference reading of the format; every title must be non-blank
/// and free of control characters.
///
/// # Panics
/// Panics when chunking changes the output, the output differs from the
/// reference, or a title breaks its contract.
pub fn icy_deinterleave(data: &[u8]) {
    let [hi, lo, stride, wire @ ..] = data else {
        return;
    };
    let interval = usize::from(u16::from_be_bytes([*hi, *lo]) % 1024);
    let stride = usize::from(*stride).max(1);

    let whole = deinterleave(interval, &[wire]);
    assert_eq!(whole, reference(interval, wire), "differs from the format");
    let strided: Vec<&[u8]> = wire.chunks(stride).collect();
    assert_eq!(deinterleave(interval, &strided), whole, "stride {stride}");
    let bytes: Vec<&[u8]> = wire.chunks(1).collect();
    assert_eq!(deinterleave(interval, &bytes), whole, "byte by byte");

    for block in &whole.1 {
        assert!(block.len() <= 255 * 16 && block.len() % 16 == 0);
        if let Some(title) = stream_title(block) {
            assert_eq!(title.trim(), title, "title is trimmed");
            assert!(!title.is_empty(), "blank titles are None");
            assert!(!title.chars().any(char::is_control), "{title:?}");
        }
    }
}

/// Exercise the playlist parser: every stream it returns is an accepted
/// stream URL taken verbatim from the body, at most 256 of them.
///
/// # Panics
/// Panics when a returned entry is not a stream URL, does not occur in the
/// body, or the entry cap is exceeded.
pub fn radio_playlist(data: &[u8]) {
    let Some(streams) = playlist_streams(data) else {
        return;
    };
    assert!(streams.len() <= 256, "entry cap");
    let bounded = &data[..data.len().min(MAX_PLAYLIST_BYTES)];
    let text = String::from_utf8_lossy(bounded);
    for stream in &streams {
        assert!(is_stream_url(stream), "{stream:?} is not a stream URL");
        assert!(
            text.contains(stream.as_str()),
            "{stream:?} is not in the body"
        );
    }
}
