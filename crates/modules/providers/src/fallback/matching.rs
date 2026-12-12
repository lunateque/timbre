//! Strict matching of fallback candidates against the track that failed.

use timbre_kernel::catalog::{TrackKey, normalize_key};
use timbre_kernel::providers::MatchMethod;

/// Words that turn a recording into a different one when only the candidate
/// carries them.
const VARIANT_WORDS: &[&str] = &[
    "remix",
    "remixed",
    "karaoke",
    "instrumental",
    "sped",
    "slowed",
    "nightcore",
    "cover",
    "live",
    "8d",
    "acapella",
    "tribute",
    "lofi",
];
/// Bracketed or dash-separated title parts made only of these words name an
/// edition of the same recording.
const EDITION_WORDS: &[&str] = &[
    "remaster",
    "remastered",
    "explicit",
    "clean",
    "mono",
    "stereo",
    "version",
    "edit",
    "radio",
    "album",
    "single",
    "original",
    "deluxe",
];
const FEATURE_WORDS: &[&str] = &["feat", "ft", "featuring"];

/// A source track this long or longer never matches a candidate of
/// [`PREVIEW_MAX_MS`] or less.
const FULL_TRACK_MIN_MS: u64 = 60_000;
const PREVIEW_MAX_MS: u64 = 35_000;
const DURATION_SLACK_MS: u64 = 5_000;
const DURATION_SLACK_PERCENT: u64 = 8;

/// What is known about the track that failed to play.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct TrackFacts {
    pub(crate) title: String,
    pub(crate) artist: Option<String>,
    /// Full length; a preview length never lands here.
    pub(crate) duration_ms: Option<u64>,
    /// Normalized ISRC.
    pub(crate) isrc: Option<String>,
}

impl TrackFacts {
    /// `None` when neither a title nor an ISRC is known.
    pub(crate) fn new(
        title: &str,
        artist: Option<&str>,
        duration_ms: Option<u64>,
        isrc: Option<&str>,
    ) -> Option<Self> {
        let isrc = isrc.and_then(|raw| normalize_key(TrackKey::Isrc, raw));
        let title = title.trim();
        if title_words(title).is_empty() && isrc.is_none() {
            return None;
        }
        Some(Self {
            title: title.to_owned(),
            artist: artist
                .map(str::trim)
                .filter(|a| !a.is_empty())
                .map(str::to_owned),
            duration_ms: duration_ms.filter(|&ms| ms > 0),
            isrc,
        })
    }

    /// Search text: primary artist and the title without featured artists
    /// or edition notes.
    pub(crate) fn query(&self) -> String {
        let mut words: Vec<String> = Vec::new();
        if let Some(artist) = &self.artist {
            words.extend(plain_words(artist));
        }
        words.extend(plain_words(&strip_features(&self.title)));
        words.join(" ")
    }
}

/// One possible replacement.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Candidate<'a> {
    pub(crate) title: &'a str,
    /// Credited artists as one display string.
    pub(crate) artist: &'a str,
    pub(crate) duration_ms: Option<u64>,
    pub(crate) isrcs: &'a [String],
    /// The source only offers a truncated preview.
    pub(crate) preview: bool,
}

/// How well a candidate matched; higher `score` wins.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Verdict {
    pub(crate) method: MatchMethod,
    pub(crate) score: u32,
}

/// Judge `candidate` against `source`; `None` rejects it.
pub(crate) fn assess(source: &TrackFacts, candidate: &Candidate<'_>) -> Option<Verdict> {
    if candidate.preview {
        return None;
    }
    if let (Some(src), Some(cand)) = (source.duration_ms, candidate.duration_ms)
        && src >= FULL_TRACK_MIN_MS
        && cand <= PREVIEW_MAX_MS
    {
        return None;
    }
    if let Some(isrc) = &source.isrc
        && candidate
            .isrcs
            .iter()
            .filter_map(|raw| normalize_key(TrackKey::Isrc, raw))
            .any(|cand| cand == *isrc)
    {
        return Some(Verdict {
            method: MatchMethod::Isrc,
            score: 1_000,
        });
    }

    let source_words = folded_words(&source.title);
    if folded_words(candidate.title)
        .iter()
        .any(|word| is_variant(word) && !source_words.contains(word))
    {
        return None;
    }
    let wanted = title_words(&source.title);
    if wanted.is_empty() || title_words(candidate.title) != wanted {
        return None;
    }

    let credited = folded_words(candidate.artist);
    let artist_known = match &source.artist {
        Some(artist) => {
            let needed = folded_words(artist);
            if needed.is_empty() || !needed.iter().all(|word| credited.contains(word)) {
                return None;
            }
            true
        }
        None => false,
    };

    let closeness = match (source.duration_ms, candidate.duration_ms) {
        (Some(src), Some(cand)) => {
            let diff = src.abs_diff(cand);
            let allowed = DURATION_SLACK_MS.max(src.saturating_mul(DURATION_SLACK_PERCENT) / 100);
            if diff > allowed {
                return None;
            }
            200_u32.saturating_sub(u32::try_from(diff / 50).unwrap_or(u32::MAX))
        }
        // Without an artist the duration is the only thing that ties the
        // titles to one recording.
        _ if !artist_known => return None,
        _ => 0,
    };
    Some(Verdict {
        method: MatchMethod::Metadata,
        score: 500_u32.saturating_add(closeness),
    })
}

fn is_variant(word: &str) -> bool {
    VARIANT_WORDS.contains(&word)
}

/// Whitespace-separated words, case and diacritics folded, punctuation gone.
fn folded_words(text: &str) -> Vec<String> {
    text.split(|c: char| c.is_whitespace() || matches!(c, '/' | '&' | ',' | '+'))
        .map(timbre_edge_text::fold)
        .filter(|word| !word.is_empty())
        .collect()
}

/// Words with letters and digits only, kept as written, for search text.
fn plain_words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric() && c != '\'')
        .filter(|word| word.chars().any(char::is_alphanumeric))
        .map(str::to_lowercase)
        .collect()
}

/// The words that identify a title: featured artists and edition notes
/// in brackets or after ` - ` are dropped, everything else is kept.
fn title_words(title: &str) -> Vec<String> {
    folded_words(&strip_features(title))
}

fn strip_features(title: &str) -> String {
    let mut kept = String::with_capacity(title.len());
    let mut group = String::new();
    let mut depth = 0_u32;
    for ch in title.chars() {
        match ch {
            '(' | '[' | '{' => {
                if depth == 0 {
                    group.clear();
                }
                depth = depth.saturating_add(1);
            }
            ')' | ']' | '}' if depth > 0 => {
                depth = depth.saturating_sub(1);
                if depth == 0 && keeps_group(&group) {
                    kept.push(' ');
                    kept.push_str(&group);
                    kept.push(' ');
                }
            }
            _ if depth > 0 => group.push(ch),
            _ => kept.push(ch),
        }
    }
    let mut parts = kept.split(" - ");
    let head = parts.next().unwrap_or_default().to_owned();
    let mut text = parts.fold(head, |mut acc, part| {
        if keeps_group(part) {
            acc.push(' ');
            acc.push_str(part);
        }
        acc
    });
    let words: Vec<&str> = text.split_whitespace().collect();
    if let Some(cut) = words
        .iter()
        .position(|word| FEATURE_WORDS.contains(&timbre_edge_text::fold(word).as_str()))
    {
        text = words
            .iter()
            .take(cut)
            .copied()
            .collect::<Vec<_>>()
            .join(" ");
    }
    text
}

/// A bracketed or dash-separated part stays in the title unless it names
/// featured artists or only an edition of the recording.
fn keeps_group(group: &str) -> bool {
    let words = folded_words(group);
    let Some(first) = words.first() else {
        return false;
    };
    if FEATURE_WORDS.contains(&first.as_str()) {
        return false;
    }
    if words.iter().any(|word| is_variant(word)) {
        return true;
    }
    !words.iter().all(|word| {
        EDITION_WORDS.contains(&word.as_str()) || word.chars().all(|c| c.is_ascii_digit())
    })
}

#[cfg(test)]
#[path = "matching_tests.rs"]
mod tests;
