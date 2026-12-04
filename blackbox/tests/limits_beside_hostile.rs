//! Each queue the section names, exercised beside honest work (CONTRACT.md,
//! "Limits per request: What the engine process holds for a request beside
//! its memory is bounded", its last bullet: "a request to the same
//! Application beside it is served").
//!
//! One request of `limits.js` (`/hostile-all`) does each hostile thing of
//! the section in turn: a million timers set by the native (10,000 are), a
//! million set and cleared, a million ids cleared that are no timers, a
//! million reads of a stream that is not there, an error of 32 MiB given
//! seventeen times to each of sixteen streams, a line of 32 MiB handed to the
//! console's native a thousand times. It makes a host call between pieces
//! (of 10,000 calls, of one stream, of ten lines), so that the engine thread
//! it runs on serves other requests meanwhile: what is tested is what the
//! engine process holds, not one turn that holds a thread (a native the code
//! cannot interrupt is "What this does not close"). While it runs, every
//! 250 ms, a request to the same Application (`/wait?ms=10`, which sets a
//! timer of its own while the hostile request has 10,000 pending) and one to
//! another Application are each answered `200` within a second.
//!
//! The hostile request is given `request-cpu` 60,000 ms and `request-time`
//! 300 s (its most): it is about what it holds, not about its time.
//!
//! Hostile: one program at a time (`locked`), the rig's cap 3,072 MiB on the
//! program and its engine processes. Worst case while red: the engine process
//! reaches its own 2 GiB (the errors of 32 MiB copied) and the program ends
//! it, `application-process-ended` `memory`, with the requests beside it;
//! the program is not at stake.

use std::thread;
use std::time::{Duration, Instant};

use blackbox::engine_memory::{around, assert_same_process_serves, assert_served, start_hostile};
use blackbox::limits::{APP, OTHER};
use blackbox::memory_cap::locked;
use blackbox::people::alice;
use blackbox::records::event;
use blackbox::wait;

/// One request beside: to which Application, its status (or why there was
/// none) and how long it took.
#[derive(Debug)]
struct Beside {
    application: &'static str,
    status: Result<u16, String>,
    took: Duration,
}

fn beside(h: &blackbox::limits::Limited, application: &'static str, path: &str) -> Beside {
    let started = Instant::now();
    let status = h
        .vm()
        .request(application, path)
        .as_user(&alice())
        .timeout(Duration::from_secs(10))
        .try_send()
        .map(|r| r.status);
    Beside {
        application,
        status,
        took: started.elapsed(),
    }
}

/// Red now: the engine process was ended at its 2 GiB (peak 1,925 MiB,
/// `application-process-ended` `memory`, `requests` 2), the hostile request
/// answered `500` `x-vm-limit: memory` (run 2026-12-04, r6).
#[test]
fn each_hostile_thing_in_one_request_leaves_requests_beside_it_served_within_a_second() {
    let _lock = locked();
    let h = start_hostile(&[("request-cpu", 60_000), ("request-time", 300)]);
    let ((hostile, besides), held) = around(&h, || {
        thread::scope(|scope| {
            let hostile = scope.spawn(|| h.get("/hostile-all"));
            wait::until(
                "the hostile request given to the code",
                Duration::from_secs(30),
                Duration::from_millis(50),
                || {
                    h.vm()
                        .records()
                        .iter()
                        .any(|r| event(r) == "printed" && r["message"] == "hostile started")
                        .then_some(())
                },
            );
            let mut besides = Vec::new();
            wait::forever(Duration::from_millis(250), || {
                if hostile.is_finished() {
                    return Some(());
                }
                besides.push(beside(&h, APP, "/wait?ms=10"));
                besides.push(beside(&h, OTHER, "/"));
                None
            });
            (hostile.join().unwrap(), besides)
        })
    });
    println!(
        "hostile: {} {}; {} requests beside",
        hostile.status,
        hostile.text().chars().take(400).collect::<String>(),
        besides.len()
    );
    let wrong: Vec<&Beside> = besides
        .iter()
        .filter(|b| b.status != Ok(200) || b.took > Duration::from_secs(1))
        .collect();
    assert!(
        wrong.is_empty(),
        "every request beside answered `200` within a second; these were not ({} of {}): {wrong:?}",
        wrong.len(),
        besides.len()
    );
    for application in [APP, OTHER] {
        assert!(
            besides
                .iter()
                .filter(|b| b.application == application)
                .count()
                >= 3,
            "at least three requests beside to {application} while the hostile one ran: {besides:?}"
        );
    }
    assert_served(&hostile, "the hostile request");
    held.assert_bounded("each hostile thing in one request");
    assert_same_process_serves(&h, held.process);
}
