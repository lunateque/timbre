//! Lossless Unix-millisecond timestamp and duration helpers for `/api/v1`.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// Convert `time` to Unix epoch milliseconds, clamping pre-epoch values to `0`.
#[must_use]
pub fn to_unix_ms(time: SystemTime) -> u64 {
    u64::try_from(
        time.duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(u64::MAX)
}

/// Convert Unix epoch milliseconds to a [`SystemTime`], or `None` when
/// unrepresentable on the host platform.
#[must_use]
pub fn from_unix_ms(ms: u64) -> Option<SystemTime> {
    UNIX_EPOCH.checked_add(Duration::from_millis(ms))
}

/// Convert `duration` to whole milliseconds, saturating at `u64::MAX`.
#[must_use]
pub fn duration_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_millis_round_trips_losslessly() {
        let ms = 1_735_689_612_345u64;
        let ts = from_unix_ms(ms).expect("valid timestamp");
        assert_eq!(to_unix_ms(ts), ms);
        assert_eq!(to_unix_ms(UNIX_EPOCH), 0);
        assert_eq!(duration_ms(Duration::from_millis(98_765)), 98_765);
    }
}
