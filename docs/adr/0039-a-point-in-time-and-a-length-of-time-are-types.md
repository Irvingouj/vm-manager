---
status: accepted
---

# A point in time is a `Timestamp`, a length of time a `Duration`

Decided by the product owner's goal (one formal mechanism per concern, and a machine check that stops anyone doing it by hand again). How it is applied below is chosen by the agent.

## Why

Counted with `git grep` (text matches, not the structure test's scanner) on `crates/vibe/src` at the base commit `2ef5fab` and on the tree after the work, 2026-11-30:

- A time was made in SQL by hand and read back as text: `rfc3339!` 34 sites before, 0 after (one mention in a comment of `calendar.rs`); `to_timestamp(` 1 before, 0 after; a length of time as a number multiplied into an interval in SQL (`* interval '1 second'`) 13 before, 0 after.
- A point in time or a length of time was a bare number or text: members, variants and parameters named like time (`*_at`, `*_ms`, `*_secs`, `expires`, `ttl`, `lifetime`, `timeout`, `deadline`) typed `i64`, `u64`, `u32` or `String`, 57 matches before, 18 after (the rest are rows of `structure_time.rs`, each with its reason).
- `rfc3339` was written four times as a function (base), one now, in `calendar.rs`; `day_of(&str)` took the day out of a text by slicing and is gone.
- A deadline was `Instant::now() + X` written where it was needed; it is now a function (`resources::read_back_deadline()`).

Nothing held it: a new `expires_at: i64` or `to_char(..)` in a statement compiled and passed review only if somebody noticed.

## Decision

1. The one home is `crates/vibe/src/calendar.rs` (beside `clock.rs`, which reads the system clock and only that; in the module order `clock` < `log` < `calendar`, so `log` keeps `clock::unix_millis` and a `Duration`).
2. `calendar::Timestamp { seconds: i64, micros: u32 }` is `Copy`, ordered and hashed. It is made by `now()`, `from_unix_seconds`, `from_unix_micros`, `parse` and `FromSql` for `timestamptz`; written by `ToSql`, by `Serialize` (the one JSON form, six digits of fraction and a `Z`, byte for byte what `rfc3339!` wrote), by `Display` (equal to `text()`; `main.rs` prints one with `{}`), by `text()` and `day()`. Arithmetic is `until`, `plus`, `civil`, `unix_seconds`, `unix_days`.
3. `Timestamp::parse` reads every text `text()` writes (an optional sign and a year of 4 to 12 digits); `Timestamp::parse_asked` reads what a person asks for and keeps the API's rule for `since` and `until` exactly: four digits of year, year 1 or later. A page or a command echoes the text that was asked, not the normalised one (`LogQuery.since_asked` and `until_asked`; the tool sends the typed text, so the query string on the wire is unchanged).
4. A length of time is `std::time::Duration`. `calendar::Interval(Duration)` binds it as a Postgres `interval` (microseconds, no days or months), and the statement writes `$n::interval` (`now() - $1` with an untyped `$1` is a time taken from a time and fails at run time: a defect of the first version of this work, found by review and then proved against the real program). `calendar::whole_seconds` cuts a configured length to whole seconds with a floor of one second, as the stored expiries were. A seconds flag of a command is a `Duration` through clap's `value_parser` with `.map(Duration::from_secs)`; its range and error text are clap's own, unchanged.
5. `calendar::Seconds(Timestamp)` serializes to the whole second (Storage's `last_modified`, the TLS certificate's validity in the log). `calendar::Finite(Option<Timestamp>)` reads a nullable column where `infinity` and `-infinity` read as none, as `to_char` through SQL gave NULL before; `Option<Timestamp>` cannot, because `Option`'s blanket `FromSql` calls `Timestamp::from_sql`, which refuses infinity (a non-null read of it stays an error).
6. `blackbox/tests/structure_time.rs` holds it, reading the source as a tree: a member, variant member, tuple-struct field or parameter whose name says time (the words are in the file; the noisy ones, `before`, `after`, `epoch`, `valid`, `stamp`, `exp`, count for a number only, except `not_before` and `not_after`) typed as a number or text (`i64`, `u64`, `u32`, `i32`, `i128`, `usize`, `u16`, `f64`, `String`, `str`, `Arc<str>`, `Cow<str>`, through `Option`, `Vec`, references, `Box` and `type` aliases); the system clock outside `clock.rs`; time made or read in SQL text (a string, a `concat!` of strings, a `.sql` file) outside `calendar.rs`; an uncast `+ $n` or `- $n` in a statement that names the clock, a timestamp, an interval, `_at` or `expir…`; unit arithmetic (`86_400`, `3_600`, `1_000_000`) in a function with a time-named binding. Its exceptions are counted rows with a reason each, and they only shrink. The uncast check does not see a bound value used another way, a statement `format!` builds in pieces, or a cast to a type other than the one Rust binds; the black-box files of the sign-in and credential statements run those against Postgres.

## Evidence for keeping the hand calendar

- Read from source (`time` 0.3.55): its year is limited to -9999..9999 (±999999 with `large-dates`), and its `Rfc3339` formatter errors outside years 0 to 9999. Postgres's `timestamptz` reaches year 294276, and Storage's `st_mtime` can be any `i64` of seconds. A `Timestamp` that cannot hold or write a value the database holds would be a new failure on a read path. Not measured: `chrono` (its range is about ±262143 years, from its documentation, not checked here), and how the year is formatted by a live `to_char` beyond the range tested below.
- Run: `calendar::tests::every_text_written_is_read_back` round-trips `text()` and `parse` over the pinned table, year 10000, year 294276, year -4712, year 0, and `i64::MIN` and `i64::MAX` seconds. A throwaway Postgres 18 accepted `ALTER ROLE .. VALID UNTIL '<text>'` for the ISO text with `T` and `Z` (a microsecond instant, years 10000 and 294276) and stored the same instant whether the session's time zone was UTC or America/New_York.
- The hand code is the calendar arithmetic (`civil`, `days_from_civil`), about 100 lines, held by a table of pinned instants and the round trip; nothing else is hand-written.

## What stays as rows

In `structure_time.rs`, at the time of this decision, each with its reason in the file: the API's `since` and `until` query strings and the page's two form fields (text by the contract, read into a `Timestamp` by `parse_asked`), the tool's `--since`, `--until` (text sent unchanged) and `Connected.connected_at` (read leniently as text to show), the log line's `time_ms` and the Operation log's `duration_ms` (integers by the contract; every producer holds a `Duration`), cursors named `before` (an entry number), `dropped_before` (a count), `epoch` (a generation counter), the integers that crossed `main.rs`, `boundary.rs` and `runner/` (4 + 3 + 2 + 1 + the clap lifetimes; gone since 2026-11-30, the clap lifetimes now `Duration`s through `value_parser`), `registry/admin.rs`'s `to_char(p.from_day, 'YYYY-MM-DD')` (a `date`, a day, no type holds one yet) and `own_db_schema.sql`'s `EXTRACT(epoch ..)` (the Change history key, in the tenant's own schema). `structure_errors.rs` allows 5 `Box<dyn Error>` results in `calendar.rs`: `FromSql` and `ToSql` fix that error type.

## Chosen by the agent

- A year below 0 is written with a leading `-` (astronomical numbering: year 0 is 1 BC), four digits at least, so that `parse` reads every text written; Postgres's `YYYY` shows 1 BC and 1 AD alike, and so only a BC date differs from it. No stored data holds one.
- `Finite`, `Seconds`, and the split between `parse` and `parse_asked` (two entry points whose names say which is which).
- `Display` for `Timestamp`, because `main.rs` (not edited here) prints one with `{}`.
- `VALID UNTIL` of the migration role is written from a `Timestamp` read from `clock_timestamp() + $1::interval`.

## Statement texts that changed

- Every statement that bound a `Duration` as an `interval` writes `$n::interval` (13: `oidc/sessions.rs` seven, `oidc/tool.rs` three, `setup.rs`, `tool_credentials.rs` two). Where a length was `$n * interval '1 second'` it is now `$n::interval` with an `Interval` bound (13 sites in all).
- Statements that wrote a time with `rfc3339!("col")` now select the `timestamptz` column and the Rust type writes the same text.
- `own_db/provision.rs` `open_owner`: `SELECT (clock_timestamp() + $1::text::interval)::text AS until` is now `SELECT clock_timestamp() + $1::interval AS until`, and the `VALID UNTIL` literal holds `Timestamp::text` (ISO 8601 with `T` and `Z`) where it held Postgres's own text: the same instant.

Every JSON text of a time or a length, log field, cookie attribute, header, command flag, status and reason is as it was; the black-box files named in the work's report pass.

## Job schedule, 2026-12-13

Chosen by the agent for [Parse Job intervals and occurrence timestamps at the boundary](https://github.com/Irvingouj/vm-manager/issues/144). `jobs::schedule::Every` holds a private `Duration` of 1 through 31,536,000 whole seconds. Tool arguments, JSON and stored rows use the same checked conversion. The API and the existing integer column still carry whole seconds. Omission at submission means one-off, which the listing shows with a null interval. A damaged interval fails a metadata read. Due selection and lease recovery block that Job under the same fence as a damaged name (ADR 0036).

The database clock continues to decide when work is due. The claim and Ingress share the event, including the selected `Timestamp`. When the Request runner hands work to the engine, `Event::wire` writes that instant once as UTC with six fractional digits and a trailing `Z`. The engine gives this Application data to the handler as `scheduledAt`. It has no role in measuring the remaining execution duration (ADR 0024).
