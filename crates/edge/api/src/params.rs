//! Strict query-parameter parsing helpers for `/api/v1`.

use crate::failures::WireError;
use timbre_kernel::MAX_PAGE_LIMIT;
use timbre_kernel::http::Request;

/// Maximum byte length accepted for free-text query parameters (e.g. `q`, `genre`).
pub const MAX_QUERY_BYTES: usize = 512;

/// First non-empty value for query parameter `key`.
#[must_use]
pub fn opt_str<'a>(req: &'a Request, key: &str) -> Option<&'a str> {
    req.query_first(key).filter(|value| !value.is_empty())
}

/// Optional bounded string parameter rejecting values over [`MAX_QUERY_BYTES`].
///
/// # Errors
/// Returns `400 api.invalid_param` when the parameter exceeds [`MAX_QUERY_BYTES`].
pub fn bounded_str<'a>(req: &'a Request, key: &str) -> Result<Option<&'a str>, WireError> {
    let Some(val) = req.query_first(key) else {
        return Ok(None);
    };
    if val.len() > MAX_QUERY_BYTES {
        return Err(WireError::invalid_param(
            "Query parameter exceeds maximum length.",
        ));
    }
    Ok(Some(val))
}

/// Parse an optional `u8` query parameter.
///
/// # Errors
/// Returns `400 api.invalid_param` when present but empty or not a valid `u8`.
pub fn opt_u8(req: &Request, key: &str) -> Result<Option<u8>, WireError> {
    match req.query_first(key) {
        Some(raw) => raw
            .parse::<u8>()
            .map(Some)
            .map_err(|_| WireError::invalid_param("Invalid integer query parameter.")),
        None => Ok(None),
    }
}

/// Parse an optional `u32` query parameter.
///
/// # Errors
/// Returns `400 api.invalid_param` when present but empty or not a valid `u32`.
pub fn opt_u32(req: &Request, key: &str) -> Result<Option<u32>, WireError> {
    match req.query_first(key) {
        Some(raw) => raw
            .parse::<u32>()
            .map(Some)
            .map_err(|_| WireError::invalid_param("Invalid integer query parameter.")),
        None => Ok(None),
    }
}

/// Parse an optional `u64` query parameter.
///
/// # Errors
/// Returns `400 api.invalid_param` when present but empty or not a valid `u64`.
pub fn opt_u64(req: &Request, key: &str) -> Result<Option<u64>, WireError> {
    match req.query_first(key) {
        Some(raw) => raw
            .parse::<u64>()
            .map(Some)
            .map_err(|_| WireError::invalid_param("Invalid integer query parameter.")),
        None => Ok(None),
    }
}

/// Parse an optional `usize` query parameter.
///
/// # Errors
/// Returns `400 api.invalid_param` when present but empty or not a valid `usize`.
pub fn opt_usize(req: &Request, key: &str) -> Result<Option<usize>, WireError> {
    match req.query_first(key) {
        Some(raw) => raw
            .parse::<usize>()
            .map(Some)
            .map_err(|_| WireError::invalid_param("Invalid integer query parameter.")),
        None => Ok(None),
    }
}

/// Parse an optional strict boolean query parameter (`true` or `false`).
///
/// # Errors
/// Returns `400 api.invalid_param` when present with any other value (including empty).
pub fn opt_bool(req: &Request, key: &str) -> Result<Option<bool>, WireError> {
    match req.query_first(key) {
        Some("true") => Ok(Some(true)),
        Some("false") => Ok(Some(false)),
        Some(_) => Err(WireError::invalid_param(
            "Boolean query parameter must be `true` or `false`.",
        )),
        None => Ok(None),
    }
}

/// Parse `(offset, limit)` pagination parameters, accepting either `offset` or
/// `cursor` (matching `PageWire.next_cursor`) and rejecting both simultaneously
/// or `limit > MAX_PAGE_LIMIT`.
///
/// # Errors
/// Returns `400 api.invalid_param` on malformed numbers, simultaneous `cursor`
/// and `offset`, or oversize `limit`.
pub fn page_params(req: &Request, default_limit: usize) -> Result<(usize, usize), WireError> {
    let offset_param = opt_usize(req, "offset")?;
    let cursor_param = match req.query_first("cursor") {
        Some(raw) => {
            let parsed = raw
                .parse::<u64>()
                .ok()
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(|| WireError::invalid_param("Invalid `cursor` query parameter."))?;
            Some(parsed)
        }
        None => None,
    };
    if offset_param.is_some() && cursor_param.is_some() {
        return Err(WireError::invalid_param(
            "Query parameters `offset` and `cursor` cannot be combined.",
        ));
    }
    let offset = cursor_param.or(offset_param).unwrap_or(0);
    let limit = opt_usize(req, "limit")?.unwrap_or(default_limit);
    if limit > MAX_PAGE_LIMIT {
        return Err(WireError::invalid_param(
            "Query parameter `limit` exceeds maximum page size.",
        ));
    }
    Ok((offset, limit))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::failures::INVALID_PARAM;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use timbre_kernel::Failure;
    use timbre_kernel::http::{Body, Method};

    fn req_with_query(pairs: &[(&str, &str)]) -> Request {
        Request {
            method: Method::Get,
            path: "/api/v1/albums".to_owned(),
            param: None,
            params: Vec::new(),
            query: pairs
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            headers: Vec::new(),
            peer: SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 1),
            client: IpAddr::V4(Ipv4Addr::LOCALHOST),
            from_trusted_proxy: false,
            body: Body::Empty,
        }
    }

    #[test]
    fn empty_numeric_and_bool_query_values_fail_with_invalid_param() {
        let r = req_with_query(&[
            ("u8", ""),
            ("u32", ""),
            ("catalog_since", ""),
            ("limit", ""),
            ("starred", ""),
        ]);
        assert_eq!(
            opt_u8(&r, "u8").expect_err("empty u8").code(),
            INVALID_PARAM
        );
        assert_eq!(
            opt_u32(&r, "u32").expect_err("empty u32").code(),
            INVALID_PARAM
        );
        assert_eq!(
            opt_u64(&r, "catalog_since").expect_err("empty u64").code(),
            INVALID_PARAM
        );
        assert_eq!(
            opt_usize(&r, "limit").expect_err("empty usize").code(),
            INVALID_PARAM
        );
        assert_eq!(
            opt_bool(&r, "starred").expect_err("empty bool").code(),
            INVALID_PARAM
        );
    }

    #[test]
    fn page_params_accepts_cursor_or_offset_and_rejects_both_together() {
        let by_cursor = req_with_query(&[("cursor", "25"), ("limit", "10")]);
        assert_eq!(page_params(&by_cursor, 50).expect("cursor page"), (25, 10));

        let by_offset = req_with_query(&[("offset", "40")]);
        assert_eq!(page_params(&by_offset, 50).expect("offset page"), (40, 50));

        let both = req_with_query(&[("cursor", "10"), ("offset", "10")]);
        assert_eq!(
            page_params(&both, 50)
                .expect_err("cursor + offset conflict")
                .code(),
            INVALID_PARAM
        );

        let empty_cursor = req_with_query(&[("cursor", "")]);
        assert_eq!(
            page_params(&empty_cursor, 50)
                .expect_err("empty cursor")
                .code(),
            INVALID_PARAM
        );

        let bad_cursor = req_with_query(&[("cursor", "not-a-number")]);
        assert_eq!(
            page_params(&bad_cursor, 50)
                .expect_err("non-numeric cursor")
                .code(),
            INVALID_PARAM
        );
    }
}
