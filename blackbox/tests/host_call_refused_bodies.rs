//! A call that is refused leaves nothing of its body in the program
//! (CONTRACT.md, "Storage: Bounds", "Files open at once": "A call that is
//! refused, or that fails before it takes its body, leaves nothing of that
//! body in the program: a request that names sixteen thousand streams of its
//! own in calls that are refused holds no more of the program's memory at its
//! end than a request that made as many refused calls with no body (within 4
//! MiB, measured over 8 requests at once)"; ticket #100).
//!
//! The fixture (`fixtures/host-call-puts.js`, route `/refused-bodies`) makes
//! 16,000 puts in a request, in batches of 50 made together (the bound of
//! calls not yet answered is far above that; a request may make 16,384
//! streams of its own, so 16,000 is within what one may make), each awaited,
//! each on a Resource the User holds no Grant on, so that each is refused
//! before its body is taken, then holds the request open for 3 seconds. The
//! bodies are a `ReadableStream` of its own each, or a short string.
//!
//! What is measured is the program's resident memory (not an engine
//! process's), as the highest of the readings taken every 100 ms in the
//! window from 2.5 s to 0.5 s before the last of the 8 requests is answered
//! (the hold), less what it was before the 8 requests began. The "within 4
//! MiB" is for the 8 requests together: the difference of the two rises is
//! at most 4 MiB. A round is the pair, the strings and then the streams,
//! measured one after the other on a fresh program after a small request
//! that warms it. Three rounds.
//!
//! `request-operations` ("Limits per request: One request's calls, in
//! all") is 10,000 by default, and a refused call counts: this test's
//! program has it set to 20,000 through the API (as the `limits_*` tests
//! set a limit), so that each request's 16,000 calls are all made.
//!
//! Time: in the driving session's run 16,000 awaited refusals took about 16 s
//! of the request's 30, so with the 3 s hold the request ends about 19 s in,
//! 11 s to spare; the count and the hold stay as they are (were the margin
//! too small, `HOLD_MS` would be lowered first).
//!
//! Red now: a refused call whose body is a stream of the code's own may keep
//! what it took of it (the stream's number, its buffer) for the request's
//! life. Worst case while red: about 30 MiB a request, 240 MiB for the 8,
//! under the rig's 768 MiB cap (program and engine processes together),
//! which ends the program should it pass it; the 16,000 puts of a request
//! each leave a refused entry in the Operation log, bounded by the log. Time:
//! a round is the two sets of 8 requests, a minute or two, three rounds; each
//! request is given 120 seconds. One program at a time.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use blackbox::User;
use blackbox::VmOptions;
use blackbox::body::memory_of;
use blackbox::memory_cap::locked;
use blackbox::storage::{FILE_WRITERS, MARKETING, Storage};
use blackbox::wait::poll_until;
use serde_json::{Value, json};

const APP: &str = "refused-bodies";

/// A Storage Resource the writers hold no Grant on.
const LOCKED: &str = "locked";

const REFUSED_PUTS: u64 = 16_000;
/// `request-operations` for this test's program: [`REFUSED_PUTS`] and room.
const REQUEST_OPERATIONS: u64 = 20_000;
const REQUESTS: usize = 8;
const HOLD_MS: u64 = 3_000;
const WITHIN: u64 = 4 * 1024 * 1024;
const PATIENCE: Duration = Duration::from_secs(120);
const ROUNDS: usize = 3;

fn refuser(n: usize) -> User {
    User::new(&format!("refuser-{n}")).in_groups(&[FILE_WRITERS])
}

fn start() -> Storage {
    let s = Storage::ready_with(&VmOptions::new().memory_cap_mib(768));
    s.register(LOCKED);
    // 16,000 calls a request, past the default 10,000 (see the head).
    blackbox::limits::set(&s.vm, "request-operations", REQUEST_OPERATIONS);
    s.install(
        APP,
        "host-call-puts.js",
        &[
            (MARKETING, "storage", "write"),
            (LOCKED, "storage", "write"),
        ],
    );
    s
}

/// The 8 requests at once; each answer's JSON (or why there is none).
fn together(s: &Storage, kind: &str, count: u64, hold_ms: u64) -> Vec<Result<Value, String>> {
    std::thread::scope(|scope| {
        let handles: Vec<_> = (0..REQUESTS)
            .map(|n| {
                scope.spawn(move || {
                    let response =
                        s.vm.request(APP, "/refused-bodies")
                            .as_user(&refuser(n))
                            .method("POST")
                            .json(&json!({
                                "resource": LOCKED,
                                "count": count,
                                "kind": kind,
                                "holdMs": hold_ms,
                            }))
                            .timeout(PATIENCE)
                            .try_send()?;
                    if response.status == 200 {
                        Ok(response.json())
                    } else {
                        Err(format!("expected `200`, got\n{}", response.describe()))
                    }
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .unwrap_or_else(|_| Err("a request thread panicked".to_owned()))
            })
            .collect()
    })
}

/// What the program's memory rose by while the 8 requests held: the highest
/// reading in the window of the hold over what it was before them.
fn rise(s: &Storage, kind: &str) -> Result<u64, String> {
    let pid = s.vm.pid();
    let before = memory_of(pid, "VmRSS");
    let finished = AtomicUsize::new(0);
    let readings: Mutex<Vec<(Instant, u64)>> = Mutex::new(Vec::new());
    let answers = std::thread::scope(|scope| {
        let work = scope.spawn(|| {
            let answers = together(s, kind, REFUSED_PUTS, HOLD_MS);
            finished.store(1, Ordering::SeqCst);
            (answers, Instant::now())
        });
        let _ = poll_until(
            PATIENCE + Duration::from_secs(10),
            Duration::from_millis(100),
            || {
                readings
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((Instant::now(), memory_of(pid, "VmRSS")));
                finished.load(Ordering::SeqCst)
            },
            |done| *done >= 1,
        );
        work.join().unwrap_or_else(|_| {
            (
                vec![Err("the work thread panicked".to_owned())],
                Instant::now(),
            )
        })
    });
    let (answers, ended_at) = answers;
    for (n, answer) in answers.iter().enumerate() {
        let body = answer
            .as_ref()
            .map_err(|e| format!("{kind} bodies, request {n}: {e}"))?;
        if body["made"].as_u64() != Some(REFUSED_PUTS) || body["others"].as_u64() != Some(0) {
            return Err(format!(
                "expected request {n} ({kind} bodies) to make {REFUSED_PUTS} puts, every one refused, got {body}"
            ));
        }
    }
    let readings = readings
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let window_from = ended_at.checked_sub(Duration::from_millis(2500));
    let window_to = ended_at.checked_sub(Duration::from_millis(500));
    let plateau = readings
        .iter()
        .filter(|(at, _)| {
            window_from.is_some_and(|from| *at >= from) && window_to.is_some_and(|to| *at <= to)
        })
        .map(|(_, rss)| *rss)
        .max()
        .ok_or_else(|| {
            format!("no reading of the program's memory in the hold of the {kind} requests")
        })?;
    Ok(plateau.saturating_sub(before))
}

fn a_round(round: usize) -> Result<(), String> {
    let s = start();
    // A small request first, so that what the program allocates the first
    // time is in the baseline.
    let warm = together(&s, "string", 1, 0);
    if let Some(Err(e)) = warm.iter().find(|a| a.is_err()) {
        return Err(format!("round {round}: the warming requests: {e}"));
    }
    let strings = rise(&s, "string")?;
    let streams = rise(&s, "stream")?;
    eprintln!(
        "MEASURED round {round}: 8 requests of {REFUSED_PUTS} refused puts rose the program's memory by {} KiB with strings, {} KiB with streams",
        strings / 1024,
        streams / 1024
    );
    let more = streams.saturating_sub(strings);
    if more > WITHIN {
        return Err(format!(
            "expected the 8 requests that name {REFUSED_PUTS} streams of their own in refused calls to hold no more than 4 MiB beyond those that made as many refused calls with a short string (together, the 8), they held {} KiB more ({} KiB with streams, {} KiB with strings)",
            more / 1024,
            streams / 1024,
            strings / 1024
        ));
    }
    Ok(())
}

#[test]
fn requests_naming_sixteen_thousand_streams_in_refused_calls_hold_no_more_than_those_with_short_bodies()
 {
    let _lock = locked();
    let failures: Vec<String> = (0..ROUNDS)
        .filter_map(|round| a_round(round).err().map(|e| format!("round {round}: {e}")))
        .collect();
    assert!(
        failures.is_empty(),
        "{} of {ROUNDS} rounds failed:\n\n{}",
        failures.len(),
        failures.join("\n\n")
    );
}
