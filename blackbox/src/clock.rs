//! The harness's own reading of the system clock as Unix time, for a test
//! that compares a time the program wrote (an expiry, an `at`) with now.

use std::time::{SystemTime, UNIX_EPOCH};

/// Whole seconds since the Unix epoch, now.
pub fn unix_seconds() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

/// Milliseconds since the Unix epoch, now.
pub fn unix_millis() -> i64 {
    i64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis(),
    )
    .unwrap()
}
