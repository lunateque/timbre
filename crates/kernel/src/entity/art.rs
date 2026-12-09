//! Parsed artwork identifiers separating local library art from opaque
//! server-hashed remote artwork (`pa~<32-hex>`).

use super::{MAX_WIRE_ID_BYTES, has_forbidden_wire_char};
use std::fmt;

/// Reserved remote-artwork prefix on the wire (`pa~<32-hex>`).
pub const REMOTE_ART_PREFIX: &str = "pa";

/// Returned when an artwork identifier is empty, malformed, or carries an
/// unrecognized remote prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidArtId {
    /// Artwork identifier was empty, too long, or contained forbidden characters.
    Malformed,
    /// Remote artwork hash was not 32 lowercase ASCII hex digits.
    InvalidRemoteHash,
    /// Identifier contained `~` with a prefix other than `pa`.
    UnknownPrefix,
}

impl fmt::Display for InvalidArtId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed => f.write_str("malformed artwork identifier"),
            Self::InvalidRemoteHash => f.write_str("invalid remote artwork hash"),
            Self::UnknownPrefix => f.write_str("unknown artwork prefix"),
        }
    }
}

impl std::error::Error for InvalidArtId {}

/// 32-character lowercase hex digest (`xxh3-128`) identifying one cached remote
/// artwork entry (`pa~<hash>`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ArtHash(String);

impl ArtHash {
    /// Parse a 32-character lowercase ASCII hexadecimal digest.
    ///
    /// # Errors
    /// Returns [`InvalidArtId::InvalidRemoteHash`] if `raw` is not 32 lowercase
    /// hex characters.
    pub fn parse(raw: &str) -> Result<Self, InvalidArtId> {
        if raw.len() != 32
            || !raw
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(InvalidArtId::InvalidRemoteHash);
        }
        Ok(Self(raw.to_owned()))
    }

    /// Format a 128-bit digest as a canonical lowercase [`ArtHash`].
    pub fn from_u128(digest: u128) -> Self {
        Self(format!("{digest:032x}"))
    }

    /// Borrow the 32-character lowercase hex digest.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Display for ArtHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Parsed artwork identifier routed once at the HTTP boundary between local
/// [`Artwork`](crate::artwork::Artwork) and async
/// [`RemoteArtwork`](crate::providers::RemoteArtwork).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum ArtId {
    /// Local library artwork id (for example `al-6528-...`).
    Local(String),
    /// Remote provider artwork identified by `pa~<32-hex>`.
    Remote(ArtHash),
}

impl ArtId {
    /// Parse a wire artwork identifier.
    ///
    /// # Errors
    /// Returns [`InvalidArtId`] when the string is malformed, uses an unknown
    /// `~` prefix, or has an invalid remote digest.
    pub fn parse(raw: &str) -> Result<Self, InvalidArtId> {
        if raw.is_empty()
            || raw == "."
            || raw == ".."
            || raw.len() > MAX_WIRE_ID_BYTES
            || has_forbidden_wire_char(raw)
        {
            return Err(InvalidArtId::Malformed);
        }
        if let Some((prefix, rest)) = raw.split_once('~') {
            if prefix != REMOTE_ART_PREFIX {
                return Err(InvalidArtId::UnknownPrefix);
            }
            return Ok(Self::Remote(ArtHash::parse(rest)?));
        }
        Ok(Self::Local(raw.to_owned()))
    }

    /// Encode into its canonical wire representation.
    pub fn encode(&self) -> String {
        match self {
            Self::Local(id) => id.clone(),
            Self::Remote(hash) => format!("{REMOTE_ART_PREFIX}~{hash}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn art_id_routes_pa_prefix_and_rejects_spoofed_prefixes() {
        let local = ArtId::parse("al-6528-a0ddf8da").expect("local art");
        assert_eq!(local, ArtId::Local("al-6528-a0ddf8da".to_owned()));
        assert_eq!(local.encode(), "al-6528-a0ddf8da");

        let hash = ArtHash::from_u128(0x0123_4567_89ab_cdef_fedc_ba98_7654_3210);
        let wire = ArtId::Remote(hash.clone()).encode();
        assert_eq!(wire, "pa~0123456789abcdeffedcba9876543210");
        assert_eq!(ArtId::parse(&wire), Ok(ArtId::Remote(hash)));

        assert_eq!(
            ArtId::parse("sc~deadbeef"),
            Err(InvalidArtId::UnknownPrefix)
        );
        assert_eq!(
            ArtId::parse("pa~https://evil.test/x.jpg"),
            Err(InvalidArtId::InvalidRemoteHash)
        );
        assert_eq!(
            ArtId::parse("pa~0123456789ABCDEFFEDCBA9876543210"),
            Err(InvalidArtId::InvalidRemoteHash)
        );
    }
}
