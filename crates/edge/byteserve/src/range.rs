//! RFC 9110 byte-range parsing (`Range`).

use timbre_kernel::media::{ByteSpan, RangeAsk};

/// Maximum accepted `Range` header value length in bytes.
pub const MAX_RANGE_HEADER_BYTES: usize = 256;

/// Outcome of evaluating the request's `Range` header(s) against `total_size`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RangeResult {
    /// Ignore `Range` and serve the full resource (`200 OK`).
    Ignored(RangeAsk),
    /// Serve one inclusive byte range (`206 Partial Content`).
    Satisfied(ByteSpan),
    /// Single requested byte range does not overlap the resource (`416`).
    Unsatisfiable(RangeAsk),
}

/// Evaluate all `Range` headers in `headers` against `total_size`.
#[must_use]
pub fn parse_range(headers: &[(String, Vec<u8>)], total_size: u64) -> RangeResult {
    let mut found: Option<&[u8]> = None;
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("range") {
            if found.is_some() {
                return RangeResult::Ignored(RangeAsk::Invalid);
            }
            found = Some(value.as_slice());
        }
    }
    match found {
        None => RangeResult::Ignored(RangeAsk::None),
        Some(raw) => parse_range_header(raw, total_size),
    }
}

/// Evaluate one raw `Range` header value against `total_size`.
#[must_use]
pub fn parse_range_header(raw: &[u8], total_size: u64) -> RangeResult {
    if raw.is_empty() || raw.len() > MAX_RANGE_HEADER_BYTES {
        return RangeResult::Ignored(RangeAsk::Invalid);
    }
    let Ok(text) = std::str::from_utf8(raw) else {
        return RangeResult::Ignored(RangeAsk::Invalid);
    };
    let trimmed = trim_ows(text);
    let Some((unit, rest)) = trimmed.split_once('=') else {
        return RangeResult::Ignored(RangeAsk::Invalid);
    };
    if !unit.eq_ignore_ascii_case("bytes") {
        return RangeResult::Ignored(RangeAsk::Invalid);
    }
    let set = trim_ows(rest);
    if set.is_empty() {
        return RangeResult::Ignored(RangeAsk::Invalid);
    }
    // RFC 9110 sections 5.6.1.2 and 14.2 require recipients to parse and ignore
    // empty list elements (e.g. `bytes=0-9,`, `bytes=, 0-9`). Total header size
    // is already capped at `MAX_RANGE_HEADER_BYTES`, bounding empty elements.
    let mut single: Option<&str> = None;
    let mut count: u16 = 0;
    for part in set.split(',') {
        let item = trim_ows(part);
        if item.is_empty() {
            continue;
        }
        count = count.saturating_add(1);
        if count == 1 {
            single = Some(item);
        }
    }
    match (count, single) {
        (0, _) => RangeResult::Ignored(RangeAsk::Invalid),
        (1, Some(spec)) => parse_single_spec(spec, total_size),
        _ => RangeResult::Ignored(RangeAsk::Multi(count)),
    }
}

fn parse_single_spec(spec: &str, total_size: u64) -> RangeResult {
    let Some((first_raw, last_raw)) = spec.split_once('-') else {
        return RangeResult::Ignored(RangeAsk::Invalid);
    };
    if last_raw.contains('-') {
        return RangeResult::Ignored(RangeAsk::Invalid);
    }
    if first_raw.is_empty() && last_raw.is_empty() {
        return RangeResult::Ignored(RangeAsk::Invalid);
    }
    if !is_digits_or_empty(first_raw) || !is_digits_or_empty(last_raw) {
        return RangeResult::Ignored(RangeAsk::Invalid);
    }

    if first_raw.is_empty() {
        return parse_suffix(last_raw, total_size);
    }
    if last_raw.is_empty() {
        return parse_open(first_raw, total_size);
    }
    parse_closed(first_raw, last_raw, total_size)
}

fn parse_suffix(suffix_raw: &str, total_size: u64) -> RangeResult {
    let suffix = match suffix_raw.parse::<u64>() {
        Ok(0) => return RangeResult::Unsatisfiable(RangeAsk::Invalid),
        Ok(n) => n,
        // Overflow means suffix exceeds every valid u64 file length.
        Err(_) => {
            if suffix_raw.bytes().all(|b| b == b'0') {
                return RangeResult::Unsatisfiable(RangeAsk::Invalid);
            }
            u64::MAX
        }
    };
    if total_size == 0 {
        return RangeResult::Unsatisfiable(RangeAsk::Invalid);
    }
    let start = total_size.saturating_sub(suffix);
    let end = total_size - 1;
    match ByteSpan::new(start, end) {
        Some(span) => RangeResult::Satisfied(span),
        None => RangeResult::Unsatisfiable(RangeAsk::Invalid),
    }
}

fn parse_open(first_raw: &str, total_size: u64) -> RangeResult {
    let Ok(start) = first_raw.parse::<u64>() else {
        return RangeResult::Unsatisfiable(RangeAsk::Invalid);
    };
    if total_size == 0 || start >= total_size {
        return RangeResult::Unsatisfiable(RangeAsk::Invalid);
    }
    let end = total_size - 1;
    match ByteSpan::new(start, end) {
        Some(span) => RangeResult::Satisfied(span),
        None => RangeResult::Unsatisfiable(RangeAsk::Invalid),
    }
}

fn parse_closed(first_raw: &str, last_raw: &str, total_size: u64) -> RangeResult {
    let Ok(start) = first_raw.parse::<u64>() else {
        // Check syntactic validity (first <= last) even when both overflow.
        if cmp_decimal(first_raw, last_raw) == std::cmp::Ordering::Greater {
            return RangeResult::Ignored(RangeAsk::Invalid);
        }
        return RangeResult::Unsatisfiable(RangeAsk::Invalid);
    };
    let end_unclamped = match last_raw.parse::<u64>() {
        Ok(n) => {
            if start > n {
                return RangeResult::Ignored(RangeAsk::Invalid);
            }
            n
        }
        // `start` fit in u64 while `last` overflowed, so `start < last`.
        Err(_) => u64::MAX,
    };
    if total_size == 0 || start >= total_size {
        let ask = ByteSpan::new(start, end_unclamped).map_or(RangeAsk::Invalid, RangeAsk::Single);
        return RangeResult::Unsatisfiable(ask);
    }
    let end = end_unclamped.min(total_size - 1);
    match ByteSpan::new(start, end) {
        Some(span) => RangeResult::Satisfied(span),
        None => RangeResult::Unsatisfiable(RangeAsk::Invalid),
    }
}

fn is_digits_or_empty(text: &str) -> bool {
    text.bytes().all(|b| b.is_ascii_digit())
}

fn cmp_decimal(a: &str, b: &str) -> std::cmp::Ordering {
    let a = a.trim_start_matches('0');
    let b = b.trim_start_matches('0');
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

pub(crate) fn trim_ows(text: &str) -> &str {
    text.trim_matches(|c: char| c == ' ' || c == '\t')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_list_elements_around_single_range_satisfy_rfc9110() {
        let expected = RangeResult::Satisfied(ByteSpan::new(0, 9).unwrap());
        for raw in [
            b"bytes=0-9,".as_slice(),
            b"bytes=0-9, ".as_slice(),
            b"bytes=, 0-9".as_slice(),
            b"bytes=, 0-9, ,".as_slice(),
        ] {
            assert_eq!(parse_range_header(raw, 100), expected, "for {raw:?}");
        }
        assert_eq!(
            parse_range_header(b"bytes=50-60,", 10),
            RangeResult::Unsatisfiable(RangeAsk::Single(ByteSpan::new(50, 60).unwrap()))
        );
        assert_eq!(
            parse_range_header(b"bytes=0-1,, 2-3,", 100),
            RangeResult::Ignored(RangeAsk::Multi(2))
        );
        for empty in [b"bytes=,".as_slice(), b"bytes= , , ".as_slice()] {
            assert_eq!(
                parse_range_header(empty, 100),
                RangeResult::Ignored(RangeAsk::Invalid)
            );
        }
    }
}
