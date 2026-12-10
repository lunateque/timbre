//! Plugin-supplied request header filtering and size capping.

use crate::failures::FetchFailure;
use http::header::{HeaderName, HeaderValue};
use timbre_kernel::Fallible;

/// Maximum combined byte length of all plugin-supplied request headers (8 KiB).
pub const MAX_PLUGIN_HEADER_BYTES: usize = 8 * 1024;

/// Exact header names plugins are never permitted to override.
const FORBIDDEN_HEADERS: &[&str] = &[
    "host",
    "connection",
    "keep-alive",
    "transfer-encoding",
    "content-length",
    "te",
    "trailer",
    "upgrade",
    "accept-encoding",
];

/// Returns `true` when `name` is a forbidden hop-by-hop, framing, host or
/// `proxy-*` header name.
pub fn is_forbidden_header_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("proxy-") || FORBIDDEN_HEADERS.contains(&lower.as_str())
}

/// Validate plugin-supplied headers against forbidden names, CR/LF injection,
/// HTTP wire syntax, and the 8 KiB total byte cap.
pub(crate) fn validate_plugin_headers(
    raw: &[(String, String)],
) -> Fallible<Vec<(HeaderName, HeaderValue)>> {
    let mut total_bytes: usize = 0;
    let mut validated = Vec::with_capacity(raw.len());

    for (name, value) in raw {
        if name.is_empty() {
            return Err(invalid_header("plugin header name is empty"));
        }
        if contains_crlf_or_nul(name) || contains_crlf_or_nul(value) {
            return Err(invalid_header("plugin header contains CR, LF or NUL"));
        }
        if is_forbidden_header_name(name) {
            return Err(invalid_header(format!(
                "plugin header `{}` is forbidden",
                name.to_ascii_lowercase()
            )));
        }

        total_bytes = total_bytes
            .saturating_add(name.len())
            .saturating_add(value.len());
        if total_bytes > MAX_PLUGIN_HEADER_BYTES {
            return Err(invalid_header(format!(
                "plugin headers exceed {MAX_PLUGIN_HEADER_BYTES} bytes"
            )));
        }

        let header_name = HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| invalid_header("plugin header name is not a valid HTTP token"))?;
        let header_value = HeaderValue::from_str(value)
            .map_err(|_| invalid_header("plugin header value contains invalid HTTP bytes"))?;
        validated.push((header_name, header_value));
    }

    Ok(validated)
}

fn contains_crlf_or_nul(text: &str) -> bool {
    text.bytes().any(|b| matches!(b, b'\r' | b'\n' | b'\0'))
}

fn invalid_header(reason: impl Into<String>) -> Box<dyn timbre_kernel::Failure> {
    FetchFailure::InvalidHeader {
        reason: reason.into(),
    }
    .boxed()
}
