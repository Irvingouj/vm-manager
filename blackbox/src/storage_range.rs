//! What the tests of reading part of a file and reading on a condition
//! share (CONTRACT.md, "Storage: Reading part of a file, and reading on a
//! condition"; ticket: Storage: read a file by range, and answer a
//! browser's Range request without reading the whole file):
//!
//! - files of known bytes ([`pattern`]) and the program with the fixture project `fixtures/sdk/files` installed
//!   ([`ranged`], [`crate::storage::sdk_files`]);
//! - [`sdk_get`], a request to the fixture's route `/read` (one `get` with
//!   options through the SDK) and what it answered ([`Read`]);
//! - [`raw_get`], a `storage.get` through the raw interface with these
//!   arguments, the body read by the fixture `storage-stream-read.js`;
//! - the entry of the one operation a request made ([`only_entry`]) and the
//!   statement that entry must have ([`statement_for`]).

use serde_json::{Value, json};

use crate::http::{Response, User, form_encode};
use crate::people::wanda;
use crate::storage::{FILE_WRITERS, MARKETING, STREAM_READ, Storage, b64, sdk_files};

/// The Application `fixtures/sdk/files` is: its Manifest's name.
pub const APP: &str = "sdk-files";

/// The Storage Resource of the fixture that is declared at `read`.
pub const ARCHIVE: &str = "archive";

/// `len` bytes that tell where they are: the byte at `i` is `i % 251`
/// (251 is prime, so no range of up to 251 bytes repeats inside the file).
pub fn pattern(len: usize) -> Vec<u8> {
    (0..len)
        .map(|i| u8::try_from(i % 251).unwrap_or_default())
        .collect()
}

/// The program with the stream fixtures, `marketing` and `archive`, and the
/// fixture project `fixtures/sdk/files` installed.
pub fn ranged() -> Storage {
    sdk_files()
}

/// What the fixture's `/read` answered.
#[derive(Debug)]
pub struct Read {
    pub response: Response,
    /// The `resolved` member of the answer: `{ kind: "null" }`, `{ kind:
    /// "file", info, range, bytesB64 }` or `{ kind: "unserved", info,
    /// notServed }`; null when the call rejected.
    pub resolved: Value,
    /// The `error` member of the answer (a described `PlatformError` or
    /// `TypeError`): null when the call resolved.
    pub error: Value,
}

impl Read {
    /// The bytes of a `file` answer.
    pub fn bytes(&self) -> Vec<u8> {
        use base64::Engine as _;
        let text = self.resolved["bytesB64"].as_str().unwrap_or_default();
        base64::engine::general_purpose::STANDARD
            .decode(text)
            .unwrap_or_default()
    }

    /// The `range` of a `file` answer as (offset, length).
    pub fn range(&self) -> (Option<u64>, Option<u64>) {
        (
            self.resolved["range"]["offset"].as_u64(),
            self.resolved["range"]["length"].as_u64(),
        )
    }

    /// The `info` of the answer.
    pub fn info(&self) -> &Value {
        &self.resolved["info"]
    }
}

/// `GET /read?key=<key>&<query>` of the fixture project as `user`, with
/// these request headers; fails the test unless the answer is `200` with
/// JSON.
pub fn sdk_get(
    s: &Storage,
    user: &User,
    key: &str,
    query: &[(&str, &str)],
    headers: &[(&str, &str)],
) -> Read {
    let mut target = format!("/read?key={}", form_encode(key));
    for (name, value) in query {
        target.push_str(&format!("&{name}={}", form_encode(value)));
    }
    let mut request = s.vm.request(APP, &target).as_user(user);
    for (name, value) in headers {
        request = request.header(name, value);
    }
    let response = request.timeout(crate::sdk::SDK_REQUEST_TIMEOUT).send();
    if response.status != 200 {
        s.vm.fail(&format!(
            "expected `200` with JSON from {APP} for GET {target}, got\n{}",
            response.describe()
        ));
    }
    let json = response.json();
    Read {
        resolved: json["resolved"].clone(),
        error: json["error"].clone(),
        response,
    }
}

/// An explicit `range` of `/read`: `{ offset, length }` as the query says it
/// (`None` leaves the member out).
pub fn explicit(
    offset: Option<u64>,
    length: Option<u64>,
    suffix: Option<u64>,
) -> Vec<(String, String)> {
    let mut query = vec![("range".to_owned(), "explicit".to_owned())];
    for (name, value) in [("offset", offset), ("length", length), ("suffix", suffix)] {
        if let Some(value) = value {
            query.push((name.to_owned(), value.to_string()));
        }
    }
    query
}

/// [`sdk_get`] as `wanda` of `FILE_WRITERS` of `key` on [`MARKETING`] with this query given
/// as owned pairs.
pub fn sdk_get_owned(
    s: &Storage,
    key: &str,
    query: &[(String, String)],
    headers: &[(&str, &str)],
) -> Read {
    let borrowed: Vec<(&str, &str)> = query
        .iter()
        .map(|(n, v)| (n.as_str(), v.as_str()))
        .collect();
    sdk_get(
        s,
        &wanda().in_groups(&[FILE_WRITERS]),
        key,
        &borrowed,
        headers,
    )
}

/// A `storage.get` of `key` on [`MARKETING`] as `wanda` of `FILE_WRITERS` through the raw
/// fixture, with these arguments (`range`, `only_if`) beside `resource`
/// and `key`, the body read to its end and its bytes in the answer: the
/// fixture's `{ answer: { ok, hasBody, isStream, read, bytesB64 } }`, or
/// `{ answer: { error } }` or `{ answer: { threw } }`.
pub fn raw_get(s: &Storage, key: &str, arguments: &Value) -> Value {
    let mut body = json!({ "resource": MARKETING, "key": key, "bytes": true });
    if let (Some(into), Some(from)) = (body.as_object_mut(), arguments.as_object()) {
        for (name, value) in from {
            into.insert(name.clone(), value.clone());
        }
    }
    let (_, answer) = s.post(
        &wanda().in_groups(&[FILE_WRITERS]),
        STREAM_READ,
        "/read-with",
        &body,
    );
    answer["answer"].clone()
}

/// The bytes of a [`raw_get`] answer that has a body.
pub fn raw_bytes(answer: &Value) -> Vec<u8> {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD
        .decode(answer["bytesB64"].as_str().unwrap_or_default())
        .unwrap_or_default()
}

/// Fails unless `answer` (a [`raw_get`]) read `bytes` of a file of `size`
/// bytes, as the range `offset`, `length`, with a body that is a stream of
/// exactly those bytes.
pub fn assert_raw_range(
    answer: &Value,
    bytes: &[u8],
    size: usize,
    offset: usize,
    length: usize,
    context: &str,
) {
    assert!(
        answer["ok"].is_object() && answer["hasBody"] == json!(true),
        "{context}: expected {{ ok: <metadata and a body> }}, got {answer}"
    );
    assert_eq!(
        answer["ok"]["size"],
        json!(size),
        "{context}: the file's whole size: {answer}"
    );
    assert_eq!(
        answer["ok"]["range"],
        json!({ "offset": offset, "length": length }),
        "{context}: the range read: {answer}"
    );
    assert_eq!(answer["isStream"], json!(true), "{context}: {answer}");
    assert_eq!(
        answer["read"]["length"],
        json!(length),
        "{context}: the body must end after exactly range.length bytes: {answer}"
    );
    assert_eq!(
        raw_bytes(answer),
        bytes.get(offset..offset + length).unwrap_or_default(),
        "{context}: the bytes of the range: {answer}"
    );
}

/// Fails unless `answer` (a [`raw_get`]) is the failure
/// `range-not-satisfiable` of a file of `size` bytes.
pub fn assert_unsatisfiable(answer: &Value, size: usize, context: &str) {
    assert_eq!(
        answer["error"]["kind"],
        json!("range-not-satisfiable"),
        "{context}: expected {{ error: {{ kind: \"range-not-satisfiable\", size }} }}, got {answer}"
    );
    assert_eq!(
        answer["error"]["size"],
        json!(size),
        "{context}: expected the failure to carry the file's whole size: {answer}"
    );
}

/// The statement of a `get` of `key` that read the range (`offset`,
/// `length`): `get "<key>" range <offset> <length>`.
pub fn statement_for(key: &str, offset: usize, length: usize) -> String {
    format!(
        "get {} range {offset} {length}",
        crate::storage::json_key(key)
    )
}

/// The one entry of the request `response` answers, waiting until it is
/// complete.
pub fn only_entry(s: &Storage, response: &Response) -> Value {
    s.entry_of(response)
}

/// Fails unless `entry` is the entry of `operation` with this statement,
/// `outcome` and (for a failure) `error`, and holds no byte of the file.
pub fn assert_entry_says(
    entry: &Value,
    operation: &str,
    statement: &str,
    outcome: &str,
    error: Option<&str>,
    rows: Option<u64>,
    context: &str,
) {
    assert_eq!(entry["operation"], json!(operation), "{context}: {entry}");
    assert_eq!(entry["statement"], json!(statement), "{context}: {entry}");
    assert_eq!(entry["outcome"], json!(outcome), "{context}: {entry}");
    assert_eq!(entry["resource"], json!(MARKETING), "{context}: {entry}");
    assert_eq!(
        entry["error"].as_str(),
        error,
        "{context}: the entry's error: {entry}"
    );
    assert_eq!(
        entry["rows"].as_u64(),
        rows,
        "{context}: the entry's rows: {entry}"
    );
}

/// Base64 of `bytes`, to look for in an entry (it must never be there).
pub fn encoded(bytes: &[u8]) -> String {
    b64(bytes)
}

/// The civil date (year, month, day) of a day counted from 1970-01-01.
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// `seconds` since the epoch as RFC 3339 in UTC with whole seconds
/// (`2026-12-04T10:15:30Z`).
pub fn rfc3339(seconds: i64) -> String {
    let (year, month, day) = civil(seconds.div_euclid(86_400));
    let rest = seconds.rem_euclid(86_400);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// `seconds` since the epoch as an HTTP date, IMF-fixdate
/// (`Sun, 06 Nov 1994 08:49:37 GMT`), the form a `Last-Modified` header and
/// an `If-Modified-Since` header are written in.
pub fn http_date(seconds: i64) -> String {
    const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let days = seconds.div_euclid(86_400);
    let (year, month, day) = civil(days);
    let rest = seconds.rem_euclid(86_400);
    let weekday = usize::try_from((days + 4).rem_euclid(7)).unwrap_or_default();
    let month_name = MONTHS
        .get(usize::try_from(month - 1).unwrap_or_default())
        .copied()
        .unwrap_or_default();
    format!(
        "{}, {day:02} {month_name} {year:04} {:02}:{:02}:{:02} GMT",
        DAYS.get(weekday).copied().unwrap_or_default(),
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// The `lastModified` of an `info` the fixture described, in seconds since
/// the epoch.
pub fn modified_of(info: &Value) -> i64 {
    crate::api::parse_rfc3339(info["lastModified"].as_str().unwrap_or_default())
        .unwrap_or_else(|| panic!("expected `lastModified` as a time in {info}"))
}

/// `etag` of an `info` the fixture described.
pub fn etag_of(info: &Value) -> String {
    info["etag"].as_str().unwrap_or_default().to_owned()
}

/// The bytes the program and its engine processes have asked the kernel to
/// read with `read` and the like so far (`rchar` of `/proc/<pid>/io`, summed
/// over `pid` and the processes it started): what is read from a file is
/// counted, a file's bytes that are not read are not.
pub fn read_chars(pid: u32) -> u64 {
    let mut total = 0;
    let mut pids = vec![pid];
    pids.extend(
        crate::memory_cap::engines_of(pid)
            .into_iter()
            .map(|(p, _)| p),
    );
    for each in pids {
        let text = std::fs::read_to_string(format!("/proc/{each}/io")).unwrap_or_default();
        total += text
            .lines()
            .find_map(|line| line.strip_prefix("rchar:"))
            .and_then(|n| n.trim().parse::<u64>().ok())
            .unwrap_or(0);
    }
    total
}

/// Runs `work` while sampling, every 20 ms, the resident memory (`VmRSS`)
/// of the program and, separately, the sum of that of its engine processes;
/// returns what `work` returned and the highest each was.
pub fn peak_rss_of_program_and_engines<T>(pid: u32, work: impl FnOnce() -> T) -> (T, u64, u64) {
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::time::Duration;
    let done = AtomicBool::new(false);
    let program = AtomicU64::new(0);
    let engines = AtomicU64::new(0);
    std::thread::scope(|scope| {
        let sampling = scope.spawn(|| {
            crate::wait::forever(Duration::from_millis(20), || {
                if done.load(Ordering::Relaxed) {
                    return Some(());
                }
                if let Some(now) = crate::body::try_memory_of(pid, "VmRSS") {
                    program.fetch_max(now, Ordering::Relaxed);
                }
                let sum: u64 = crate::memory_cap::engines_of(pid)
                    .into_iter()
                    .filter_map(|(p, _)| crate::body::try_memory_of(p, "VmRSS"))
                    .sum();
                engines.fetch_max(sum, Ordering::Relaxed);
                None
            });
        });
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
        done.store(true, Ordering::Relaxed);
        sampling.join().expect("the sampler ended");
        match outcome {
            Ok(value) => (
                value,
                program.load(Ordering::Relaxed),
                engines.load(Ordering::Relaxed),
            ),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    })
}

/// The resident memory (`VmRSS`) of the engine processes of the program
/// `pid`, together, in bytes, now.
pub fn engine_rss(pid: u32) -> u64 {
    crate::memory_cap::engines_of(pid)
        .into_iter()
        .filter_map(|(p, _)| crate::body::try_memory_of(p, "VmRSS"))
        .sum()
}
