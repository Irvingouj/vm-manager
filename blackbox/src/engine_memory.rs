//! What one engine process holds while a request does something hostile,
//! and afterwards (CONTRACT.md, "Limits per request: What the engine process
//! holds for a request beside its memory is bounded": "its memory is no more
//! than 256 MiB above what it was before and back within 64 MiB of that
//! afterwards").
//!
//! The engine process is read as [`crate::memory_cap`] reads any process
//! (resident memory and swap together), every 50 ms, by its process id: the
//! process of one Application, not the sum of every engine process of the
//! program (another Application's process is beside it).

use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

use serde_json::Value;

use crate::engine_process::{ENDED, engine_of, processes_started};
use crate::http::Response;
use crate::limits::{APP, Limited};
use crate::memory_cap;
use crate::records::{application_of, event};
use crate::wait;

pub const MIB: u64 = 1024 * 1024;

/// How far above what it held before the engine process may go while the
/// request runs.
pub const RISE_AT_MOST: u64 = 256 * MIB;

/// How near to what it held before the engine process must come back.
pub const BACK_WITHIN: u64 = 64 * MIB;

/// How long the engine process is given to come back after the request was
/// answered (its heap is collected when the engine gets to it).
pub const BACK_WAIT: Duration = Duration::from_secs(10);

/// What the engine process of [`APP`] held around one request.
#[derive(Debug)]
pub struct Held {
    /// The process the request was given to.
    pub process: u32,
    /// Before the request was sent, after a first small request.
    pub before: u64,
    /// The most it held while the request ran, sampled every 50 ms.
    pub peak: u64,
    /// What it held once it had come back within [`BACK_WITHIN`], or after
    /// [`BACK_WAIT`] if it did not (`None`: the process was gone).
    pub after: Option<u64>,
    /// The `application-process-ended` records of [`APP`] written since
    /// the request was sent.
    pub ended: Vec<Value>,
}

impl Held {
    fn mib(bytes: u64) -> u64 {
        bytes / MIB
    }

    /// One line for a failure message and for the run's log.
    pub fn describe(&self) -> String {
        format!(
            "engine process {}: before {} MiB, peak {} MiB (rose {} MiB), after {} ; ended {:?}",
            self.process,
            Self::mib(self.before),
            Self::mib(self.peak),
            Self::mib(self.peak.saturating_sub(self.before)),
            self.after
                .map_or_else(|| "gone".to_owned(), |a| format!("{} MiB", Self::mib(a))),
            self.ended
        )
    }

    /// Fails unless the process was not ended, rose no more than
    /// [`RISE_AT_MOST`] above what it held before and came back within
    /// [`BACK_WITHIN`] of it.
    pub fn assert_bounded(&self, what: &str) {
        assert!(
            self.ended.is_empty(),
            "{what}: expected the engine process not to be ended (no `{ENDED}`); {}",
            self.describe()
        );
        assert!(
            self.peak <= self.before + RISE_AT_MOST,
            "{what}: expected the engine process to hold no more than 256 MiB above what it held before; {}",
            self.describe()
        );
        assert!(
            self.after
                .is_some_and(|after| after <= self.before + BACK_WITHIN),
            "{what}: expected the engine process back within 64 MiB of what it held before; {}",
            self.describe()
        );
    }
}

/// Sends [`APP`] a first small request, so that its
/// engine process is there; returns that process.
pub fn warm(h: &Limited) -> u32 {
    let first = h.get("/spin?ms=1");
    assert_eq!(first.status, 200, "{}", first.describe());
    engine_of(h.vm(), APP)
}

fn ended_since(h: &Limited, count_before: usize) -> Vec<Value> {
    h.vm()
        .records()
        .into_iter()
        .filter(|r| event(r) == ENDED && application_of(r) == Some(APP))
        .skip(count_before)
        .collect()
}

/// Runs `work` (the request) while the engine process of [`APP`] is read
/// every 50 ms; then waits until it holds no more than [`BACK_WITHIN`] above
/// what it held before (at most [`BACK_WAIT`]).
pub fn around<T>(h: &Limited, work: impl FnOnce() -> T) -> (T, Held) {
    around_within(h, BACK_WAIT, work)
}

/// As [`around`], waiting at most `back_wait` for the engine process to come
/// back.
pub fn around_within<T>(h: &Limited, back_wait: Duration, work: impl FnOnce() -> T) -> (T, Held) {
    let process = warm(h);
    let ended_before = ended_since(h, 0).len();
    let before = memory_cap::held_by(process).unwrap_or(0);
    let stop = AtomicBool::new(false);
    let (value, peak) = thread::scope(|scope| {
        let sampler = scope.spawn(|| {
            let mut peak = before;
            wait::forever(Duration::from_millis(50), || {
                peak = peak.max(memory_cap::held_by(process).unwrap_or(0));
                stop.load(Ordering::Relaxed).then_some(peak)
            })
        });
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
        stop.store(true, Ordering::Relaxed);
        let peak = sampler.join().unwrap_or(before);
        match outcome {
            Ok(value) => (value, peak),
            Err(panic) => std::panic::resume_unwind(panic),
        }
    });
    let mut after = memory_cap::held_by(process);
    wait::eventually_every(back_wait, Duration::from_millis(200), || {
        after = memory_cap::held_by(process);
        after.is_none_or(|a| a <= before + BACK_WITHIN)
    });
    let ended = ended_since(h, ended_before);
    let held = Held {
        process,
        before,
        peak,
        after,
        ended,
    };
    println!("MEASURED {}", held.describe());
    (value, held)
}

/// [`around`] one `GET <path>` of [`APP`].
pub fn around_get(h: &Limited, path: &str) -> (Response, Held) {
    around(h, || h.get(path))
}

/// Fails unless the next request of [`APP`] is served by the same engine
/// process `process`, and one of the other Application is served.
pub fn assert_same_process_serves(h: &Limited, process: u32) {
    h.assert_still_served();
    let started = processes_started(h.vm(), APP);
    assert_eq!(
        started.last().copied(),
        Some(u64::from(process)),
        "expected the same engine process to serve the next request; processes started {started:?}"
    );
}

/// Fails unless `response` is `200`, saying what it was.
pub fn assert_served(response: &Response, what: &str) {
    assert_eq!(
        response.status,
        200,
        "{what}: expected `200`, x-vm-limit {:?}\n{}",
        response.header("x-vm-limit"),
        response.describe()
    );
}

/// The watchdog covers the program and all of its engine processes.
pub const CAP_MIB: u64 = 768;

/// A [`Limited`] program capped at [`CAP_MIB`], with these limits set
/// through the API (name, value).
pub fn start_hostile(limits: &[(&str, u64)]) -> Limited {
    let h = Limited::start_with(&crate::admin::options().memory_cap_mib(CAP_MIB));
    for (name, value) in limits {
        crate::limits::set(h.vm(), name, *value);
    }
    h
}

/// The limits a request that makes a million calls of a native in one turn
/// is given (the default `request-cpu` of 2 s is about the engine's speed,
/// not about what is tested): `request-cpu` 60,000 ms, its most, and
/// `request-time` 120 s.
pub const MILLION_CALLS: [(&str, u64); 2] = [("request-cpu", 60_000), ("request-time", 120)];

/// Fails unless `error` (an `{ name, message }` the fixture answers) is a
/// `RangeError` whose message names the bound of 10,000.
pub fn assert_range_error_naming_ten_thousand(error: &Value, what: &str) {
    assert_eq!(
        error["name"], "RangeError",
        "{what}: expected a `RangeError`, got {error}"
    );
    let message = error["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("10,000") || message.contains("10000"),
        "{what}: expected the message to name the bound (10,000), got {message:?}"
    );
}

/// `POST /stream-read-twice?n=<n>` with a body of 1,000 bytes.
pub fn read_twice(h: &Limited, n: u64) -> Response {
    h.vm()
        .request(APP, &format!("/stream-read-twice?n={n}"))
        .method("POST")
        .as_user(&crate::people::alice())
        .body(vec![b'x'; 1000])
        .timeout(crate::limits::REQUEST_WAIT)
        .send()
}

/// How the reads of a body were answered: refused where asked (thrown) or
/// by the callback with an error; none with bytes or an end.
pub fn assert_all_refused(body: &Value, n: u64, what: &str) {
    let threw = body["threw"].as_u64().unwrap_or(0);
    let errored = body["got"]["error"].as_u64().unwrap_or(0);
    assert_eq!(
        threw + errored,
        n,
        "{what}: expected each of the {n} reads refused (thrown, or its callback given an error), got {body}"
    );
    assert_eq!(body["got"]["done"], 0, "{what}: {body}");
    assert_eq!(body["got"]["value"], 0, "{what}: {body}");
}

/// Fails unless every call threw a `TypeError` or a `RangeError`.
pub fn assert_binding_threw(outcomes: &[Value], what: &str) {
    assert_eq!(
        outcomes.len(),
        1,
        "{what}: one outcome for every call: {outcomes:?}"
    );
    let name = outcomes[0]["threw"]["name"].as_str();
    assert!(
        matches!(name, Some("TypeError" | "RangeError")),
        "{what}: expected the call to throw a `TypeError` or `RangeError`, got {outcomes:?}"
    );
}
