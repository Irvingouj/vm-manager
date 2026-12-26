//! The one reader of the system clock: microseconds and milliseconds since
//! the Unix epoch (the log's `time_ms` is its integer: `log` is above this and
//! below `calendar`), or an error when the clock reads before 1970. Nothing that
//! decides anything (an expiry, a validity) may take 0 for such a clock:
//! it takes the error and refuses.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// The system clock reads a time before 1970-01-01 (or one too far after it
/// to count).
#[derive(Debug, thiserror::Error)]
#[error("the system clock cannot be read as a time since 1970")]
pub struct ClockError;

/// Milliseconds since the Unix epoch.
pub fn unix_millis() -> Result<u64, ClockError> {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ClockError)?;
    u64::try_from(since.as_millis()).map_err(|_| ClockError)
}

/// Microseconds since the Unix epoch.
pub fn unix_micros() -> Result<i64, ClockError> {
    let since = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| ClockError)?;
    i64::try_from(since.as_micros()).map_err(|_| ClockError)
}

/// Whole seconds since the Unix epoch of `time` (before it, negative): a
/// time that was read from text (an HTTP date), not the clock's own.
#[must_use]
pub fn unix_seconds_of(time: SystemTime) -> Option<i64> {
    match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_secs()).ok(),
        Err(before) => i64::try_from(before.duration().as_secs())
            .ok()?
            .checked_neg(),
    }
}

/// A file's modification time from its `st_mtime` seconds and
/// `st_mtime_nsec` nanoseconds: `None` for a malformed or overflowing pair
/// rather than a time near the epoch that would look stale. The nanosecond
/// field's integer type differs by target (a signed `c_long` on Apple), so
/// it is converted once here and a negative value is refused.
pub(crate) fn unix_time_of(seconds: i64, nanos: impl TryInto<u32>) -> Option<SystemTime> {
    let seconds = u64::try_from(seconds).ok()?;
    let nanos: u32 = nanos.try_into().ok()?;
    if nanos >= 1_000_000_000 {
        return None;
    }
    let offset =
        Duration::from_secs(seconds).checked_add(Duration::from_nanos(u64::from(nanos)))?;
    UNIX_EPOCH.checked_add(offset)
}

#[cfg(test)]
mod tests {
    use super::{UNIX_EPOCH, unix_micros, unix_millis, unix_seconds_of};

    #[test]
    fn a_time_read_from_text_is_its_seconds_since_the_epoch() {
        let at = |seconds| UNIX_EPOCH + std::time::Duration::from_secs(seconds);
        assert_eq!(unix_seconds_of(at(784_111_777)), Some(784_111_777));
        assert_eq!(unix_seconds_of(UNIX_EPOCH), Some(0));
        let before = UNIX_EPOCH - std::time::Duration::from_secs(5);
        assert_eq!(unix_seconds_of(before), Some(-5));
    }

    #[test]
    fn the_clock_reads_after_2020() {
        assert!(unix_micros().is_ok_and(|us| us > 1_577_836_800_000_000));
        assert!(unix_millis().is_ok_and(|ms| ms > 1_577_836_800_000));
    }
}
