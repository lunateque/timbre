//! LRC lyrics parsing for the `lyrics` operation: providers that serve LRC
//! text answer with `lines` built here instead of each writing a parser.

use serde::Serialize;

/// One synced line of a `lyrics` response entry.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LyricLine {
    /// Display time from track start in milliseconds.
    pub start_ms: u64,
    /// Line text (may be empty for an instrumental gap).
    pub text: String,
}

/// Parse LRC text into time-ordered lines.
///
/// Handles several stamps on one line (`[00:12.00][01:30.50]chorus`), two- or
/// three-digit fractions and `mm:ss` without a fraction. Metadata tags such as
/// `[ar:...]` and `[offset:...]` and lines without a stamp are skipped.
pub fn parse_lrc(text: &str) -> Vec<LyricLine> {
    let mut lines = Vec::new();
    for raw in text.lines() {
        let mut rest = raw.trim_start();
        let mut stamps = Vec::new();
        while let Some(after) = rest.strip_prefix('[') {
            let Some((tag, tail)) = after.split_once(']') else {
                break;
            };
            match parse_stamp(tag) {
                Some(ms) => stamps.push(ms),
                None => break,
            }
            rest = tail;
        }
        let words = rest.trim();
        lines.extend(stamps.into_iter().map(|start_ms| LyricLine {
            start_ms,
            text: words.to_owned(),
        }));
    }
    lines.sort_by_key(|l| l.start_ms);
    lines
}

fn parse_stamp(tag: &str) -> Option<u64> {
    let (min, sec) = tag.split_once(':')?;
    let minutes: u64 = min.trim().parse().ok()?;
    let (whole, frac) = sec.split_once(['.', ':']).unwrap_or((sec, ""));
    let seconds: u64 = whole.trim().parse().ok()?;
    if seconds >= 60 || !frac.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let frac_ms = match frac.len() {
        0 => 0,
        1 => frac.parse::<u64>().ok()?.saturating_mul(100),
        2 => frac.parse::<u64>().ok()?.saturating_mul(10),
        _ => frac.get(..3)?.parse::<u64>().ok()?,
    };
    Some(
        minutes
            .saturating_mul(60_000)
            .saturating_add(seconds.saturating_mul(1000))
            .saturating_add(frac_ms),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(start_ms: u64, text: &str) -> LyricLine {
        LyricLine {
            start_ms,
            text: text.to_owned(),
        }
    }

    #[test]
    fn repeated_stamps_fractions_and_tags_parse_into_ordered_lines() {
        let lrc = "[ar:Someone]\n[offset:+0]\n[00:12.34]First\n[01:02][00:05.5]Chorus\n\
                   [00:20.123]Third\nno stamp here\n[00:30.00]";
        assert_eq!(
            parse_lrc(lrc),
            vec![
                line(5_500, "Chorus"),
                line(12_340, "First"),
                line(20_123, "Third"),
                line(30_000, ""),
                line(62_000, "Chorus"),
            ]
        );
    }

    #[test]
    fn out_of_range_seconds_are_not_a_stamp() {
        assert_eq!(parse_lrc("[00:75.00]bad"), Vec::new());
    }
}
