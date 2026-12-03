use timbre_edge_byteserve::fuzzing::{
    attachment, eval_conditionals, format_date, parse_date, parse_range,
};
use timbre_edge_byteserve::range::{MAX_RANGE_HEADER_BYTES, RangeResult};
use timbre_kernel::media::{AssetValidator, RangeAsk};

/// Exercise the RFC 9110 `Range` parser and assert bounds, 0-byte refusal,
/// length cap, and canonical re-parse round-trip.
///
/// # Panics
/// Panics if a satisfied span violates `total_size` bounds or fails round-trip.
pub fn range_parse(data: &[u8]) {
    if data.len() < 8 {
        return;
    }
    let total_size = u64::from_le_bytes(data[..8].try_into().unwrap());
    let raw = &data[8..];
    let result = parse_range(raw, total_size);

    if raw.len() > MAX_RANGE_HEADER_BYTES {
        assert_eq!(result, RangeResult::Ignored(RangeAsk::Invalid));
    }
    if total_size == 0 {
        assert!(
            !matches!(result, RangeResult::Satisfied(_)),
            "0-byte file must never satisfy a Range"
        );
    }
    if let RangeResult::Satisfied(span) = result {
        assert!(span.start() <= span.end());
        assert!(span.end() < total_size);
        assert!(span.len() <= total_size);
        let canonical = format!("bytes={}-{}", span.start(), span.end());
        assert_eq!(
            parse_range(canonical.as_bytes(), total_size),
            RangeResult::Satisfied(span)
        );
    }
}

/// Exercise HTTP-date parsing/formatting, `If-None-Match`, `If-Range`, and
/// `Content-Disposition` wire-safety contracts.
///
/// # Panics
/// Panics if a parsed HTTP-date fails round-trip, a date `If-Range` allows
/// partial content, weak/strong `ETag` comparison breaks, or attachment emits CR/LF.
pub fn http_cond(data: &[u8]) {
    if data.len() < 4 {
        return;
    }
    let split1 = usize::from(data[0]).min(data.len() - 4);
    let rest = &data[4..];
    let date_raw = &rest[..split1];
    let tail = &rest[split1..];
    let half = tail.len() / 2;
    let inm = &tail[..half];
    let if_range = &tail[half..];
    let val_bytes = &data[..4];

    let _ = eval_conditionals(inm, if_range, val_bytes);

    let etag = format!("\"{}\"", AssetValidator::from_bytes(val_bytes).as_str());
    let weak = format!("W/{etag}");
    assert_eq!(
        eval_conditionals(etag.as_bytes(), etag.as_bytes(), val_bytes),
        (true, true)
    );
    assert_eq!(
        eval_conditionals(weak.as_bytes(), weak.as_bytes(), val_bytes),
        (true, false)
    );

    if let Some(secs) = parse_date(date_raw) {
        let formatted = format_date(secs);
        assert_eq!(parse_date(formatted.as_bytes()), Some(secs));
        assert!(
            !eval_conditionals(b"", formatted.as_bytes(), val_bytes).1,
            "date-form If-Range must never allow partial 206"
        );
    }

    if data.len() >= 8 {
        let raw_secs = u64::from_le_bytes(data[..8].try_into().unwrap());
        let formatted = format_date(raw_secs);
        assert_eq!(
            parse_date(formatted.as_bytes()),
            Some(raw_secs.min(timbre_edge_byteserve::date::MAX_IMF_SECS))
        );
    }

    if let Ok(name) = std::str::from_utf8(tail) {
        let disp = attachment(name);
        assert!(!disp.bytes().any(|b| b < 0x20 || b == 0x7F));
        assert!(disp.starts_with("attachment; filename=\""));
        assert!(!disp.contains("filename=\".\""));
        assert!(!disp.contains("filename=\"..\""));
        assert!(!disp.contains("%E2%80%AE"));
    }
}
