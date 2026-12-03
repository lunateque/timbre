//! Std-only RFC 9110 section 5.6.7 HTTP-date formatting and parsing.

use std::time::{SystemTime, UNIX_EPOCH};

const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const MAX_DATE_BYTES: usize = 64;
/// Maximum Unix timestamp representable as a 4-digit IMF-fixdate year
/// (`Fri, 31 Dec 9999 23:59:59 GMT`).
pub const MAX_IMF_SECS: u64 = 253_402_300_799;

/// Format `time` as an RFC 9110 IMF-fixdate (`Sun, 06 Nov 1994 08:49:37 GMT`).
#[must_use]
pub fn format_http_date(time: SystemTime) -> String {
    let secs = time.duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    format_unix_secs(secs)
}

/// Format Unix seconds since 1970-01-01T00:00:00Z as an IMF-fixdate.
#[must_use]
pub fn format_unix_secs(secs: u64) -> String {
    let secs = secs.min(MAX_IMF_SECS);
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let minute = (rem % 3600) / 60;
    let second = rem % 60;
    let dow_idx = usize::try_from(days % 7).unwrap_or(0);
    let dow = DAYS.get(dow_idx).copied().unwrap_or("Thu");
    let (year, month, day) = civil_from_days(days);
    let mon = MONTHS
        .get(usize::from(month.saturating_sub(1)))
        .copied()
        .unwrap_or("Jan");
    format!("{dow}, {day:02} {mon} {year:04} {hour:02}:{minute:02}:{second:02} GMT")
}

/// Parse all three RFC 9110 section 5.6.7 HTTP-date formats into Unix seconds:
/// IMF-fixdate, obsolete RFC 850, and ANSI C `asctime()`.
#[must_use]
pub fn parse_http_date(raw: &[u8]) -> Option<u64> {
    if raw.is_empty() || raw.len() > MAX_DATE_BYTES {
        return None;
    }
    let text = std::str::from_utf8(raw).ok()?;
    let trimmed = crate::range::trim_ows(text);
    parse_imf(trimmed)
        .or_else(|| parse_rfc850(trimmed))
        .or_else(|| parse_asctime(trimmed))
}

fn parse_imf(text: &str) -> Option<u64> {
    // `Sun, 06 Nov 1994 08:49:37 GMT`
    let (dow, rest) = text.split_once(", ")?;
    if !is_short_dow(dow) {
        return None;
    }
    let mut parts = rest.split(' ');
    let day = parse_digits_exact(parts.next()?, 2)?;
    let month = parse_month(parts.next()?)?;
    let year = parse_digits_exact(parts.next()?, 4)?;
    let (hour, minute, second) = parse_hms(parts.next()?)?;
    if parts.next()? != "GMT" || parts.next().is_some() {
        return None;
    }
    unix_from_civil(year, month, day, hour, minute, second)
}

fn parse_rfc850(text: &str) -> Option<u64> {
    // `Sunday, 06-Nov-94 08:49:37 GMT`
    let (dow, rest) = text.split_once(", ")?;
    if !is_long_dow(dow) {
        return None;
    }
    let mut parts = rest.split(' ');
    let date = parts.next()?;
    let mut dparts = date.split('-');
    let day = parse_digits_exact(dparts.next()?, 2)?;
    let month = parse_month(dparts.next()?)?;
    let yy = parse_digits_exact(dparts.next()?, 2)?;
    if dparts.next().is_some() {
        return None;
    }
    let year = if yy >= 70 { 1900 + yy } else { 2000 + yy };
    let (hour, minute, second) = parse_hms(parts.next()?)?;
    if parts.next()? != "GMT" || parts.next().is_some() {
        return None;
    }
    unix_from_civil(year, month, day, hour, minute, second)
}

fn parse_asctime(text: &str) -> Option<u64> {
    // `Sun Nov  6 08:49:37 1994` or `Sun Nov 16 08:49:37 1994`
    let parts: Vec<&str> = text.split(' ').filter(|s| !s.is_empty()).collect();
    if parts.len() != 5 {
        return None;
    }
    let dow = *parts.first()?;
    if !is_short_dow(dow) {
        return None;
    }
    let month = parse_month(parts.get(1)?)?;
    let day_str = *parts.get(2)?;
    if day_str.is_empty() || day_str.len() > 2 || !day_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let day: u32 = day_str.parse().ok()?;
    let (hour, minute, second) = parse_hms(parts.get(3)?)?;
    let year = parse_digits_exact(parts.get(4)?, 4)?;
    unix_from_civil(year, month, day, hour, minute, second)
}

fn is_short_dow(s: &str) -> bool {
    matches!(s, "Mon" | "Tue" | "Wed" | "Thu" | "Fri" | "Sat" | "Sun")
}

fn is_long_dow(s: &str) -> bool {
    matches!(
        s,
        "Monday" | "Tuesday" | "Wednesday" | "Thursday" | "Friday" | "Saturday" | "Sunday"
    )
}

fn parse_month(s: &str) -> Option<u32> {
    MONTHS
        .iter()
        .position(|&m| m == s)
        .and_then(|idx| u32::try_from(idx + 1).ok())
}

fn parse_digits_exact(s: &str, len: usize) -> Option<u32> {
    if s.len() != len || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse().ok()
}

fn parse_hms(s: &str) -> Option<(u32, u32, u32)> {
    let mut parts = s.split(':');
    let h = parse_digits_exact(parts.next()?, 2)?;
    let m = parse_digits_exact(parts.next()?, 2)?;
    let sec = parse_digits_exact(parts.next()?, 2)?;
    if parts.next().is_some() || h > 23 || m > 59 || sec > 60 {
        return None;
    }
    Some((h, m, sec.min(59)))
}

fn is_leap(year: u32) -> bool {
    (year.is_multiple_of(4) && !year.is_multiple_of(100)) || year.is_multiple_of(400)
}

fn days_in_month(year: u32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if is_leap(year) {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Convert validated UTC civil date/time (year >= 1970) to Unix seconds.
fn unix_from_civil(
    year: u32,
    month: u32,
    day: u32,
    hour: u32,
    minute: u32,
    second: u32,
) -> Option<u64> {
    if year < 1970 || !(1..=12).contains(&month) || day == 0 || day > days_in_month(year, month) {
        return None;
    }
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = i64::from(month);
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let days = u64::try_from(days).ok()?;
    days.checked_mul(86_400)?
        .checked_add(u64::from(hour) * 3600 + u64::from(minute) * 60 + u64::from(second))
}

/// Howard Hinnant's civil-from-days algorithm for days since 1970-01-01.
fn civil_from_days(days_since_epoch: u64) -> (u32, u8, u8) {
    let z = i64::try_from(days_since_epoch)
        .unwrap_or(i64::MAX / 2)
        .saturating_add(719_468);
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = mp + if mp < 10 { 3 } else { -9 };
    let year = y + i64::from(m <= 2);
    (
        u32::try_from(year).unwrap_or(9999),
        u8::try_from(m).unwrap_or(1),
        u8::try_from(d).unwrap_or(1),
    )
}
