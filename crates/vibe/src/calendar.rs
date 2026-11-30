//! Dates: the calendar arithmetic of the program, in one place. A point in
//! time is a [`Timestamp`]; seconds since the Unix epoch to a civil date and
//! time (Howard Hinnant's `civil_from_days`), a civil date to its day (the
//! inverse), RFC 3339 text written and read.
//!
//! A [`Timestamp`] is whole seconds since 1970 (`i64`) and the microseconds
//! of the second (`u32`, under a million), not an `i64` of microseconds: a
//! Storage file's modification time is the filesystem's `st_mtime`, whose
//! seconds an `i64` of microseconds cannot hold, and Postgres's `timestamptz`
//! (microseconds, 4713 BC to 294276 AD) is held whole by the pair. Its order
//! is the time's. It is made from the clock ([`Timestamp::now`]), from a
//! column (`FromSql` and `ToSql` for `timestamptz`, so a statement selects
//! the column itself), from RFC 3339 text ([`Timestamp::parse`]), and is
//! written as JSON in the one form [`Timestamp::text`] says.
//!
//! The `time` crate is not used here, and the reason stays beside
//! [`rfc3339`]: its `Rfc3339` format refuses a year past 9999 (and the
//! database, a column and a filesystem hold later ones); with `large-dates`
//! its range is a year of 999999 and still no `i64` of seconds.

use std::time::Duration;

use bytes::BufMut;
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use tokio_postgres::types::{FromSql, IsNull, ToSql, Type, to_sql_checked};

use crate::clock;

/// Seconds from 1970-01-01 to 2000-01-01, the epoch of a Postgres timestamp.
const POSTGRES_EPOCH_SECONDS: i64 = 946_684_800;

/// A point in time, to the microsecond, in UTC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Timestamp {
    /// Whole seconds since 1970-01-01T00:00:00Z.
    seconds: i64,
    /// Microseconds of that second, under 1_000_000.
    micros: u32,
}

/// What a `Timestamp` cannot be made of or turned into.
#[derive(Debug, thiserror::Error)]
pub enum TimestampError {
    /// The system clock cannot be read.
    #[error(transparent)]
    Clock(#[from] clock::ClockError),
    /// A column holds `infinity` or `-infinity`.
    #[error("a timestamp that is infinite")]
    Infinite,
    /// A time past what a `timestamptz` holds.
    #[error("a timestamp past what the database holds")]
    OutOfRange,
}

impl Timestamp {
    /// `seconds` since the Unix epoch.
    pub(crate) const fn from_unix_seconds(seconds: i64) -> Self {
        Self { seconds, micros: 0 }
    }

    /// `micros` since the Unix epoch.
    pub(crate) fn from_unix_micros(micros: i64) -> Self {
        Self {
            seconds: micros.div_euclid(1_000_000),
            // `rem_euclid` of a million is under it: it fits.
            micros: u32::try_from(micros.rem_euclid(1_000_000)).unwrap_or(0),
        }
    }

    /// Now, by the clock (`clock.rs`).
    pub(crate) fn now() -> Result<Self, clock::ClockError> {
        clock::unix_micros().map(Self::from_unix_micros)
    }

    /// Whole seconds since the Unix epoch.
    pub(crate) const fn unix_seconds(self) -> i64 {
        self.seconds
    }

    /// Whole days since 1970-01-01 (UTC), before it negative.
    pub(crate) const fn unix_days(self) -> i64 {
        self.seconds.div_euclid(86_400)
    }

    /// This time and `later`: how long from this to it, `None` when it is
    /// not later.
    pub(crate) fn until(self, later: Self) -> Option<Duration> {
        if later < self {
            return None;
        }
        let seconds = u64::try_from(later.seconds.checked_sub(self.seconds)?).ok()?;
        let whole = Duration::from_secs(seconds);
        if later.micros >= self.micros {
            whole.checked_add(Duration::from_micros(u64::from(later.micros - self.micros)))
        } else {
            whole.checked_sub(Duration::from_micros(u64::from(self.micros - later.micros)))
        }
    }

    /// This time moved on by `by`; `None` past what an `i64` of seconds says.
    pub(crate) fn plus(self, by: Duration) -> Option<Self> {
        let micros = u64::from(self.micros).checked_add(u64::from(by.subsec_micros()))?;
        let carry = i64::from(micros >= 1_000_000);
        let seconds = self
            .seconds
            .checked_add(i64::try_from(by.as_secs()).ok()?)?
            .checked_add(carry)?;
        Some(Self {
            seconds,
            micros: u32::try_from(micros % 1_000_000).ok()?,
        })
    }

    /// The civil date and time, in UTC.
    pub(crate) fn civil(self) -> Civil {
        civil(self.seconds)
    }

    /// The day, `2026-11-19`: the first ten characters of [`Self::text`].
    pub(crate) fn day(self) -> String {
        let Civil {
            year, month, day, ..
        } = self.civil();
        format!("{}-{month:02}-{day:02}", year_text(year))
    }

    /// RFC 3339 in UTC with six digits of the second's fraction and a `Z`
    /// (`2026-11-19T10:00:00.123456Z`): the text the program writes as JSON
    /// and the text Postgres's `to_char(.., 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')`
    /// made of the same column, which this replaces (a year before 0 is
    /// written with a `-`, see `year_text`).
    pub(crate) fn text(self) -> String {
        let Civil {
            year,
            month,
            day,
            hour,
            minute,
            second,
        } = self.civil();
        format!(
            "{}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{:06}Z",
            year_text(year),
            self.micros
        )
    }

    /// Every text [`Timestamp::text`] writes, read back: the reader of what
    /// the program itself wrote (a client's `Deserialize`).
    pub(crate) fn parse(text: &str) -> Option<Self> {
        parse_rfc3339(text, Years::Written)
    }

    /// A time somebody asked for (`?since=`, `--since`): RFC 3339 with a
    /// four-digit year from 0001 to 9999.
    pub(crate) fn parse_asked(text: &str) -> Option<Self> {
        parse_rfc3339(text, Years::Asked)
    }
}

#[cfg(test)]
impl Timestamp {
    /// The time `text` says (RFC 3339), for the tests' fixtures; the epoch
    /// for a text that is none.
    pub(crate) fn test(text: &str) -> Self {
        Self::parse(text).unwrap_or(Self::from_unix_seconds(0))
    }
}

/// The year as [`Timestamp::text`] writes it: four digits at least, and a
/// `-` before one under year 0 (astronomical numbering, year 0 being 1 BC), so
/// that [`Timestamp::parse`] reads back every text written. (Postgres's
/// `YYYY` shows 1 BC and 1 AD alike; only a year before 1 differs from it.)
fn year_text(year: i64) -> String {
    if year < 0 {
        format!("-{:04}", year.unsigned_abs())
    } else {
        format!("{year:04}")
    }
}

/// A [`Timestamp`] written to the whole second (`2026-11-19T10:00:00Z`): a
/// Storage file's `last_modified`, which the filesystem gives in seconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seconds(pub Timestamp);

impl Serialize for Seconds {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&rfc3339(self.0.seconds))
    }
}

/// A configured length as the platform stores it: whole seconds (the
/// fraction cut, never rounded up), and at least one.
pub(crate) fn whole_seconds(length: Duration) -> Duration {
    Duration::from_secs(length.as_secs()).max(Duration::from_secs(1))
}

/// A length of time as a Postgres `interval` bound to a statement
/// (`now() + $1`): the whole of it in microseconds, no month or day.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Interval(pub Duration);

impl ToSql for Interval {
    fn to_sql(
        &self,
        _ty: &Type,
        out: &mut bytes::BytesMut,
    ) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        let micros = i64::try_from(self.0.as_micros()).map_err(|_| TimestampError::OutOfRange)?;
        // Postgres's binary `interval`: microseconds, days, months.
        out.put_i64(micros);
        out.put_i32(0);
        out.put_i32(0);
        Ok(IsNull::No)
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::INTERVAL
    }

    to_sql_checked!();
}

/// For a person: the same text as [`Timestamp::text`] (`main.rs` prints a
/// credential's end with `{}`, after #100). A word an outsider reads is
/// `text`, a method.
impl std::fmt::Display for Timestamp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text())
    }
}

impl Serialize for Timestamp {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.text())
    }
}

impl<'de> Deserialize<'de> for Timestamp {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Text;
        impl Visitor<'_> for Text {
            type Value = Timestamp;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a time as RFC 3339 text")
            }
            fn visit_str<E: de::Error>(self, text: &str) -> Result<Timestamp, E> {
                Timestamp::parse(text).ok_or_else(|| E::custom("not a time as RFC 3339 text"))
            }
        }
        deserializer.deserialize_str(Text)
    }
}

impl<'a> FromSql<'a> for Timestamp {
    fn from_sql(
        ty: &Type,
        raw: &'a [u8],
    ) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        let _ = ty;
        let micros = postgres_protocol::types::timestamp_from_sql(raw)?;
        if micros == i64::MAX || micros == i64::MIN {
            return Err(Box::new(TimestampError::Infinite));
        }
        let since_2000 = Self::from_unix_micros(micros);
        Ok(Self {
            seconds: since_2000
                .seconds
                .checked_add(POSTGRES_EPOCH_SECONDS)
                .ok_or(TimestampError::OutOfRange)?,
            micros: since_2000.micros,
        })
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::TIMESTAMPTZ
    }
}

/// A nullable `timestamptz` column read as `Option<Timestamp>`, `infinity` and
/// `-infinity` read as `None` as well (what `to_char` made of them, NULL, and
/// what the nullable members of the API then wrote as `null`). `Option<Timestamp>`
/// cannot say it itself: its `FromSql` is `Option`'s, which asks `Timestamp`,
/// and a `Timestamp` read of an infinite value is an error. Use `.0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Finite(pub Option<Timestamp>);

impl<'a> FromSql<'a> for Finite {
    fn from_sql(
        ty: &Type,
        raw: &'a [u8],
    ) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        match Timestamp::from_sql(ty, raw) {
            Ok(time) => Ok(Self(Some(time))),
            Err(error)
                if error
                    .downcast_ref::<TimestampError>()
                    .is_some_and(|e| matches!(e, TimestampError::Infinite)) =>
            {
                Ok(Self(None))
            }
            Err(error) => Err(error),
        }
    }

    fn from_sql_null(_: &Type) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        Ok(Self(None))
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::TIMESTAMPTZ
    }
}

impl ToSql for Timestamp {
    fn to_sql(
        &self,
        _ty: &Type,
        out: &mut bytes::BytesMut,
    ) -> Result<IsNull, Box<dyn std::error::Error + Sync + Send>> {
        let micros = self
            .seconds
            .checked_sub(POSTGRES_EPOCH_SECONDS)
            .and_then(|s| s.checked_mul(1_000_000))
            .and_then(|us| us.checked_add(i64::from(self.micros)))
            .ok_or(TimestampError::OutOfRange)?;
        postgres_protocol::types::timestamp_to_sql(micros, out);
        Ok(IsNull::No)
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::TIMESTAMPTZ
    }

    to_sql_checked!();
}

/// Days from 1970-01-01 to 2000-01-01, the epoch of a Postgres `date`.
const POSTGRES_EPOCH_DAYS: i64 = 10_957;

/// A day of the civil calendar, with no time of day and no zone: what a
/// `date` column holds. Read from the column by `FromSql`, written as JSON in
/// the one form `YYYY-MM-DD` by `Serialize`, read from that text by
/// `Deserialize`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Day {
    /// Whole days since 1970-01-01, before it negative.
    unix_days: i64,
}

impl Day {
    /// The day `YYYY-MM-DD` (a year before 1 with a `-`, as [`Timestamp::text`]
    /// writes it).
    pub(crate) fn text(self) -> String {
        // A `date` column holds an `i32` of days: the seconds fit an `i64`.
        Timestamp::from_unix_seconds(self.unix_days.saturating_mul(86_400)).day()
    }

    /// The day [`Day::text`] wrote, `None` for a text that is not a day of
    /// the calendar (a month 13, a February 30, a year of other than four
    /// digits).
    pub(crate) fn parse(text: &str) -> Option<Self> {
        if text.len() != 10 {
            return None;
        }
        let at_midnight = Timestamp::parse_asked(&format!("{text}T00:00:00Z"))?;
        Some(Self {
            unix_days: at_midnight.unix_days(),
        })
    }
}

/// For a person: the same text as [`Day::text`]; a word an outsider reads is
/// `text`, a method.
impl std::fmt::Display for Day {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.text())
    }
}

impl Serialize for Day {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.text())
    }
}

impl<'de> Deserialize<'de> for Day {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Text;
        impl Visitor<'_> for Text {
            type Value = Day;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a day as YYYY-MM-DD text")
            }
            fn visit_str<E: de::Error>(self, text: &str) -> Result<Day, E> {
                Day::parse(text).ok_or_else(|| E::custom("not a day as YYYY-MM-DD text"))
            }
        }
        deserializer.deserialize_str(Text)
    }
}

impl<'a> FromSql<'a> for Day {
    fn from_sql(
        ty: &Type,
        raw: &'a [u8],
    ) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        let _ = ty;
        let days = postgres_protocol::types::date_from_sql(raw)?;
        if days == i32::MAX || days == i32::MIN {
            return Err(Box::new(TimestampError::Infinite));
        }
        Ok(Self {
            unix_days: i64::from(days) + POSTGRES_EPOCH_DAYS,
        })
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::DATE
    }
}

#[cfg(test)]
impl Day {
    /// The day `text` says, for the tests' fixtures; 1970-01-01 for a text
    /// that is none.
    pub(crate) fn test(text: &str) -> Self {
        Self::parse(text).unwrap_or(Self { unix_days: 0 })
    }
}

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
fn days_from_civil(year: i128, month: i128, day: i128) -> i128 {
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

/// Which years [`parse_rfc3339`] takes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Years {
    /// Four digits, 0001 to 9999: what a person or a client may ask for.
    Asked,
    /// Every year [`Timestamp::text`] writes: four digits or more, a `-`
    /// before one under year 0.
    Written,
}

/// Whether `text` is RFC 3339 with a date, a time, up to six digits of a
/// second's fraction, and an offset (`Z` or `±hh:mm`), each part in its
/// range; answers it as a [`Timestamp`].
fn parse_rfc3339(text: &str, years: Years) -> Option<Timestamp> {
    fn digits(text: &str) -> Option<i128> {
        (!text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
            .then(|| text.parse().ok())
            .flatten()
    }
    let (year, after) = match years {
        Years::Asked => (digits(text.get(..4)?)?, text.get(4..)?),
        Years::Written => {
            let (negative, unsigned) = match text.strip_prefix('-') {
                Some(unsigned) => (true, unsigned),
                None => (false, text),
            };
            let length = unsigned.bytes().take_while(u8::is_ascii_digit).count();
            // 12 digits hold every year of an `i64` of seconds.
            if !(4..=12).contains(&length) {
                return None;
            }
            let magnitude = digits(unsigned.get(..length)?)?;
            (
                if negative { -magnitude } else { magnitude },
                unsigned.get(length..)?,
            )
        }
    };
    let (month, day) = (digits(after.get(1..3)?)?, digits(after.get(4..6)?)?);
    if after.get(..1)? != "-" || after.get(3..4)? != "-" {
        return None;
    }
    let rest = after.get(6..)?;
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
    if (years == Years::Asked && year < 1)
        || day < 1
        || day > days_in_month
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let seconds = days * 86_400 + hour * 3600 + minute * 60 + second - offset * 60;
    Some(Timestamp {
        seconds: i64::try_from(seconds).ok()?,
        micros: u32::try_from(micros).ok()?,
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{Day, Timestamp, civil, rfc3339};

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

    /// The text of a timestamp as JSON is what `rfc3339!` made in SQL
    /// (`to_char(.. AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"')`):
    /// six digits of fraction, always, and a `Z`.
    #[test]
    fn a_timestamp_is_written_as_the_text_the_database_made() {
        let table: [(i64, &str); 8] = [
            (0, "1970-01-01T00:00:00.000000Z"),
            (1, "1970-01-01T00:00:00.000001Z"),
            (999_999, "1970-01-01T00:00:00.999999Z"),
            (-1, "1969-12-31T23:59:59.999999Z"),
            (951_782_400_000_000, "2000-02-29T00:00:00.000000Z"),
            (1_795_000_000_123_456, "2026-11-18T11:06:40.123456Z"),
            (1_709_251_199_500_000, "2024-02-29T23:59:59.500000Z"),
            (253_402_300_799_999_999, "9999-12-31T23:59:59.999999Z"),
        ];
        for (micros, text) in table {
            let stamp = Timestamp::from_unix_micros(micros);
            assert_eq!(stamp.text(), text);
            assert_eq!(
                serde_json::to_string(&stamp).ok(),
                Some(format!("\"{text}\""))
            );
            assert_eq!(Timestamp::parse(text), Some(stamp));
        }
        assert_eq!(
            Timestamp::from_unix_micros(1_795_000_000_123_456).day(),
            "2026-11-18"
        );
        // A year past 9999 has the digits it has, as `YYYY` shows it.
        assert_eq!(
            Timestamp::from_unix_seconds(253_402_300_800).text(),
            "10000-01-01T00:00:00.000000Z"
        );
    }

    /// `parse` reads every text `text` writes: the pinned table, the first
    /// year past four digits, Postgres's last year, its first (4713 BC is
    /// year -4712) and the ends of an `i64` of seconds.
    #[test]
    fn every_text_written_is_read_back() {
        let mut stamps: Vec<Timestamp> = [
            0,
            1,
            999_999,
            -1,
            951_782_400_000_000,
            1_795_000_000_123_456,
            1_709_251_199_500_000,
            253_402_300_799_999_999,
        ]
        .into_iter()
        .map(Timestamp::from_unix_micros)
        .collect();
        for text in [
            "10000-01-01T00:00:00.000000Z",
            "294276-12-31T23:59:59.999999Z",
            "-4712-01-01T00:00:00.000000Z",
            "0000-01-01T00:00:00.000000Z",
        ] {
            stamps.extend(Timestamp::parse(text));
        }
        stamps.push(Timestamp::from_unix_seconds(i64::MIN));
        stamps.push(Timestamp::from_unix_seconds(i64::MAX));
        assert_eq!(stamps.len(), 14, "every named text parses");
        for stamp in stamps {
            assert_eq!(
                Timestamp::parse(&stamp.text()),
                Some(stamp),
                "{}",
                stamp.text()
            );
        }
        assert_eq!(
            Timestamp::parse("294276-12-31T23:59:59.999999Z").map(Timestamp::text),
            Some("294276-12-31T23:59:59.999999Z".to_owned())
        );
        // What a person asks for stays four digits and year one or later.
        for refused in [
            "10000-01-01T00:00:00Z",
            "-0001-01-01T00:00:00Z",
            "0000-01-01T00:00:00Z",
            "294276-12-31T23:59:59Z",
        ] {
            assert_eq!(Timestamp::parse_asked(refused), None, "{refused}");
        }
        assert_eq!(
            Timestamp::parse_asked("0001-01-01T00:00:00Z").map(Timestamp::text),
            Some("0001-01-01T00:00:00.000000Z".to_owned())
        );
    }

    #[test]
    fn rfc3339_text_is_read_whole_or_refused() {
        for seconds in [0, -1, 951_782_400, 1_709_251_199, 1_795_000_000] {
            assert_eq!(
                Timestamp::parse(&rfc3339(seconds)),
                Some(Timestamp::from_unix_seconds(seconds))
            );
        }
        assert_eq!(Timestamp::parse("2026-02-29T00:00:00Z"), None);
        assert_eq!(Timestamp::parse("2026-11-21"), None);
        assert_eq!(
            Timestamp::parse("2026-11-21T10:00:05.5+01:00"),
            Timestamp::parse("2026-11-21T09:00:05.5Z")
        );
        assert_eq!(
            Timestamp::parse("2026-11-21T09:00:05.5Z").map(Timestamp::text),
            Some("2026-11-21T09:00:05.500000Z".to_owned())
        );
    }

    #[test]
    fn timestamps_are_ordered_and_moved_by_a_duration() {
        let a = Timestamp::from_unix_micros(-1);
        let b = Timestamp::from_unix_micros(0);
        assert!(a < b);
        assert_eq!(a.until(b), Some(Duration::from_micros(1)));
        assert_eq!(b.until(a), None);
        let c = Timestamp::from_unix_micros(1_500_000);
        assert_eq!(
            c.plus(Duration::from_micros(600_000))
                .map(Timestamp::text)
                .as_deref(),
            Some("1970-01-01T00:00:02.100000Z")
        );
    }

    #[test]
    fn a_configured_length_is_cut_to_whole_seconds_and_at_least_one() {
        use super::whole_seconds;
        for (given, kept) in [
            (Duration::from_millis(1_999), 1),
            (Duration::from_millis(2_000), 2),
            (Duration::from_millis(1), 1),
            (Duration::ZERO, 1),
            (
                Duration::from_secs(86_400) + Duration::from_millis(999),
                86_400,
            ),
        ] {
            assert_eq!(whole_seconds(given), Duration::from_secs(kept), "{given:?}");
        }
    }

    #[test]
    fn an_interval_is_written_as_microseconds_without_days_or_months() {
        use tokio_postgres::types::{ToSql, Type};
        let mut out = bytes::BytesMut::new();
        assert!(
            super::Interval(Duration::from_millis(1_500))
                .to_sql(&Type::INTERVAL, &mut out)
                .is_ok()
        );
        let mut expected = 1_500_000_i64.to_be_bytes().to_vec();
        expected.extend_from_slice(&[0; 8]);
        assert_eq!(&out[..], &expected[..]);
        assert!(
            super::Interval(Duration::MAX)
                .to_sql(&Type::INTERVAL, &mut bytes::BytesMut::new())
                .is_err()
        );
    }

    #[test]
    fn a_timestamp_is_read_from_and_written_to_a_timestamptz() {
        use tokio_postgres::types::{FromSql, ToSql, Type};
        // 2000-01-01T00:00:01.000002Z is 1_000_002 microseconds in Postgres's epoch.
        let raw = 1_000_002_i64.to_be_bytes();
        let read = Timestamp::from_sql(&Type::TIMESTAMPTZ, &raw).ok();
        assert_eq!(read, Some(Timestamp::from_unix_micros(946_684_801_000_002)));
        let mut out = bytes::BytesMut::new();
        assert!(read.is_some_and(|t| t.to_sql(&Type::TIMESTAMPTZ, &mut out).is_ok()));
        assert_eq!(&out[..], &raw[..]);
        // Infinity is an error for a `Timestamp` and `None` for a nullable column.
        for infinite in [i64::MAX, i64::MIN] {
            let raw = infinite.to_be_bytes();
            assert!(Timestamp::from_sql(&Type::TIMESTAMPTZ, &raw).is_err());
            assert_eq!(
                super::Finite::from_sql(&Type::TIMESTAMPTZ, &raw).ok(),
                Some(super::Finite(None))
            );
        }
        assert_eq!(
            super::Finite::from_sql(&Type::TIMESTAMPTZ, &raw).ok(),
            Some(super::Finite(read))
        );
        assert_eq!(
            super::Finite::from_sql_null(&Type::TIMESTAMPTZ).ok(),
            Some(super::Finite(None))
        );
    }

    /// A `date` column is read as the day it holds and written as
    /// `YYYY-MM-DD` (what `to_char(.., 'YYYY-MM-DD')` made of it): the days
    /// are counted from 2000-01-01, a day before it is negative.
    #[test]
    fn a_day_is_read_from_a_date_column_and_written_as_its_text() {
        use tokio_postgres::types::{FromSql, Type};
        let table: [(i32, &str); 6] = [
            (0, "2000-01-01"),
            (-1, "1999-12-31"),
            (59, "2000-02-29"),
            (-10_957, "1970-01-01"),
            (-36_524, "1900-01-01"),
            (9_496, "2025-12-31"),
        ];
        for (days, text) in table {
            let day = Day::from_sql(&Type::DATE, &days.to_be_bytes()).ok();
            assert_eq!(day.map(Day::text).as_deref(), Some(text), "{days} days");
            assert_eq!(
                day.and_then(|d| serde_json::to_string(&d).ok()),
                Some(format!("\"{text}\""))
            );
            // Round trip through the text.
            assert_eq!(Day::parse(text), day, "{text}");
            assert_eq!(
                serde_json::from_str::<Day>(&format!("\"{text}\"")).ok(),
                day
            );
        }
    }

    #[test]
    fn a_day_of_a_leap_year_and_a_day_that_is_none_of_the_calendar() {
        assert!(Day::parse("2024-02-29").is_some());
        for refused in [
            "2023-02-29",
            "2026-13-01",
            "2026-00-10",
            "2026-11-31",
            "2026-1-01",
            "26-11-01",
            "2026-11-011",
            "2026-11-01T00:00:00Z",
            "",
        ] {
            assert_eq!(Day::parse(refused), None, "{refused:?}");
            assert!(serde_json::from_str::<Day>(&format!("{refused:?}")).is_err());
        }
    }

    #[test]
    fn a_date_of_infinity_is_an_error_and_not_a_panic() {
        use tokio_postgres::types::{FromSql, Type};
        for infinite in [i32::MAX, i32::MIN] {
            let error = Day::from_sql(&Type::DATE, &infinite.to_be_bytes());
            assert!(error.is_err(), "{infinite}");
        }
        // A cut-short value is an error as well.
        assert!(Day::from_sql(&Type::DATE, &[0, 1]).is_err());
        assert!(!<Day as FromSql>::accepts(&Type::TIMESTAMPTZ));
    }
}
