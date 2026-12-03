//! Delegating entry points for `fuzz/` targets.

use crate::cond::{if_none_match, if_range_allows_partial};
use crate::date::{format_unix_secs, parse_http_date};
use crate::disposition::format_attachment;
use crate::range::{RangeResult, parse_range_header};
use timbre_kernel::media::AssetValidator;

/// Drive the real `Range` parser.
#[must_use]
pub fn parse_range(raw: &[u8], total_size: u64) -> RangeResult {
    parse_range_header(raw, total_size)
}

/// Drive the real HTTP-date parser.
#[must_use]
pub fn parse_date(raw: &[u8]) -> Option<u64> {
    parse_http_date(raw)
}

/// Drive the real IMF-fixdate formatter.
#[must_use]
pub fn format_date(secs: u64) -> String {
    format_unix_secs(secs)
}

/// Drive the real `If-None-Match` and `If-Range` evaluators.
#[must_use]
pub fn eval_conditionals(inm: &[u8], if_range: &[u8], validator_bytes: &[u8]) -> (bool, bool) {
    let validator = AssetValidator::from_bytes(validator_bytes);
    let headers = vec![
        ("if-none-match".to_owned(), inm.to_vec()),
        ("if-range".to_owned(), if_range.to_vec()),
    ];
    (
        if_none_match(&headers, &validator),
        if_range_allows_partial(&headers, &validator),
    )
}

/// Drive the real RFC 5987 attachment formatter.
#[must_use]
pub fn attachment(name: &str) -> String {
    format_attachment(name)
}
