//! Typed entity identity, provider identifiers, and opaque artwork references.
//!
//! Internally the server always carries structured [`EntityRef`] and [`ArtId`]
//! values rather than raw strings. On the wire, local library entities remain
//! unprefixed for full compatibility with existing clients and OpenSubsonic,
//! while remote entities encode as `<provider>~<native>` (`~` is RFC 3986
//! unreserved and legal in Windows, macOS, and Linux file names).

mod art;
mod delivery;
mod meta;
mod model;
#[cfg(test)]
mod tests;

pub use art::*;
pub use delivery::*;
pub use meta::*;
pub use model::*;

use std::fmt;

/// Maximum UTF-8 byte length of a native entity identifier.
pub const MAX_NATIVE_ID_BYTES: usize = 128;

/// Maximum UTF-8 byte length of a provider identifier.
pub const MAX_PROVIDER_ID_BYTES: usize = 16;

/// Maximum UTF-8 byte length of a wire entity identifier.
pub const MAX_WIRE_ID_BYTES: usize = 256;

/// Provider identifiers reserved by the kernel and tooling.
const RESERVED_PROVIDER_IDS: &[&str] = &["local", REMOTE_ART_PREFIX, "kernel", "timbre", "xtask"];

/// Returned when a provider identifier, native identifier, or wire entity ref
/// violates kernel validation rules.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InvalidEntityRef {
    /// Wire string was empty, `.`, `..`, or longer than [`MAX_WIRE_ID_BYTES`].
    MalformedWire,
    /// Provider prefix was empty, too long, contained forbidden characters, or
    /// used a reserved name such as `pa` or `local`.
    InvalidProvider,
    /// Native id segment was empty, too long, or contained forbidden characters.
    InvalidNative,
}

impl fmt::Display for InvalidEntityRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedWire => f.write_str("malformed entity reference"),
            Self::InvalidProvider => f.write_str("invalid provider identifier"),
            Self::InvalidNative => f.write_str("invalid native entity identifier"),
        }
    }
}

impl std::error::Error for InvalidEntityRef {}

/// Validated lowercase identifier of an external music provider (for example
/// `alpha`, `beta`, `fixture`).
///
/// Format: `[a-z][a-z0-9_]{0,15}`, excluding reserved identifiers (`local`,
/// `pa`, `kernel`, `timbre`, `xtask`).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ProviderId(String);

impl ProviderId {
    /// Parse and validate a remote provider identifier.
    ///
    /// # Errors
    /// Returns [`InvalidEntityRef::InvalidProvider`] when `raw` violates the
    /// length, character, or reserved-name rules.
    pub fn parse(raw: &str) -> Result<Self, InvalidEntityRef> {
        if !is_valid_provider_id(raw) {
            return Err(InvalidEntityRef::InvalidProvider);
        }
        Ok(Self(raw.to_owned()))
    }

    /// Borrow the canonical lowercase provider id.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Check whether `raw` is a legal non-reserved external provider id.
pub fn is_valid_provider_id(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    let Some(&first) = bytes.first() else {
        return false;
    };
    if bytes.len() > MAX_PROVIDER_ID_BYTES || !first.is_ascii_lowercase() {
        return false;
    }
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'_')
    {
        return false;
    }
    !RESERVED_PROVIDER_IDS.contains(&raw)
}

/// Whether an entity originates from the local scanned library or an external
/// music provider.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EntitySource {
    /// Scanned local filesystem catalog (`library`).
    Local,
    /// External provider identified by a validated [`ProviderId`].
    Remote(ProviderId),
}

impl EntitySource {
    /// Canonical source label (`"local"` or the provider id).
    pub fn as_str(&self) -> &str {
        match self {
            Self::Local => "local",
            Self::Remote(id) => id.as_str(),
        }
    }

    /// Returns `true` when this source is the local scanned library.
    pub const fn is_local(&self) -> bool {
        matches!(self, Self::Local)
    }

    /// Borrow the external [`ProviderId`], or `None` for the local library.
    pub fn provider(&self) -> Option<&ProviderId> {
        match self {
            Self::Local => None,
            Self::Remote(id) => Some(id),
        }
    }
}

/// Kind of catalog entity referenced by an [`EntityRef`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum EntityKind {
    /// Audio track.
    Track,
    /// Album or release.
    Album,
    /// Credited artist.
    Artist,
    /// User or provider playlist / collection.
    Playlist,
}

impl EntityKind {
    /// Stable integer code stored in SQLite tables.
    pub const fn code(self) -> i64 {
        match self {
            Self::Track => 1,
            Self::Album => 2,
            Self::Artist => 3,
            Self::Playlist => 4,
        }
    }

    /// Decode a SQLite entity kind code.
    pub const fn from_code(code: i64) -> Option<Self> {
        match code {
            1 => Some(Self::Track),
            2 => Some(Self::Album),
            3 => Some(Self::Artist),
            4 => Some(Self::Playlist),
            _ => None,
        }
    }

    /// Lowercase wire label.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Track => "track",
            Self::Album => "album",
            Self::Artist => "artist",
            Self::Playlist => "playlist",
        }
    }

    /// Decode a lowercase wire label.
    pub fn from_label(raw: &str) -> Option<Self> {
        [Self::Track, Self::Album, Self::Artist, Self::Playlist]
            .into_iter()
            .find(|k| k.as_str() == raw)
    }
}

/// Provider-local opaque identifier validated against length and character rules.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NativeId(String);

impl NativeId {
    /// Validate a remote native identifier (`[A-Za-z0-9._-]{1,128}`, excluding
    /// `.` and `..`). Plugins with arbitrary native keys encode them as
    /// `b64.<base64url>` before returning them.
    ///
    /// # Errors
    /// Returns [`InvalidEntityRef::InvalidNative`] when validation fails.
    pub fn parse_remote(raw: &str) -> Result<Self, InvalidEntityRef> {
        if raw.is_empty()
            || raw == "."
            || raw == ".."
            || raw.len() > MAX_NATIVE_ID_BYTES
            || !raw
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
        {
            return Err(InvalidEntityRef::InvalidNative);
        }
        Ok(Self(raw.to_owned()))
    }

    /// Validate a local catalog identifier (non-empty, `<= 128` bytes, no `~`,
    /// whitespace, control, or Unicode format characters).
    ///
    /// # Errors
    /// Returns [`InvalidEntityRef::InvalidNative`] when validation fails.
    pub fn parse_local(raw: &str) -> Result<Self, InvalidEntityRef> {
        if raw.is_empty()
            || raw == "."
            || raw == ".."
            || raw.len() > MAX_NATIVE_ID_BYTES
            || raw.contains('~')
            || has_forbidden_wire_char(raw)
        {
            return Err(InvalidEntityRef::InvalidNative);
        }
        Ok(Self(raw.to_owned()))
    }

    /// Borrow the underlying native identifier string.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl fmt::Display for NativeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Structured reference to a local or external catalog entity.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct EntityRef {
    /// Owning source (local library or remote provider).
    pub source: EntitySource,
    /// Kind of entity addressed by `native`.
    pub kind: EntityKind,
    /// Source-local opaque identifier.
    pub native: NativeId,
}

impl EntityRef {
    /// Construct a validated local entity reference.
    ///
    /// # Errors
    /// Returns [`InvalidEntityRef::InvalidNative`] if `native` is malformed.
    pub fn local(kind: EntityKind, native: &str) -> Result<Self, InvalidEntityRef> {
        Ok(Self {
            source: EntitySource::Local,
            kind,
            native: NativeId::parse_local(native)?,
        })
    }

    /// Construct a validated remote entity reference.
    ///
    /// # Errors
    /// Returns an error if `provider` or `native` is invalid.
    pub fn remote(
        provider: ProviderId,
        kind: EntityKind,
        native: &str,
    ) -> Result<Self, InvalidEntityRef> {
        Ok(Self {
            source: EntitySource::Remote(provider),
            kind,
            native: NativeId::parse_remote(native)?,
        })
    }

    /// Parse a wire identifier (`<local_id>` or `<provider>~<native>`).
    ///
    /// # Errors
    /// Returns [`InvalidEntityRef`] if the wire string is malformed or carries
    /// an invalid provider or native segment.
    pub fn parse_wire(kind: EntityKind, raw: &str) -> Result<Self, InvalidEntityRef> {
        if raw.is_empty()
            || raw == "."
            || raw == ".."
            || raw.len() > MAX_WIRE_ID_BYTES
            || has_forbidden_wire_char(raw)
        {
            return Err(InvalidEntityRef::MalformedWire);
        }
        if let Some((prefix, native)) = raw.split_once('~') {
            let provider = ProviderId::parse(prefix)?;
            let native = NativeId::parse_remote(native)?;
            Ok(Self {
                source: EntitySource::Remote(provider),
                kind,
                native,
            })
        } else {
            Self::local(kind, raw)
        }
    }

    /// Encode this reference into its canonical wire string.
    pub fn encode_wire(&self) -> String {
        match &self.source {
            EntitySource::Local => self.native.as_str().to_owned(),
            EntitySource::Remote(provider) => format!("{provider}~{}", self.native),
        }
    }

    /// Returns `true` when this reference targets the local library.
    pub const fn is_local(&self) -> bool {
        self.source.is_local()
    }
}

pub(super) fn has_forbidden_wire_char(raw: &str) -> bool {
    raw.chars().any(|ch| {
        ch.is_whitespace()
            || ch.is_control()
            || matches!(
                ch,
                '\u{ad}'
                    | '\u{600}'..='\u{605}'
                    | '\u{61c}'
                    | '\u{6dd}'
                    | '\u{70f}'
                    | '\u{890}'..='\u{891}'
                    | '\u{8e2}'
                    | '\u{180e}'
                    | '\u{200b}'..='\u{200f}'
                    | '\u{2028}'..='\u{202e}'
                    | '\u{2060}'..='\u{2064}'
                    | '\u{2066}'..='\u{206f}'
                    | '\u{feff}'
                    | '\u{fff9}'..='\u{fffb}'
            )
    })
}
