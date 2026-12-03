//! Strict, bounded query parameter parsers for Subsonic handlers.

use timbre_kernel::MAX_PAGE_LIMIT;
use timbre_kernel::http::Request;

/// Hard ceiling on offset-based pagination so hostile offsets cannot force
/// excessive cursor walks.
pub const MAX_OFFSET: usize = 100_000;
/// Maximum byte length accepted for search/filter text queries (`query`,
/// `artist`, `title`, `genre`) so huge form POST payloads cannot amplify FTS5.
pub const MAX_QUERY_BYTES: usize = 256;

/// Error returned when a query parameter is present but malformed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct InvalidParam;

/// Return the first non-empty value of `key`, or `None`.
#[must_use]
pub fn required_str<'a>(request: &'a Request, key: &str) -> Option<&'a str> {
    opt_str(request, key)
}

/// Return the first value of `key` if present and non-empty.
#[must_use]
pub fn opt_str<'a>(request: &'a Request, key: &str) -> Option<&'a str> {
    request.query_first(key).filter(|value| !value.is_empty())
}

/// Return an optional search/filter string, rejecting values above [`MAX_QUERY_BYTES`].
///
/// # Errors
/// Returns [`InvalidParam`] when the value exceeds [`MAX_QUERY_BYTES`].
pub fn bounded_query<'a>(request: &'a Request, key: &str) -> Result<Option<&'a str>, InvalidParam> {
    match request.query_first(key) {
        None => Ok(None),
        Some(v) if v.len() > MAX_QUERY_BYTES => Err(InvalidParam),
        Some(v) => Ok(Some(v)),
    }
}

/// Parse an optional `bool` query parameter (`true`/`false`/`1`/`0`, ASCII
/// case-insensitive). Returns `Err(InvalidParam)` only if present and malformed.
///
/// # Errors
/// Returns [`InvalidParam`] when the value is not a recognized boolean token.
pub fn opt_bool(request: &Request, key: &str) -> Result<Option<bool>, InvalidParam> {
    let Some(raw) = opt_str(request, key) else {
        return Ok(None);
    };
    parse_bool(raw).map(Some)
}

/// Parse a Subsonic boolean token.
///
/// # Errors
/// Returns [`InvalidParam`] when `raw` is not `true`, `false`, `1`, or `0`.
pub fn parse_bool(raw: &str) -> Result<bool, InvalidParam> {
    if raw.eq_ignore_ascii_case("true") || raw == "1" {
        Ok(true)
    } else if raw.eq_ignore_ascii_case("false") || raw == "0" {
        Ok(false)
    } else {
        Err(InvalidParam)
    }
}

/// Parse an optional `u32` query parameter.
///
/// # Errors
/// Returns [`InvalidParam`] when present and not a valid `u32`.
pub fn opt_u32(request: &Request, key: &str) -> Result<Option<u32>, InvalidParam> {
    let Some(raw) = opt_str(request, key) else {
        return Ok(None);
    };
    raw.parse::<u32>().map(Some).map_err(|_| InvalidParam)
}

/// Parse an optional `u64` query parameter.
///
/// # Errors
/// Returns [`InvalidParam`] when present and not a valid `u64`.
pub fn opt_u64(request: &Request, key: &str) -> Result<Option<u64>, InvalidParam> {
    let Some(raw) = opt_str(request, key) else {
        return Ok(None);
    };
    raw.parse::<u64>().map(Some).map_err(|_| InvalidParam)
}

/// Parse an optional `usize` query parameter.
///
/// # Errors
/// Returns [`InvalidParam`] when present and not a valid `usize`.
pub fn opt_usize(request: &Request, key: &str) -> Result<Option<usize>, InvalidParam> {
    let Some(raw) = opt_str(request, key) else {
        return Ok(None);
    };
    raw.parse::<usize>().map(Some).map_err(|_| InvalidParam)
}

/// Parse an optional page size (`size` or `count`), defaulting to `default`
/// and clamping to `MAX_PAGE_LIMIT` (500).
///
/// # Errors
/// Returns [`InvalidParam`] when present and not a valid integer.
pub fn clamped_size(request: &Request, key: &str, default: usize) -> Result<usize, InvalidParam> {
    let parsed = opt_usize(request, key)?.unwrap_or(default);
    Ok(parsed.min(MAX_PAGE_LIMIT))
}

/// Parse an optional pagination `offset`, clamping to [`MAX_OFFSET`].
///
/// # Errors
/// Returns [`InvalidParam`] when present and not a valid integer.
pub fn bounded_offset(request: &Request, key: &str) -> Result<usize, InvalidParam> {
    let parsed = opt_usize(request, key)?.unwrap_or(0);
    Ok(parsed.min(MAX_OFFSET))
}

/// Parse repeated `usize` values (for example `songIndexToRemove`).
///
/// # Errors
/// Returns [`InvalidParam`] if any occurrence is not a valid `usize`.
pub fn all_usize(request: &Request, key: &str) -> Result<Vec<usize>, InvalidParam> {
    let mut out = Vec::new();
    for raw in request.query_all(key) {
        if raw.is_empty() {
            continue;
        }
        out.push(raw.parse::<usize>().map_err(|_| InvalidParam)?);
    }
    Ok(out)
}
