//! ICY in-band metadata: the deinterleaver that strips metadata blocks out of
//! an upstream byte stream, and the `StreamTitle` reader.
//!
//! With `icy-metaint: N` the upstream sends N audio bytes, one length byte L,
//! then `L * 16` metadata bytes, and repeats. Chunk boundaries fall anywhere,
//! including inside the length byte's neighbourhood, so the deinterleaver is a
//! byte-exact state machine whose output does not depend on how the input was
//! split.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum State {
    /// This many audio bytes remain before the next length byte.
    Audio(usize),
    /// The next byte is the metadata length.
    Length,
    /// This many metadata bytes remain in the current block.
    Metadata(usize),
}

/// Chunk-boundary-independent ICY deinterleaver.
#[derive(Clone, Debug)]
pub(crate) struct IcyDemux {
    interval: usize,
    state: State,
    block: Vec<u8>,
}

impl IcyDemux {
    /// A deinterleaver for `icy-metaint: interval`; `0` passes every byte
    /// through as audio.
    pub(crate) fn new(interval: usize) -> Self {
        Self {
            interval,
            state: State::Audio(interval),
            block: Vec::new(),
        }
    }

    /// Append the audio bytes of `input` to `audio` and every metadata block
    /// completed inside `input` to `blocks`. Zero-length blocks are skipped.
    pub(crate) fn feed(
        &mut self,
        mut input: &[u8],
        audio: &mut Vec<u8>,
        blocks: &mut Vec<Vec<u8>>,
    ) {
        if self.interval == 0 {
            audio.extend_from_slice(input);
            return;
        }
        while !input.is_empty() {
            match self.state {
                State::Audio(remaining) => {
                    let take = remaining.min(input.len());
                    let (head, rest) = input.split_at(take);
                    audio.extend_from_slice(head);
                    input = rest;
                    self.state = if take == remaining {
                        State::Length
                    } else {
                        State::Audio(remaining - take)
                    };
                }
                State::Length => {
                    let Some((&length, rest)) = input.split_first() else {
                        return;
                    };
                    input = rest;
                    let size = usize::from(length) * 16;
                    self.state = if size == 0 {
                        State::Audio(self.interval)
                    } else {
                        self.block.clear();
                        State::Metadata(size)
                    };
                }
                State::Metadata(remaining) => {
                    let take = remaining.min(input.len());
                    let (head, rest) = input.split_at(take);
                    self.block.extend_from_slice(head);
                    input = rest;
                    if take == remaining {
                        blocks.push(std::mem::take(&mut self.block));
                        self.state = State::Audio(self.interval);
                    } else {
                        self.state = State::Metadata(remaining - take);
                    }
                }
            }
        }
    }
}

/// Parse an `icy-metaint` header value; absent, malformed or zero means the
/// stream carries no metadata.
pub(crate) fn parse_metaint(value: Option<&str>) -> usize {
    value
        .map(str::trim)
        .filter(|text| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
        .and_then(|text| text.parse::<usize>().ok())
        .unwrap_or(0)
}

/// The `StreamTitle` of one metadata block, decoded as UTF-8 when the bytes
/// are valid UTF-8 and as Latin-1 otherwise. `None` when the block has no
/// title or the title is blank.
pub(crate) fn stream_title(block: &[u8]) -> Option<String> {
    let end = block
        .iter()
        .rposition(|&b| b != 0)
        .map_or(0, |last| last + 1);
    let text = block.get(..end)?;
    let start = find_key(text, b"StreamTitle=")?;
    let value = text.get(start..)?;
    let raw = if let Some(quoted) = value.strip_prefix(b"'") {
        quoted_value(quoted)
    } else {
        let stop = value.iter().position(|&b| b == b';').unwrap_or(value.len());
        value.get(..stop).unwrap_or(value)
    };
    let decoded = decode(raw);
    let cleaned: String = decoded
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let trimmed = cleaned.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Byte offset just past `key`, matched ASCII case-insensitively at the start
/// of the block or after a `;`.
fn find_key(text: &[u8], key: &[u8]) -> Option<usize> {
    (0..text.len()).find_map(|at| {
        let at_boundary = at == 0 || text.get(at - 1) == Some(&b';');
        let candidate = text.get(at..at + key.len())?;
        (at_boundary && candidate.eq_ignore_ascii_case(key)).then_some(at + key.len())
    })
}

/// The text of a quoted value. A title may itself contain `';`, so the closing
/// quote is the first `';` followed by the end of the block or by another
/// `Key=` pair; without one the value runs to the last quote, or to the end.
fn quoted_value(quoted: &[u8]) -> &[u8] {
    let mut fallback = None;
    for (at, pair) in quoted.windows(2).enumerate() {
        if pair != b"';" {
            continue;
        }
        let rest = quoted.get(at + 2..).unwrap_or_default();
        if starts_next_pair(rest) {
            return quoted.get(..at).unwrap_or(quoted);
        }
        fallback.get_or_insert(at);
    }
    if let Some(at) = fallback {
        return quoted.get(..at).unwrap_or(quoted);
    }
    match quoted.iter().rposition(|&b| b == b'\'') {
        Some(at) => quoted.get(..at).unwrap_or(quoted),
        None => quoted,
    }
}

fn starts_next_pair(rest: &[u8]) -> bool {
    let rest = rest.trim_ascii_start();
    if rest.is_empty() {
        return true;
    }
    let name_len = rest
        .iter()
        .position(|b| !b.is_ascii_alphanumeric() && *b != b'_')
        .unwrap_or(rest.len());
    name_len > 0 && rest.get(name_len) == Some(&b'=')
}

fn decode(raw: &[u8]) -> String {
    match std::str::from_utf8(raw) {
        Ok(text) => text.to_owned(),
        Err(_) => raw.iter().map(|&b| char::from(b)).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// An upstream byte stream with `interval` audio bytes between metadata
    /// blocks, plus the audio it carries and the blocks it announces.
    fn interleave(
        audio: &[u8],
        interval: usize,
        metas: &[&[u8]],
    ) -> (Vec<u8>, Vec<u8>, Vec<Vec<u8>>) {
        let mut wire = Vec::new();
        let mut blocks = Vec::new();
        for (index, part) in audio.chunks(interval).enumerate() {
            wire.extend_from_slice(part);
            if part.len() < interval {
                break;
            }
            let meta = metas
                .get(index % metas.len().max(1))
                .copied()
                .unwrap_or(b"");
            let padded = meta.len().div_ceil(16) * 16;
            wire.push(u8::try_from(padded / 16).unwrap());
            wire.extend_from_slice(meta);
            wire.resize(wire.len() + padded - meta.len(), 0);
            if !meta.is_empty() {
                let mut block = meta.to_vec();
                block.resize(padded, 0);
                blocks.push(block);
            }
        }
        (wire, audio.to_vec(), blocks)
    }

    fn run(demux: &mut IcyDemux, parts: &[&[u8]]) -> (Vec<u8>, Vec<Vec<u8>>) {
        let mut audio = Vec::new();
        let mut blocks = Vec::new();
        for part in parts {
            demux.feed(part, &mut audio, &mut blocks);
        }
        (audio, blocks)
    }

    fn pattern(len: usize) -> Vec<u8> {
        (0..len)
            .map(|i| u8::try_from((i * 7 + i / 251) % 256).unwrap())
            .collect()
    }

    #[test]
    fn strips_every_block_and_keeps_the_audio_exact() {
        let metas: [&[u8]; 3] = [
            b"StreamTitle='One';",
            b"",
            b"StreamTitle='Two';StreamUrl='';",
        ];
        let (wire, audio, blocks) = interleave(&pattern(1000), 64, &metas);
        let (got_audio, got_blocks) = run(&mut IcyDemux::new(64), &[&wire]);
        assert_eq!(got_audio, audio);
        assert_eq!(got_blocks, blocks);
        assert_eq!(stream_title(&got_blocks[0]).as_deref(), Some("One"));
        assert_eq!(stream_title(&got_blocks[1]).as_deref(), Some("Two"));
    }

    #[test]
    fn output_does_not_depend_on_chunking() {
        let long_title = [b'x'; 300];
        let mut long_meta = b"StreamTitle='".to_vec();
        long_meta.extend_from_slice(&long_title);
        long_meta.extend_from_slice(b"';");
        let metas: [&[u8]; 3] = [b"StreamTitle='A';", &long_meta, b""];
        let (wire, audio, blocks) = interleave(&pattern(2000), 37, &metas);

        // Every two-way split, which puts a boundary at each byte once.
        for split in 0..=wire.len() {
            let (left, right) = wire.split_at(split);
            let (got_audio, got_blocks) = run(&mut IcyDemux::new(37), &[left, right]);
            assert_eq!(got_audio, audio, "split at {split}");
            assert_eq!(got_blocks, blocks, "split at {split}");
        }
        // Byte by byte, and several fixed strides.
        for stride in [1, 2, 3, 15, 16, 17, 36, 37, 38, 500] {
            let parts: Vec<&[u8]> = wire.chunks(stride).collect();
            let (got_audio, got_blocks) = run(&mut IcyDemux::new(37), &parts);
            assert_eq!(got_audio, audio, "stride {stride}");
            assert_eq!(got_blocks, blocks, "stride {stride}");
        }
    }

    #[test]
    fn zero_interval_passes_everything_through() {
        let bytes = pattern(300);
        let (audio, blocks) = run(&mut IcyDemux::new(0), &[&bytes[..10], &bytes[10..]]);
        assert_eq!(audio, bytes);
        assert_eq!(blocks, Vec::<Vec<u8>>::new());
    }

    #[test]
    fn metaint_header_parsing() {
        assert_eq!(parse_metaint(Some(" 16000 ")), 16000);
        assert_eq!(parse_metaint(Some("-1")), 0);
        assert_eq!(parse_metaint(Some("8k")), 0);
        assert_eq!(parse_metaint(None), 0);
    }

    #[test]
    fn title_survives_embedded_quotes_and_padding() {
        let block = b"StreamTitle='Rock';n'Roll - Band';StreamUrl='http://x';\0\0\0";
        assert_eq!(stream_title(block).as_deref(), Some("Rock';n'Roll - Band"));
        assert_eq!(
            stream_title(b"StreamTitle='It''s here';\0").as_deref(),
            Some("It''s here")
        );
    }

    #[test]
    fn title_without_quotes_or_terminator() {
        assert_eq!(
            stream_title(b"StreamTitle=Plain Title;StreamUrl='';").as_deref(),
            Some("Plain Title")
        );
        assert_eq!(
            stream_title(b"StreamTitle='Unterminated").as_deref(),
            Some("Unterminated")
        );
        assert_eq!(
            stream_title(b"streamtitle='lower';").as_deref(),
            Some("lower")
        );
    }

    #[test]
    fn title_decodes_latin1_when_not_utf8() {
        assert_eq!(
            stream_title(b"StreamTitle='Caf\xe9 \xc0 la carte';").as_deref(),
            Some("Caf\u{e9} \u{c0} la carte")
        );
        assert_eq!(
            stream_title("StreamTitle='Caf\u{e9}';".as_bytes()).as_deref(),
            Some("Caf\u{e9}")
        );
    }

    #[test]
    fn blank_or_missing_title_is_none() {
        assert_eq!(stream_title(b"StreamTitle='';\0\0"), None);
        assert_eq!(stream_title(b"StreamUrl='http://x';"), None);
        assert_eq!(stream_title(b"XStreamTitle='no';"), None);
        assert_eq!(stream_title(b""), None);
    }

    #[test]
    fn control_characters_become_spaces() {
        assert_eq!(
            stream_title(b"StreamTitle='A\r\nB';").as_deref(),
            Some("A  B")
        );
    }
}
