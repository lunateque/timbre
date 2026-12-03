//! RFC 5987 `Content-Disposition` attachment formatting.

/// Format a safe `Content-Disposition: attachment` value with both an ASCII
/// fallback `filename="..."` and an RFC 5987 `filename*=UTF-8''...` parameter.
#[must_use]
pub fn format_attachment(raw_name: &str) -> String {
    let cleaned = sanitize_name(raw_name);
    let fallback = ascii_fallback(&cleaned);
    let encoded = percent_encode_rfc5987(&cleaned);
    format!("attachment; filename=\"{fallback}\"; filename*=UTF-8''{encoded}")
}

fn sanitize_name(raw: &str) -> String {
    let mut out = String::new();
    for ch in raw.chars().take(1024) {
        if timbre_kernel::text::is_forbidden_char(ch, false)
            || matches!(ch, '"' | '\\' | '/' | ':' | '\r' | '\n' | '\0')
        {
            continue;
        }
        out.push(ch);
        if out.len() >= 200 {
            break;
        }
    }
    let trimmed = out.trim_matches(|c: char| c.is_whitespace() || c == '.');
    if trimmed.is_empty() {
        "audio".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn ascii_fallback(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for ch in name.chars() {
        if ch.is_ascii_graphic() && !matches!(ch, '"' | '\\' | ';') {
            out.push(ch);
        } else if ch == ' ' {
            out.push(' ');
        } else {
            out.push('_');
        }
    }
    let trimmed = out.trim();
    if trimmed.is_empty() {
        "audio".to_owned()
    } else {
        trimmed.to_owned()
    }
}

fn percent_encode_rfc5987(name: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(name.len());
    for &byte in name.as_bytes() {
        if is_attr_char(byte) {
            out.push(char::from(byte));
        } else {
            out.push('%');
            if let (Some(&hi), Some(&lo)) = (
                HEX.get(usize::from(byte >> 4)),
                HEX.get(usize::from(byte & 0x0f)),
            ) {
                out.push(char::from(hi));
                out.push(char::from(lo));
            }
        }
    }
    out
}

fn is_attr_char(b: u8) -> bool {
    b.is_ascii_alphanumeric()
        || matches!(
            b,
            b'!' | b'#' | b'$' | b'&' | b'+' | b'-' | b'.' | b'^' | b'_' | b'`' | b'|' | b'~'
        )
}
