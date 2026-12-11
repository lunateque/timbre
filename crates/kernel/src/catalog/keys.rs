//! Strong recording keys used to link local files to canonical entities.

/// A strong identifier carried in track tags.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TrackKey {
    /// International Standard Recording Code.
    Isrc,
    /// `MusicBrainz` recording id.
    RecordingMbid,
}

/// One local track carrying a requested strong key value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyedTrack {
    /// The normalized key value that matched (see [`normalize_key`]).
    pub value: String,
    /// Opaque catalog track id.
    pub track_id: String,
}

/// Normalize a strong key for comparison: ISRCs keep only ASCII
/// alphanumerics, uppercased (`us-abc-26-00001` and `USABC2600001` match);
/// MBIDs are trimmed and lowercased. Returns `None` for an empty result.
pub fn normalize_key(key: TrackKey, raw: &str) -> Option<String> {
    let value: String = match key {
        TrackKey::Isrc => raw
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .map(|c| c.to_ascii_uppercase())
            .collect(),
        TrackKey::RecordingMbid => raw.trim().to_ascii_lowercase(),
    };
    (!value.is_empty()).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn isrc_spellings_with_separators_normalize_to_one_key() {
        assert_eq!(
            normalize_key(TrackKey::Isrc, " us-fxt-26-00001 ").as_deref(),
            Some("USFXT2600001")
        );
        assert_eq!(
            normalize_key(TrackKey::RecordingMbid, " AB12-CD ").as_deref(),
            Some("ab12-cd")
        );
        assert_eq!(normalize_key(TrackKey::Isrc, " - "), None);
    }
}
