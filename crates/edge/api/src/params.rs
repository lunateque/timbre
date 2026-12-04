//! Strict query-parameter parsing helpers for `/api/v1`.

use crate::failures::WireError;
use timbre_kernel::http::Request;
use timbre_kernel::{MAX_PAGE_LIMIT, SyncCursor};

/// Maximum byte length accepted for free-text query parameters (e.g. `q`, `genre`).
pub const MAX_QUERY_BYTES: usize = 512;

/// Return the single value for scalar query parameter `key`, allowing
/// identical repeated entries and rejecting conflicting duplicates with
/// `400 api.invalid_param`.
///
/// # Errors
/// Returns `400 api.invalid_param` when `key` appears more than once with
/// differing values.
pub fn unique_query<'a>(req: &'a Request, key: &str) -> Result<Option<&'a str>, WireError> {
    let mut found: Option<&'a str> = None;
    for (name, value) in &req.query {
        if name != key {
            continue;
        }
        match found {
            None => found = Some(value.as_str()),
            Some(prev) if prev == value.as_str() => {}
            Some(_) => {
                return Err(WireError::invalid_param(
                    "Duplicate query parameter with conflicting values.",
                ));
            }
        }
    }
    Ok(found)
}

/// Optional non-empty scalar string parameter.
///
/// # Errors
/// Returns `400 api.invalid_param` when `key` appears with conflicting values.
pub fn opt_str<'a>(req: &'a Request, key: &str) -> Result<Option<&'a str>, WireError> {
    Ok(unique_query(req, key)?.filter(|value| !value.is_empty()))
}

/// Optional bounded string parameter rejecting values over [`MAX_QUERY_BYTES`]
/// or conflicting duplicates.
///
/// # Errors
/// Returns `400 api.invalid_param` when the parameter exceeds [`MAX_QUERY_BYTES`]
/// or appears with conflicting duplicate values.
pub fn bounded_str<'a>(req: &'a Request, key: &str) -> Result<Option<&'a str>, WireError> {
    let Some(val) = unique_query(req, key)? else {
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
/// Returns `400 api.invalid_param` when present with conflicting duplicates,
/// empty, or not a valid `u8`.
pub fn opt_u8(req: &Request, key: &str) -> Result<Option<u8>, WireError> {
    match unique_query(req, key)? {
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
/// Returns `400 api.invalid_param` when present with conflicting duplicates,
/// empty, or not a valid `u32`.
pub fn opt_u32(req: &Request, key: &str) -> Result<Option<u32>, WireError> {
    match unique_query(req, key)? {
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
/// Returns `400 api.invalid_param` when present with conflicting duplicates,
/// empty, or not a valid `u64`.
pub fn opt_u64(req: &Request, key: &str) -> Result<Option<u64>, WireError> {
    match unique_query(req, key)? {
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
/// Returns `400 api.invalid_param` when present with conflicting duplicates,
/// empty, or not a valid `usize`.
pub fn opt_usize(req: &Request, key: &str) -> Result<Option<usize>, WireError> {
    match unique_query(req, key)? {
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
/// Returns `400 api.invalid_param` when present with conflicting duplicates or
/// any value other than `true` or `false`.
pub fn opt_bool(req: &Request, key: &str) -> Result<Option<bool>, WireError> {
    match unique_query(req, key)? {
        Some("true") => Ok(Some(true)),
        Some("false") => Ok(Some(false)),
        Some(_) => Err(WireError::invalid_param(
            "Boolean query parameter must be `true` or `false`.",
        )),
        None => Ok(None),
    }
}

/// Parse an optional [`SyncCursor`] query parameter.
///
/// # Errors
/// Returns `400 api.invalid_param` on conflicting duplicate values or invalid
/// sync cursor syntax.
pub fn opt_sync_cursor(req: &Request, key: &str) -> Result<Option<SyncCursor>, WireError> {
    match unique_query(req, key)? {
        Some(raw) => SyncCursor::parse(raw)
            .map(Some)
            .ok_or_else(|| WireError::invalid_param("Invalid sync cursor query parameter.")),
        None => Ok(None),
    }
}

/// Parse `(offset, limit)` pagination parameters, accepting either `offset` or
/// `cursor` (matching `PageWire.next_cursor`) and rejecting both simultaneously,
/// conflicting duplicate values, or `limit > MAX_PAGE_LIMIT`.
///
/// # Errors
/// Returns `400 api.invalid_param` on malformed numbers, conflicting duplicates,
/// simultaneous `cursor` and `offset`, or oversize `limit`.
pub fn page_params(req: &Request, default_limit: usize) -> Result<(usize, usize), WireError> {
    let offset_param = opt_usize(req, "offset")?;
    let cursor_param = match unique_query(req, "cursor")? {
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
            opt_sync_cursor(&r, "catalog_since")
                .expect_err("empty cursor")
                .code(),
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
    fn duplicate_query_params_reject_conflicting_values_and_allow_identical() {
        let identical = req_with_query(&[
            ("limit", "10"),
            ("limit", "10"),
            ("starred", "true"),
            ("starred", "true"),
            ("sort", "name"),
            ("sort", "name"),
            ("catalog_since", "b:2:5"),
            ("catalog_since", "b:2:5"),
        ]);
        assert_eq!(
            page_params(&identical, 50).expect("identical limit"),
            (0, 10)
        );
        assert_eq!(
            opt_bool(&identical, "starred").expect("identical bool"),
            Some(true)
        );
        assert_eq!(
            opt_str(&identical, "sort").expect("identical str"),
            Some("name")
        );
        assert_eq!(
            opt_sync_cursor(&identical, "catalog_since").expect("identical cursor"),
            Some(SyncCursor::Bootstrap {
                after_seq: 2,
                snapshot_seq: 5,
            })
        );

        let conflicting = req_with_query(&[
            ("limit", "1"),
            ("limit", "999"),
            ("starred", "true"),
            ("starred", "bad"),
            ("sort", "name"),
            ("sort", "year"),
            ("catalog_since", "0"),
            ("catalog_since", "5"),
        ]);
        assert_eq!(
            page_params(&conflicting, 50)
                .expect_err("conflicting limit")
                .code(),
            INVALID_PARAM
        );
        assert_eq!(
            opt_bool(&conflicting, "starred")
                .expect_err("conflicting bool")
                .code(),
            INVALID_PARAM
        );
        assert_eq!(
            opt_str(&conflicting, "sort")
                .expect_err("conflicting str")
                .code(),
            INVALID_PARAM
        );
        assert_eq!(
            opt_sync_cursor(&conflicting, "catalog_since")
                .expect_err("conflicting cursor")
                .code(),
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
