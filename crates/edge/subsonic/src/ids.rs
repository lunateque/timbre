//! Type-prefixed opaque wire identifiers for OpenSubsonic entities.
//!
//! Kernel catalog tables maintain independent numeric sequences for tracks,
//! albums, artists, and folders. Prefixing wire IDs (`tr-`, `al-`, `ar-`,
//! `fd-`) eliminates cross-entity collisions on single-`id` endpoints such as
//! `setRating` and raw-ID `getCoverArt`.

/// A decoded OpenSubsonic entity identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EntityRef<'a> {
    /// Catalog track id.
    Track(&'a str),
    /// Catalog album id.
    Album(&'a str),
    /// Catalog artist id.
    Artist(&'a str),
}

/// Encode a raw catalog track id for wire output.
#[must_use]
pub fn track(raw: &str) -> String {
    format!("tr-{raw}")
}

/// Encode a raw catalog album id for wire output.
#[must_use]
pub fn album(raw: &str) -> String {
    format!("al-{raw}")
}

/// Encode a raw catalog artist id for wire output.
#[must_use]
pub fn artist(raw: &str) -> String {
    format!("ar-{raw}")
}

/// Encode a raw folder id for wire output.
#[must_use]
pub fn folder(raw: &str) -> String {
    format!("fd-{raw}")
}

/// Decode a wire track id (`tr-<raw>`).
#[must_use]
pub fn parse_track(wire: &str) -> Option<&str> {
    wire.strip_prefix("tr-").filter(|id| !id.is_empty())
}

/// Decode a wire album id (`al-<raw>`).
#[must_use]
pub fn parse_album(wire: &str) -> Option<&str> {
    wire.strip_prefix("al-").filter(|id| !id.is_empty())
}

/// Decode a wire artist id (`ar-<raw>`).
#[must_use]
pub fn parse_artist(wire: &str) -> Option<&str> {
    wire.strip_prefix("ar-").filter(|id| !id.is_empty())
}

/// Decode a wire folder id (`fd-<raw>`).
#[must_use]
pub fn parse_folder(wire: &str) -> Option<&str> {
    wire.strip_prefix("fd-").filter(|id| !id.is_empty())
}

/// Decode a wire entity id (`tr-`, `al-`, or `ar-`).
#[must_use]
pub fn parse_entity(wire: &str) -> Option<EntityRef<'_>> {
    if let Some(id) = parse_track(wire) {
        Some(EntityRef::Track(id))
    } else if let Some(id) = parse_album(wire) {
        Some(EntityRef::Album(id))
    } else {
        parse_artist(wire).map(EntityRef::Artist)
    }
}

/// Whether `wire` has the canonical artwork id shape `al-<id>-<32-lower-hex>`.
#[must_use]
pub fn is_art_id(wire: &str) -> bool {
    let Some(rest) = wire.strip_prefix("al-") else {
        return false;
    };
    let Some((id, hash)) = rest.rsplit_once('-') else {
        return false;
    };
    !id.is_empty()
        && hash.len() == 32
        && hash
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}
