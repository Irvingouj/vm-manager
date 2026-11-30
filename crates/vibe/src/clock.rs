//! The one reader of the system clock: seconds and milliseconds since the
//! Unix epoch, or an error when the clock reads before 1970. Nothing that
//! decides anything (an expiry, a validity) may take 0 for such a clock:
//! it takes the error and refuses.

use std::time::{SystemTime, UNIX_EPOCH};

/// The system clock reads a time before 1970-01-01 (or one too far after it
/// to count).
#[derive(Debug, thiserror::Error)]
#[error("the system clock cannot be read as a time since 1970")]
pub struct ClockError;

/// Whole seconds since the Unix epoch.
pub fn unix_seconds() -> Result<i64, ClockError> {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ClockError)?;
    i64::try_from(since.as_secs()).map_err(|_| ClockError)
}

/// Microseconds since the Unix epoch.
pub fn unix_micros() -> Result<i64, ClockError> {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ClockError)?;
    i64::try_from(since.as_micros()).map_err(|_| ClockError)
}

/// Milliseconds since the Unix epoch.
pub fn unix_millis() -> Result<u64, ClockError> {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ClockError)?;
    u64::try_from(since.as_millis()).map_err(|_| ClockError)
}

#[cfg(test)]
mod tests {
    use super::{unix_micros, unix_millis, unix_seconds};

    #[test]
    fn the_clock_reads_after_2020() {
        assert!(unix_seconds().is_ok_and(|s| s > 1_577_836_800));
        assert!(unix_micros().is_ok_and(|us| us > 1_577_836_800_000_000));
        assert!(unix_millis().is_ok_and(|ms| ms > 1_577_836_800_000));
    }
}
