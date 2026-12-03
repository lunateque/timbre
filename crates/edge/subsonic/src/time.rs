//! RFC 3339 UTC timestamp formatting using `std` alone.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

const SECS_PER_DAY: i64 = 86_400;

/// Format `time` as an RFC 3339 UTC timestamp (`YYYY-MM-DDTHH:MM:SSZ`).
///
/// Timestamps before the Unix epoch or beyond year 9999 clamp cleanly to
/// valid RFC 3339 bounds so wire serialization can never panic.
#[must_use]
pub fn format_rfc3339(time: SystemTime) -> String {
    let secs = match time.duration_since(UNIX_EPOCH) {
        Ok(dur) => i64::try_from(dur.as_secs()).unwrap_or(i64::MAX),
        Err(err) => {
            let neg = i64::try_from(err.duration().as_secs()).unwrap_or(i64::MAX);
            neg.saturating_neg()
        }
    };
    let clamped = secs.clamp(-62_135_596_800, 253_402_300_799);
    let days = clamped.div_euclid(SECS_PER_DAY);
    let rem = clamped.rem_euclid(SECS_PER_DAY);
    let (year, month, day) = civil_from_days(days);
    let hour = rem / 3_600;
    let minute = (rem % 3_600) / 60;
    let second = rem % 60;
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Maximum Unix millisecond timestamp representable in 4-digit RFC 3339
/// (`9999-12-31T23:59:59.999Z`), keeping conversion identical across OSes.
const MAX_RFC3339_MILLIS: u64 = 253_402_300_799_999;

/// Convert Unix milliseconds into a [`SystemTime`], returning `None` when `ms`
/// exceeds the RFC 3339 range or overflows the platform's `SystemTime`.
#[must_use]
pub fn from_unix_millis(ms: u64) -> Option<SystemTime> {
    if ms > MAX_RFC3339_MILLIS {
        return None;
    }
    UNIX_EPOCH.checked_add(Duration::from_millis(ms))
}

/// Howard Hinnant's proleptic Gregorian algorithm converting days since
/// 1970-01-01 to `(year, month, day)`.
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = u64::try_from(z - era * 146_097).unwrap_or(0);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = i64::try_from(yoe).unwrap_or(0) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (
        year,
        u32::try_from(m).unwrap_or(1),
        u32::try_from(d).unwrap_or(1),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_known_utc_instants() {
        assert_eq!(format_rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        // 2024-02-29T23:59:59Z (leap day)
        let leap = UNIX_EPOCH + Duration::from_secs(1_709_251_199);
        assert_eq!(format_rfc3339(leap), "2024-02-29T23:59:59Z");
        assert_eq!(from_unix_millis(0), Some(UNIX_EPOCH));
        assert!(from_unix_millis(u64::MAX).is_none());
    }
}
