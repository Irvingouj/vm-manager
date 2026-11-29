//! Dates: the calendar arithmetic of the program, in one place. Seconds
//! since the Unix epoch to a civil date and time (Howard Hinnant's
//! `civil_from_days`), a civil date to its day (the inverse), RFC 3339 text
//! written and read.

/// A civil date and time in UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Civil {
    pub year: i64,
    pub month: i64,
    pub day: i64,
    pub hour: i64,
    pub minute: i64,
    pub second: i64,
}

/// The civil date and time of `seconds` since the Unix epoch, in UTC.
pub(crate) fn civil(seconds: i64) -> Civil {
    let days = seconds.div_euclid(86_400);
    let of_day = seconds.rem_euclid(86_400);
    // Howard Hinnant's civil_from_days.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    Civil {
        year,
        month,
        day,
        hour: of_day / 3600,
        minute: of_day % 3600 / 60,
        second: of_day % 60,
    }
}

/// Days since 1970-01-01 of a civil date (the inverse of `civil`'s day).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let (y, m) = if month <= 2 {
        (year - 1, month + 9)
    } else {
        (year, month - 3)
    };
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let day_of_year = (153 * m + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// Seconds since the Unix epoch as RFC 3339 in UTC (`2026-11-19T10:00:00Z`).
///
/// Ours, and not `time`'s `OffsetDateTime::from_unix_timestamp` with its
/// `Rfc3339` format (time 0.3.55 was looked at): `time` refuses a year
/// outside -9999 to 9999 (`MIN_YEAR`, `MAX_YEAR` in `date.rs`, no
/// `large-dates`), where this writes any `i64` of seconds, and a caller's
/// seconds are not bounded: a Storage file's modification time is the
/// filesystem's `st_mtime` (`storage/directory.rs`). To keep that text, a path
/// of our own for the years outside would stay beside the crate's, longer
/// than the code it replaces.
pub(crate) fn rfc3339(seconds: i64) -> String {
    let Civil {
        year,
        month,
        day,
        hour,
        minute,
        second,
    } = civil(seconds);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

/// Whether `text` is RFC 3339 with a date, a time, up to six digits of a
/// second's fraction, and an offset (`Z` or `±hh:mm`), each part in its
/// range; answers it as microseconds since 1970 (for comparing `since` with
/// `until`).
pub(crate) fn rfc3339_micros(text: &str) -> Option<i64> {
    fn digits(text: &str) -> Option<i64> {
        (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| text.parse().ok())
            .flatten()
    }
    let date = text.get(..10)?;
    let rest = text.get(10..)?;
    let (year, month, day) = (
        digits(date.get(..4)?)?,
        digits(date.get(5..7)?)?,
        digits(date.get(8..10)?)?,
    );
    if date.get(4..5)? != "-" || date.get(7..8)? != "-" {
        return None;
    }
    let rest = rest.strip_prefix(['T', 't'])?;
    let (hour, minute, second) = (
        digits(rest.get(..2)?)?,
        digits(rest.get(3..5)?)?,
        digits(rest.get(6..8)?)?,
    );
    if rest.get(2..3)? != ":" || rest.get(5..6)? != ":" {
        return None;
    }
    let mut rest = rest.get(8..)?;
    let mut micros = 0;
    if let Some(fraction) = rest.strip_prefix('.') {
        let length = fraction.bytes().take_while(u8::is_ascii_digit).count();
        if length == 0 || length > 6 {
            return None;
        }
        let padded = format!("{:0<6}", fraction.get(..length)?);
        micros = digits(&padded)?;
        rest = fraction.get(length..)?;
    }
    let offset = match rest {
        "Z" | "z" => 0,
        _ => {
            let sign = match rest.get(..1)? {
                "+" => 1,
                "-" => -1,
                _ => return None,
            };
            if rest.len() != 6 || rest.get(3..4)? != ":" {
                return None;
            }
            let (h, m) = (digits(rest.get(1..3)?)?, digits(rest.get(4..6)?)?);
            if h > 23 || m > 59 {
                return None;
            }
            sign * (h * 60 + m)
        }
    };
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let days_in_month = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if year < 1 || day < 1 || day > days_in_month || hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset * 60;
    Some(seconds * 1_000_000 + micros)
}

#[cfg(test)]
mod tests {
    use super::{civil, rfc3339, rfc3339_micros};

    #[test]
    fn rfc3339_of_known_instants() {
        assert_eq!(rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(rfc3339(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(rfc3339(1_795_000_000), "2026-11-18T11:06:40Z");
        assert_eq!(rfc3339(-1), "1969-12-31T23:59:59Z");
    }

    #[test]
    fn a_civil_time_of_negative_seconds_and_a_leap_day() {
        let before = civil(-86_400 * 365 - 1);
        assert_eq!(
            (before.year, before.month, before.day, before.hour),
            (1968, 12, 31, 23)
        );
        let leap = civil(1_709_251_199);
        assert_eq!(
            (leap.year, leap.month, leap.day, leap.second),
            (2024, 2, 29, 59)
        );
    }

    #[test]
    fn rfc3339_micros_is_the_inverse_of_rfc3339() {
        for seconds in [0, -1, 951_782_400, 1_709_251_199, 1_795_000_000] {
            assert_eq!(rfc3339_micros(&rfc3339(seconds)), Some(seconds * 1_000_000));
        }
        assert_eq!(rfc3339_micros("2026-02-29T00:00:00Z"), None);
        assert_eq!(
            rfc3339_micros("2026-11-21T10:00:05.5+01:00"),
            rfc3339_micros("2026-11-21T09:00:05.5Z")
        );
    }
}
