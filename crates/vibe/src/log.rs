//! The program's log: one JSON object per line on standard error, each with
//! `event` and `time_ms` (blackbox/CONTRACT.md, "What the log records per
//! request").
//!
//! A record is written whole, under the standard-error lock, at the moment
//! it is made. So the order of the log is the order things happened in:
//! everything about a request is written before its `request` record, which
//! Ingress writes after the request's context has let go of the request.
//!
//! Writing is synchronous. A record is often made inside Application code's
//! call into the host (a print, a host call), where nothing can be awaited,
//! and the order above depends on it. If whoever reads standard error
//! stops reading, the program stops with it.
//!
//! The local run (`vibe request`) sends the records to a file of the
//! project's local state instead ([`to_file`]): its standard error is the
//! Builder's terminal, and the command prints what matters of them itself.
//! That file is bounded: once what was written into it passes
//! [`MAX_FILE_BYTES`], it is emptied and written again from its start
//! (`vibe dev` runs for days).

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs::File;
use std::io::{Seek, SeekFrom, Write};
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use crate::config::{LogLevel, LogSetting};
use serde::Serialize;
use serde::ser::{SerializeMap, Serializer};
use serde_json::value::RawValue;
use tracing::field::{Field, Visit};
use tracing::span::Attributes;
use tracing::{Event, Id, Level, Metadata, Subscriber};
use tracing_subscriber::layer::{Context, SubscriberExt};
use tracing_subscriber::registry::LookupSpan;
use tracing_subscriber::{Layer, Registry};

/// The name of the field that carries the request a record was made in.
const REQUEST: &str = "request";

/// The most a file of records holds before it is started anew.
pub const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

/// How long after a record the same problem is kept from the program's log
/// (a [`crate::throttle::Throttle`] asked with it).
pub const MENTION_EVERY: Duration = Duration::from_secs(60);

/// How often a record of a problem that lasts is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mention {
    /// At most once in [`MENTION_EVERY`] for the same problem.
    OncePerMinute,
    /// Now, whatever was written before (the start's record, for each).
    Always,
}

impl Mention {
    /// Whether a record is written now, as asked of `said`; marks it when it
    /// is.
    pub fn claim(self, said: &crate::throttle::Throttle) -> bool {
        match self {
            Self::OncePerMinute => said.claim(MENTION_EVERY),
            Self::Always => {
                said.mark();
                true
            }
        }
    }
}

/// A file records go to, and how much is in it.
struct Sink {
    file: File,
    written: u64,
}

impl Sink {
    /// Writes one line; the file started anew first when the line would
    /// take it past [`MAX_FILE_BYTES`].
    fn write(&mut self, line: &str) {
        let size = u64::try_from(line.len())
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        if self.written.saturating_add(size) > MAX_FILE_BYTES {
            let emptied = self
                .file
                .set_len(0)
                .and_then(|()| self.file.seek(SeekFrom::Start(0)));
            if emptied.is_ok() {
                self.written = 0;
            }
        }
        if writeln!(self.file, "{line}").is_ok() {
            self.written = self.written.saturating_add(size);
        }
    }
}

/// Where records go instead of standard error, once set.
static SINK: OnceLock<Mutex<Sink>> = OnceLock::new();

/// From now on, records are written to `file` and not to standard error.
/// Once per process; `false` when a file was set already.
pub fn to_file(file: File) -> bool {
    let written = file.metadata().map_or(0, |m| m.len());
    SINK.set(Mutex::new(Sink { file, written })).is_ok()
}

/// The target of the events [`record`] emits: the one the layer writes.
const TARGET: &str = "vibe::record";

/// How serious a record is: what `VIBE_LOG` is compared with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Severity {
    Error,
    Warn,
    Info,
    Debug,
}

impl Severity {
    fn tracing(self) -> Level {
        match self {
            Self::Error => Level::ERROR,
            Self::Warn => Level::WARN,
            Self::Info => Level::INFO,
            Self::Debug => Level::DEBUG,
        }
    }
}

/// One kind of record: a type whose members are the record's fields, derived
/// `Serialize`, made in the module that has something to say. The event's
/// name and its level are the type's own, so that they cannot disagree.
///
/// A type must serialize as an object (a struct with named members, or an
/// empty one with `{}`); the members `event` and `time_ms` are the log's.
pub trait Record: Serialize {
    /// The event's name.
    const EVENT: &'static str;
    /// The level the record is written at.
    const LEVEL: Severity;
}

/// Declares a kind of record and gives it the [`Record`] trait: the type is
/// the record's fields (derived `Serialize`), the event's name and the level
/// are stated once beside them. The macro expands to a plain `#[derive(Serialize)]`
/// struct and a two-constant `impl Record`; it is kept because some fifty
/// types are made so, and one spelling keeps them alike (`structure_log.rs`
/// reads `= "name", Level {` and `const EVENT` both).
macro_rules! record_type {
    (
        $(#[$meta:meta])*
        $name:ident $(<$life:lifetime>)? = $event:literal, $severity:ident {
            $($(#[$fmeta:meta])* $field:ident: $fty:ty),* $(,)?
        }
    ) => {
        $(#[$meta])*
        #[derive(serde::Serialize)]
        pub(crate) struct $name $(<$life>)? {
            $($(#[$fmeta])* pub(crate) $field: $fty),*
        }

        impl $(<$life>)? $crate::log::Record for $name $(<$life>)? {
            const EVENT: &'static str = $event;
            const LEVEL: $crate::log::Severity = $crate::log::Severity::$severity;
        }
    };
}
pub(crate) use record_type;

/// The fields of a record, by name, in byte order, each as the JSON it is.
type Fields = BTreeMap<String, Box<RawValue>>;

/// `fields` as the members of a record: an object's own, anything else under
/// `value`; when it cannot be written as JSON, the one member `unwritten`
/// says so (the record is never empty and silent).
fn fields_of(fields: &impl Serialize) -> Fields {
    let Ok(text) = serde_json::to_string(fields) else {
        let mut object = Fields::new();
        if let Ok(raw) = RawValue::from_string("\"the fields could not be serialized\"".into()) {
            object.insert("unwritten".into(), raw);
        }
        return object;
    };
    if let Ok(object) = crate::open::read_str::<Fields>(&text) {
        return object;
    }
    let mut object = Fields::new();
    if let Ok(raw) = RawValue::from_string(text) {
        object.insert("value".into(), raw);
    }
    object
}

/// Writes the record `made`, at its own level.
///
/// The record is one `tracing` event of target [`TARGET`] carrying the event's
/// name, `time_ms` (taken here, at the call) and the fields as JSON text. The
/// program's one layer ([`Records`]) writes it, synchronously, before this
/// returns. If another global subscriber was installed first, the line is
/// written directly, the same bytes.
pub fn report<T: Record>(made: &T) {
    record_with(T::EVENT, T::LEVEL.tracing(), fields_of(made), now());
}

/// Writes one record by its event's name, at the level the table says.
/// `fields` is serialized: an object's members are the record's fields,
/// anything else is written under `value`.
///
/// To be removed after #100. Only the code the work on a process per
/// Application owns still names its events (`main.rs`, `runner/`,
/// `engine/`: `structure_log.rs` counts those callers by file and fails on
/// any other); a record of a type is [`report`]ed.
pub fn record(event: &str, fields: impl Serialize) {
    record_with(event, level_of(event), fields_of(&fields), now());
}

/// For the tests of a record's type: the line `made` is written as, with
/// `time_ms` 0, and the level it is written at, pinned against the text the
/// by-name code wrote before the type was made (keys in byte order).
#[cfg(test)]
pub(crate) fn pin<T: Record>(made: &T, level: Severity, line: &str) {
    assert_eq!(T::LEVEL, level, "the level of {}", T::EVENT);
    assert_eq!(
        assemble(T::EVENT, 0, &fields_of(made)).as_deref(),
        Some(line),
        "the line of {}",
        T::EVENT
    );
}

/// A record with its level and the moment given.
fn record_with(event: &str, level: Level, object: Fields, time: Duration) {
    let mut holder = Some(object);
    if install() {
        // The map goes to the layer through this thread's slot, not as text:
        // the layer runs on this thread before `emit` returns. A slot that is
        // taken (a record made from inside the writer) is not used.
        FIELDS
            .try_with(|slot| {
                if let Ok(mut slot) = slot.try_borrow_mut()
                    && slot.is_none()
                {
                    *slot = holder.take();
                }
            })
            .ok();
        if holder.is_none() {
            emit(level, event, time);
            // Whatever the layer did not take (another thread-local
            // subscriber was in charge) does not stay for the next record.
            FIELDS
                .try_with(|slot| slot.try_borrow_mut().map(|mut s| s.take()).ok())
                .ok();
            return;
        }
    }
    if let Some(object) = holder {
        write_direct(event, time, &object);
    }
}

fn write_direct(event: &str, time: Duration, object: &Fields) {
    if let Some(line) = assemble(event, millis(time), object) {
        write_line(&line);
    }
}

thread_local! {
    /// The fields of the record being made on this thread, for the layer.
    static FIELDS: RefCell<Option<Fields>> = const { RefCell::new(None) };
}

/// The records that are written whatever `VIBE_LOG` says.
fn always_written(event: &str) -> bool {
    matches!(event, "listening" | "log-level-unreadable")
}

/// What `VIBE_LOG` says (read once by `crate::config`): the least level
/// written, and the value that was none of the four (the record about it is
/// made once the layer is in). Unset: everything, `debug`.
fn least_level(setting: LogSetting) -> (Level, Option<String>) {
    let level = match setting.least {
        LogLevel::Error => Level::ERROR,
        LogLevel::Warn => Level::WARN,
        LogLevel::Info => Level::INFO,
        LogLevel::Debug => Level::DEBUG,
    };
    (level, setting.unreadable)
}

/// The value of `VIBE_LOG` that could not be read, until its record is made.
static UNREADABLE: Mutex<Option<String>> = Mutex::new(None);

/// Installs the program's subscriber as the process's global default, once.
/// `false` when another global default was there first; records are then
/// written directly. Called by the first [`record`]; a tool process, which
/// writes records only before (and not at all after) it sets a file, gets the
/// same output as before.
///
/// The least level written is read from `VIBE_LOG` here (not a secret). A
/// value that is none of the four is told by one `log-level-unreadable`
/// record, made after the subscriber is in place.
pub fn install() -> bool {
    static INSTALLED: OnceLock<bool> = OnceLock::new();
    let installed = *INSTALLED.get_or_init(|| {
        let (least, unreadable) = least_level(crate::config::settings().log.clone());
        *UNREADABLE.lock().unwrap_or_else(PoisonError::into_inner) = unreadable;
        let subscriber = Registry::default().with(Records::new(write_line, least));
        tracing::subscriber::set_global_default(subscriber).is_ok()
    });
    // Outside `get_or_init`: the record below comes back to `install`.
    let unreadable = UNREADABLE
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take();
    if let Some(given) = unreadable {
        report(&LevelUnreadable {
            given: &given,
            taken: "debug",
        });
    }
    installed
}

record_type! {
    /// The value of `VIBE_LOG` was none of the four levels.
    LevelUnreadable<'a> = "log-level-unreadable", Warn { given: &'a str, taken: &'a str }
}

/// The span a request is served in: records made inside it (on this task,
/// across awaits when the future is wrapped with
/// [`tracing::Instrument::instrument`]) carry `request` with `id`.
pub fn request_span(id: &str) -> tracing::Span {
    tracing::info_span!(target: TARGET, "request", request = id)
}

/// What the `request` record of a request says of who asked, for every
/// surface that routes with axum (the API's gate, the Dashboard's and the
/// sign-in address's): set once a User is known (also when the request is
/// refused later), read when the record is written (crate::hosts, the one
/// layer that writes it).
#[derive(Debug, Default)]
pub struct RequestFacts {
    user: OnceLock<String>,
}

impl RequestFacts {
    /// The id of the User who asked, once known.
    pub fn user(&self) -> Option<&str> {
        self.user.get().map(String::as_str)
    }

    /// Notes the User. A second is never found for one request, and the
    /// first stays if one were.
    pub fn know_user(&self, id: &str) {
        // Once a request, for its record: a copy of the id.
        self.user.get_or_init(|| id.to_owned());
    }
}

/// The level of a record made by name ([`record`]), from its event name:
/// the table of the events the callers of [`record`] write, and no others.
/// Those callers are `main.rs`, `runner/`, and `engine/`, which the work on
/// a process per Application (#100) is changing; `structure_log.rs` counts
/// them by file and fails on any other. A name not in the table is INFO. A
/// record of a type has its level in the type ([`Record::LEVEL`]). This table
/// goes with [`record`], after #100.
fn level_of(event: &str) -> Level {
    match event {
        // `runner/mod.rs`, `engine/mod.rs`.
        "engine-failed" | "uncaught" => Level::ERROR,
        // `main.rs`.
        "storage-root-unusable" | "postgres-version-unsupported" | "oidc-connection-unusable" => {
            Level::WARN
        }
        // `main.rs`, `runner/host.rs`, `runner/mod.rs`.
        "listening" | "host-call" | "printed" => Level::INFO,
        // A name that is in none of the rows (a new type is a type).
        _ => Level::INFO,
    }
}

/// Emits one record as a `tracing` event. The macro needs a constant level,
/// hence one call per level.
fn emit(level: Level, event: &str, time: Duration) {
    let time_ms = millis(time);
    macro_rules! at {
        ($level:expr) => {
            tracing::event!(target: TARGET, $level, time_ms, event)
        };
    }
    match level {
        Level::ERROR => at!(Level::ERROR),
        Level::WARN => at!(Level::WARN),
        Level::INFO => at!(Level::INFO),
        Level::DEBUG => at!(Level::DEBUG),
        Level::TRACE => at!(Level::TRACE),
    }
}

/// The parts of a record's line: `fields` is the object, sorted; `event` and `time_ms` are put in their
/// place among the keys, replacing keys of the same name.
struct Line<'a> {
    event: &'a str,
    time_ms: u64,
    fields: &'a Fields,
}

impl Serialize for Line<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let own = |key: &str| key == "event" || key == "time_ms";
        let count = self.fields.keys().filter(|key| !own(key)).count() + 2;
        let mut map = serializer.serialize_map(Some(count))?;
        let mut event_due = true;
        let mut time_due = true;
        for (key, value) in self.fields.iter().filter(|(key, _)| !own(key)) {
            if event_due && "event" < key.as_str() {
                map.serialize_entry("event", self.event)?;
                event_due = false;
            }
            if time_due && "time_ms" < key.as_str() {
                map.serialize_entry("time_ms", &self.time_ms)?;
                time_due = false;
            }
            map.serialize_entry(key, value)?;
        }
        if event_due {
            map.serialize_entry("event", self.event)?;
        }
        if time_due {
            map.serialize_entry("time_ms", &self.time_ms)?;
        }
        map.end()
    }
}

/// The line of a record: the fields' object with `event` and `time_ms`, keys
/// in byte order, written in one pass.
fn assemble(event: &str, time_ms: u64, fields: &Fields) -> Option<String> {
    serde_json::to_string(&Line {
        event,
        time_ms,
        fields,
    })
    .ok()
}

/// Writes one line: to the file when there is one, else to standard error,
/// whole and flushed under its lock.
fn write_line(line: &str) {
    if let Some(file) = SINK.get() {
        // Held for this one write, never across an await.
        file.lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write(line);
        return;
    }
    let mut err = std::io::stderr().lock();
    // A log that cannot be written is not worth stopping the program for.
    writeln!(err, "{line}").and_then(|()| err.flush()).ok();
}

/// Reads a `vibe::record` event: `time_ms` comes first, then `event`, the
/// order [`emit`] writes them in, so the line is assembled when the name is
/// seen, without copying it.
struct Taken<'a> {
    /// Whether the record's level is one that is written.
    level_written: bool,
    /// The id of the request the record is made in, when it is.
    request: Option<&'a str>,
    time_ms: Option<u64>,
    line: Option<String>,
}

impl Visit for Taken<'_> {
    fn record_u64(&mut self, field: &Field, value: u64) {
        if field.name() == "time_ms" {
            self.time_ms = Some(value);
        }
    }

    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() != "event" {
            return;
        }
        let Some(time_ms) = self.time_ms else {
            return;
        };
        if !self.level_written && !always_written(value) {
            return;
        }
        // The fields `record` left for this event, if any. An event made some
        // other way is written from its tracing fields alone.
        let mut fields = FIELDS
            .try_with(|slot| slot.try_borrow_mut().ok().and_then(|mut s| s.take()))
            .ok()
            .flatten()
            .unwrap_or_default();
        if let Some(request) = self.request {
            // A record that has a `request` of its own keeps it.
            if !fields.contains_key(REQUEST)
                && let Ok(id) = serde_json::value::to_raw_value(request)
            {
                fields.insert(REQUEST.into(), id);
            }
        }
        self.line = assemble(value, time_ms, &fields);
    }

    fn record_debug(&mut self, _field: &Field, _value: &dyn std::fmt::Debug) {}
}

/// The id a request span holds, kept in the span's extensions.
struct RequestId(String);

/// Reads the `request` field of a span.
struct TakenId(Option<String>);

impl Visit for TakenId {
    fn record_str(&mut self, field: &Field, value: &str) {
        if field.name() == REQUEST {
            self.0 = Some(value.to_owned());
        }
    }

    fn record_debug(&mut self, _field: &Field, _value: &dyn std::fmt::Debug) {}
}

/// The program's one layer. For an event of target [`TARGET`] whose level is
/// at least `least` (or that is always written) it assembles the record's
/// line and hands it to `write`, on the emitting thread, before the event
/// returns: no queue, no thread, no record dropped. A record made inside a
/// request span gets the span's `request`.
struct Records<W> {
    write: W,
    /// The least level written; `ERROR` is the most severe.
    least: Level,
}

impl<W> Records<W> {
    fn new(write: W, least: Level) -> Self {
        Self { write, least }
    }
}

impl<S, W> Layer<S> for Records<W>
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    W: Fn(&str) + 'static,
{
    fn enabled(&self, metadata: &Metadata<'_>, _cx: Context<'_, S>) -> bool {
        // Nothing but our own records and spans is written in this batch. The
        // level is judged in `on_event`: a span is never hidden (the id
        // must reach the errors), and `listening` is written at any level.
        metadata.target() == TARGET
    }

    fn on_new_span(&self, attributes: &Attributes<'_>, id: &Id, cx: Context<'_, S>) {
        if attributes.metadata().target() != TARGET {
            return;
        }
        let mut taken = TakenId(None);
        attributes.record(&mut taken);
        if let (Some(request), Some(span)) = (taken.0, cx.span(id)) {
            span.extensions_mut().insert(RequestId(request));
        }
    }

    fn on_event(&self, event: &Event<'_>, cx: Context<'_, S>) {
        if event.metadata().target() != TARGET {
            // Where a later batch formats the events of dependencies.
            return;
        }
        // The innermost span of the event's scope that holds a request id.
        let scope = cx.event_scope(event);
        let held = scope.and_then(|spans| {
            spans
                .into_iter()
                // A copy of the 36-byte id, once per record made inside a
                // request: the span's extensions cannot be borrowed past
                // this closure.
                .find_map(|span| span.extensions().get::<RequestId>().map(|r| r.0.clone()))
        });
        let mut taken = Taken {
            level_written: *event.metadata().level() <= self.least,
            request: held.as_deref(),
            time_ms: None,
            line: None,
        };
        event.record(&mut taken);
        if let Some(line) = taken.line {
            (self.write)(&line);
        }
    }
}

/// The time since the Unix epoch. A record cannot fail and nothing is decided
/// on its time, so a clock that cannot be read writes `0`.
fn now() -> Duration {
    Duration::from_millis(crate::clock::unix_millis().unwrap_or(0))
}

/// The whole milliseconds of `time`: the log's integer `time_ms`.
fn millis(time: Duration) -> u64 {
    u64::try_from(time.as_millis()).unwrap_or(u64::MAX)
}

/// Runs `body` with a subscriber of the program's layer writing into the
/// returned lines, for this thread only (a test of what a layer records
/// builds its own current-thread runtime inside `body`).
#[cfg(test)]
pub(crate) fn captured_in_tests(body: impl FnOnce()) -> Vec<String> {
    let lines: std::sync::Arc<Mutex<Vec<String>>> = std::sync::Arc::default();
    let into = std::sync::Arc::clone(&lines);
    let subscriber = Registry::default().with(Records::new(
        move |line: &str| {
            into.lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(line.to_owned());
        },
        Level::DEBUG,
    ));
    tracing::subscriber::with_default(subscriber, body);
    let taken = lines.lock().unwrap_or_else(PoisonError::into_inner);
    taken.clone()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use serde_json::{Map, Value, json};

    use super::*;

    /// A record by its name, with the moment given: the front door the
    /// tests of the bytes go through.
    #[expect(
        clippy::needless_pass_by_value,
        reason = "the tests hand it the `json!` they built, as the old front door took it"
    )]
    fn record_at(event: &str, fields: Value, time_ms: u64) {
        let level = if event == "project-looked-at" {
            Level::DEBUG
        } else {
            level_of(event)
        };
        record_with(
            event,
            level,
            fields_of(&fields),
            Duration::from_millis(time_ms),
        );
    }

    /// The line as it was built before the log moved onto `tracing`
    /// (`git show HEAD:crates/vibe/src/log.rs`), with the moment given.
    fn old_line(event: &str, fields: Value, time_ms: u64) -> String {
        let mut object = match fields {
            Value::Object(object) => object,
            other => {
                let mut object = Map::new();
                object.insert("value".into(), other);
                object
            }
        };
        object.insert("event".into(), event.into());
        object.insert("time_ms".into(), time_ms.into());
        Value::Object(object).to_string()
    }

    type Lines = Arc<Mutex<Vec<String>>>;

    /// Runs `body` with a subscriber of the program's layer writing into
    /// the returned lines, for this thread only.
    fn captured(body: impl FnOnce()) -> Vec<String> {
        super::captured_in_tests(body)
    }

    fn samples() -> Vec<(&'static str, Value)> {
        vec![
            (
                "listening",
                json!({ "address": "127.0.0.1:8080", "stand_in_sign_in": false }),
            ),
            (
                "request",
                json!({
                    "request": "6f1c0a52-1f5e-4a86-8a0d-6a0b6a1d3a11",
                    "application": "shop", "version": 3, "user": null,
                    "method": "GET", "path": "/a/b?c=d", "status": 200, "micros": 1534,
                }),
            ),
            (
                "contributors-changed",
                json!({
                    "application": "shop", "by": "u1",
                    "added": [{ "user": "u2", "access": "write" }, { "user": "u3", "access": "read" }],
                    "removed": [],
                }),
            ),
            (
                "printed",
                json!({ "message": "line one\nline \"two\"\t\\ \u{1}\u{1f}", "request": "r" }),
            ),
            (
                "printed",
                json!({ "message": "héllo wörld 日本語 \u{1f600} \u{2028}" }),
            ),
            ("empty", json!({})),
            (
                "big",
                json!({ "a": u64::MAX, "b": i64::MIN, "c": 9_007_199_254_740_993_u64 }),
            ),
            (
                "floats",
                json!({ "a": 1.5, "b": -0.0, "c": 1e300, "d": 0.1, "e": 123_456_789.123_456_79_f64 }),
            ),
            (
                "capture-changed-outside",
                json!({ "tables": ["b", "a", "c"], "nested": { "z": 1, "a": { "y": [1, { "q": 2, "p": 3 }] } } }),
            ),
            (
                "keys-sorted",
                json!({ "zeta": 1, "alpha": 2, "Mid": 3, "_u": 4, "é": 5, "~": 6 }),
            ),
            (
                "own-keys-replaced",
                json!({ "event": "other", "time_ms": "no", "a": 1 }),
            ),
            (
                "own-keys-between",
                json!({ "a": 1, "event_": 2, "time": 3, "time_ms_": 4, "zz": 5 }),
            ),
            (
                "key-with-escapes",
                json!({ "a\"b": 1, "c\\d": 2, "e\nf": 3 }),
            ),
            ("not-an-object-string", json!("just text")),
            ("not-an-object-array", json!([1, 2, { "a": 3 }])),
            (
                "host-call",
                json!({ "request": "r", "host": "db.internal", "reason": null, "bool": true }),
            ),
        ]
    }

    #[test]
    fn the_layer_writes_the_bytes_the_old_record_built() {
        for time_ms in [0, 1_700_000_000_123, u64::MAX] {
            for (event, fields) in samples() {
                let expected = old_line(event, fields.clone(), time_ms);
                let got = captured(|| record_at(event, fields, time_ms));
                assert_eq!(got, vec![expected], "record {event}");
            }
        }
    }

    #[test]
    fn the_direct_path_writes_the_same_bytes() {
        for (event, fields) in samples() {
            let expected = old_line(event, fields.clone(), 42);
            let fields = fields_of(&fields);
            assert_eq!(assemble(event, 42, &fields), Some(expected), "{event}");
        }
    }

    #[test]
    fn two_threads_make_whole_lines() {
        let lines: Lines = Arc::default();
        let dispatch = |lines: &Lines| {
            let into = Arc::clone(lines);
            tracing::Dispatch::new(Registry::default().with(Records::new(
                move |line: &str| {
                    into.lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(line.to_owned());
                },
                Level::DEBUG,
            )))
        };
        let threads: Vec<_> = (0..2_u64)
            .map(|thread| {
                let dispatch = dispatch(&lines);
                std::thread::spawn(move || {
                    tracing::dispatcher::with_default(&dispatch, || {
                        for n in 0..1_000_u64 {
                            record_at(
                                "request",
                                json!({ "thread": thread, "n": n, "path": "/a\"b" }),
                                n,
                            );
                        }
                    });
                })
            })
            .collect();
        for handle in threads {
            assert!(handle.join().is_ok());
        }
        let mut got = lines.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let mut expected: Vec<String> = (0..2_u64)
            .flat_map(|thread| {
                (0..1_000_u64).map(move |n| {
                    old_line(
                        "request",
                        json!({ "thread": thread, "n": n, "path": "/a\"b" }),
                        n,
                    )
                })
            })
            .collect();
        got.sort();
        expected.sort();
        assert_eq!(got.len(), 2_000);
        assert_eq!(got, expected);
    }

    #[test]
    fn an_event_without_fields_is_written_from_its_own() {
        let got = captured(|| {
            tracing::info!(target: "vibe::record", time_ms = 5_u64, event = "bare");
        });
        assert_eq!(got, vec![old_line("bare", json!({}), 5)]);
    }

    #[test]
    fn an_event_of_another_target_writes_nothing() {
        let got = captured(|| {
            tracing::warn!(target: "rustls", "something");
            tracing::error!(target: "vibe::elsewhere", line = "{}", "x");
            tracing::info!("no target of ours");
        });
        assert!(got.is_empty(), "{got:?}");
    }

    #[test]
    fn records_come_out_in_the_order_they_were_made() {
        let got = captured(|| {
            for n in 0..200 {
                let level_event = [
                    "uncaught",
                    "storage-root-unusable",
                    "request",
                    "project-looked-at",
                ][n % 4];
                record_at(level_event, json!({ "n": n }), 7);
            }
        });
        let numbers: Vec<u64> = got
            .iter()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok()?["n"].as_u64())
            .collect();
        assert_eq!(numbers, (0..200).collect::<Vec<u64>>());
    }

    #[test]
    fn each_event_has_its_table_level() {
        assert_eq!(level_of("uncaught"), Level::ERROR);
        assert_eq!(level_of("storage-root-unusable"), Level::WARN);
        assert_eq!(level_of("listening"), Level::INFO);
        assert_eq!(level_of("a-name-nobody-listed"), Level::INFO);
    }

    record_type! {
        /// A record of a type, for the tests.
        Sample<'a> = "sample-recorded", Error {
            resource: &'a str,
            problem: &'a str,
            #[serde(skip_serializing_if = "Option::is_none")]
            more: Option<u64>,
        }
    }

    #[test]
    fn a_record_of_a_type_is_written_with_its_name_and_level() {
        let made = Sample {
            resource: "files",
            problem: "gone",
            more: None,
        };
        assert_eq!(<Sample as Record>::EVENT, "sample-recorded");
        assert_eq!(<Sample as Record>::LEVEL, Severity::Error);
        let got = captured(|| report_at(&made, 8));
        assert_eq!(
            got,
            vec![old_line(
                "sample-recorded",
                json!({ "resource": "files", "problem": "gone" }),
                8
            )]
        );
        let got = captured_at(Level::ERROR, || {
            report_at(
                &Sample {
                    resource: "r",
                    problem: "p",
                    more: Some(2),
                },
                9,
            );
        });
        assert_eq!(
            got,
            vec![old_line(
                "sample-recorded",
                json!({ "resource": "r", "problem": "p", "more": 2 }),
                9
            )]
        );
        assert_eq!(Severity::Warn.tracing(), Level::WARN);
        assert_eq!(Severity::Info.tracing(), Level::INFO);
        assert_eq!(Severity::Debug.tracing(), Level::DEBUG);
    }

    fn report_at<T: Record>(made: &T, time_ms: u64) {
        record_with(
            <T as Record>::EVENT,
            <T as Record>::LEVEL.tracing(),
            fields_of(made),
            Duration::from_millis(time_ms),
        );
    }

    /// Runs `body` with a layer of the least level given.
    fn captured_at(least: Level, body: impl FnOnce()) -> Vec<String> {
        let lines: Lines = Arc::default();
        let into = Arc::clone(&lines);
        let subscriber = Registry::default().with(Records::new(
            move |line: &str| {
                into.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(line.to_owned());
            },
            least,
        ));
        tracing::subscriber::with_default(subscriber, body);
        let taken = lines.lock().unwrap_or_else(PoisonError::into_inner);
        taken.clone()
    }

    #[test]
    fn inside_a_request_span_the_record_gets_the_request() {
        let got = captured(|| {
            let span = request_span("abc");
            let _entered = span.enter();
            record_at("grant-set", json!({ "application": "shop" }), 9);
        });
        let expected = old_line(
            "grant-set",
            json!({ "application": "shop", "request": "abc" }),
            9,
        );
        assert_eq!(got, vec![expected]);
    }

    #[test]
    fn a_record_with_its_own_request_keeps_it_and_is_written_once() {
        let got = captured(|| {
            let span = request_span("from-span");
            let _entered = span.enter();
            record_at("printed", json!({ "request": "own", "message": "m" }), 9);
        });
        assert_eq!(
            got,
            vec![old_line(
                "printed",
                json!({ "request": "own", "message": "m" }),
                9
            )]
        );
    }

    #[test]
    fn outside_the_span_a_record_is_the_old_bytes() {
        let got = captured(|| {
            let span = request_span("abc");
            span.in_scope(|| {});
            record_at("grant-set", json!({ "a": 1 }), 9);
        });
        assert_eq!(got, vec![old_line("grant-set", json!({ "a": 1 }), 9)]);
    }

    #[test]
    fn the_span_is_carried_across_awaits() {
        use tracing::Instrument;
        let lines: Lines = Arc::default();
        let into = Arc::clone(&lines);
        let dispatch = tracing::Dispatch::new(Registry::default().with(Records::new(
            move |line: &str| {
                into.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(line.to_owned());
            },
            Level::DEBUG,
        )));
        tracing::dispatcher::with_default(&dispatch, || {
            let runtime = tokio::runtime::Builder::new_current_thread().build();
            let Ok(runtime) = runtime else {
                return;
            };
            runtime.block_on(async {
                let work = async {
                    tokio::task::yield_now().await;
                    record_at("grant-set", json!({}), 1);
                }
                .instrument(request_span("r1"));
                work.await;
                record_at("grant-set", json!({}), 2);
            });
        });
        let got = lines.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(
            got,
            vec![
                old_line("grant-set", json!({ "request": "r1" }), 1),
                old_line("grant-set", json!({}), 2)
            ]
        );
    }

    #[test]
    fn the_level_filter_at_each_of_the_four_levels() {
        let events = [
            "uncaught",
            "storage-root-unusable",
            "request",
            "project-looked-at",
            "listening",
        ];
        let written = |least: Level| -> Vec<&str> {
            let got = captured_at(least, || {
                for event in events {
                    record_at(event, json!({}), 1);
                }
            });
            events
                .iter()
                .copied()
                .filter(|event| {
                    got.iter()
                        .any(|l| l.contains(&format!("\"event\":\"{event}\"")))
                })
                .collect()
        };
        assert_eq!(written(Level::ERROR), vec!["uncaught", "listening"]);
        assert_eq!(
            written(Level::WARN),
            vec!["uncaught", "storage-root-unusable", "listening"]
        );
        assert_eq!(
            written(Level::INFO),
            vec!["uncaught", "storage-root-unusable", "request", "listening"]
        );
        assert_eq!(written(Level::DEBUG), events.to_vec());
    }

    #[test]
    fn the_variable_is_read_as_the_contract_says() {
        use std::ffi::OsStr;
        for (given, level) in [
            ("error", Level::ERROR),
            ("warn", Level::WARN),
            ("info", Level::INFO),
            ("debug", Level::DEBUG),
        ] {
            assert_eq!(
                least_level(LogSetting::read(Some(OsStr::new(given)))),
                (level, None)
            );
        }
        assert_eq!(least_level(LogSetting::read(None)), (Level::DEBUG, None));
        assert_eq!(
            least_level(LogSetting::read(Some(OsStr::new("loud")))),
            (Level::DEBUG, Some("loud".to_owned()))
        );
        assert_eq!(
            least_level(LogSetting::read(Some(OsStr::new("")))),
            (Level::DEBUG, Some(String::new()))
        );
    }

    #[test]
    fn the_unreadable_record_is_written_at_any_level() {
        let got = captured_at(Level::ERROR, || {
            record_at(
                "log-level-unreadable",
                json!({ "given": "loud", "taken": "debug" }),
                3,
            );
        });
        assert_eq!(
            got,
            vec![old_line(
                "log-level-unreadable",
                json!({ "given": "loud", "taken": "debug" }),
                3
            )]
        );
    }

    /// Cost of a record, old path against new, into a sink that discards:
    /// `cargo test -p vibe --lib --release -- --ignored cost --nocapture`.
    #[test]
    #[ignore = "a measurement, not a check"]
    fn cost_of_a_record_old_and_new() {
        const N: u32 = 200_000;
        let discard = |line: &str| {
            std::hint::black_box(line.len());
        };
        let fields = || {
            json!({
                "request": "6f1c0a52-1f5e-4a86-8a0d-6a0b6a1d3a11", "application": "shop",
                "version": 3, "user": "u1", "method": "GET", "path": "/a/b", "status": 200,
            })
        };
        for round in 0..2 {
            let started = Instant::now();
            for _ in 0..N {
                discard(&old_line("request", fields(), millis(now())));
            }
            let old = started.elapsed();
            let started = Instant::now();
            tracing::subscriber::with_default(
                Registry::default().with(Records::new(discard, Level::DEBUG)),
                || {
                    for _ in 0..N {
                        record_at("request", fields(), millis(now()));
                    }
                },
            );
            let new = started.elapsed();
            let per = |d: Duration| d.as_nanos() / u128::from(N);
            println!(
                "round {round}: old {} ns/record, new {} ns/record",
                per(old),
                per(new)
            );
        }
    }
}
