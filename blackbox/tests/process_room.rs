//! Two Applications taking turns at the last place of the 64 (CONTRACT.md,
//! "Each Application's code runs in a process of its own: The engine
//! process", "Stopped when idle" and "At most 64 at once"; ticket #100,
//! stage 2; review finding 1).
//!
//! 65 Applications of the plain fixture. 63 of them have a request in flight
//! all through the test (two requests of 12 seconds each, 6 seconds apart,
//! so that there is always one: an Application is never without a claim
//! between them). Two others then take turns at the 64th place: each sends
//! 40 plain requests one after another, and each of them finds its process
//! ended for `room` by the other's request. A request that arrives while
//! its Application's process is being ended for `room` "waits for that end
//! and starts another, inside its own time limit; it is never answered
//! `503` for that", and never `500`.
//!
//! A `503` with a `retry-after` is the contract's answer to a request that
//! needs a 65th place while every one of the 64 has a request in flight
//! (the other driver's request is in flight whenever it arrives, about half
//! the time). The test does not wait the second that answer names: it sends
//! the same request again 2 ms later ([`pressing`]), and after each `200` a
//! driver rests 20 ms. So the other driver's request arrives within
//! milliseconds of this one's end, finds this one's process with no request
//! in flight and takes its place, and it keeps arriving while this one's
//! next request is being started, given its Version and run: the moments
//! this test is about. (Waiting the whole second let one driver make all its
//! 40 requests on one process while the other waited: one `room` end in a
//! run of 2026-11-30.) What the test never takes is anything but a `200` in
//! the end, a `500`, a `503` with no `retry-after`, or an `engine-failed`
//! record.
//!
//! Why a file of its own: it holds 126 requests in flight and 64 engine
//! processes for about two minutes, and `process_ends.rs` has a test that
//! waits four minutes; neither belongs in the other's run. One program of
//! this file at a time.
//!
//! A Version sent starts its Application's process, so the 65th install
//! already ends one for `room`: the test counts only the `room` ends after
//! the 63 are held.
//!
//! The rig ends the program and its engine processes at 5,632 MiB (64 idle
//! engine processes are bounded at 128 MiB each by the contract's cost, the
//! 65 Applications' requests wait on a timer and hold little more), under
//! the run's own scope cap of 6 GiB. Worst case while red: 64 engine
//! processes alive, as in the 64-at-once test of `process_ends.rs`, and 126
//! requests of the test's threads in flight for as long as the test runs;
//! the harness ends the program and its engine processes whatever the test
//! did, and the test's own threads stop sending when it ends.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use blackbox::engine_process::{self as engine, running_engines};
use blackbox::memory_cap::locked;
use blackbox::records::event;
use blackbox::wait::{self, Missed, Probe};
use blackbox::{User, Vm, VmOptions};

const MOST: usize = 64;
/// The Applications held busy for the length of the test.
const HELD: usize = MOST - 1;
/// Requests each of the two Applications at the last place sends.
const TURNS: usize = 40;
/// How long a held request waits on a timer, and the offset of the second
/// one of each Application.
const HOLD_MS: u64 = 12_000;
const OFFSET: Duration = Duration::from_secs(6);
/// How many of the 80 requests must have ended the other's process for
/// `room`, for the test to know the Applications took turns.
const TURNS_NEEDED: usize = 20;

/// One request of a driver: its Application, its number, and what it came to
/// (status, whether the body was the plain one, how many `503`s came first).
type Turn = (String, usize, Result<(u16, bool, u32), String>);

/// Sets the flag when dropped, so that the held requests stop being sent
/// whatever the test did (a panic included).
struct StopOnDrop<'a>(&'a AtomicBool);

impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

fn pause(total: Duration, stop: &AtomicBool) {
    // Over at `total`, or as soon as `stop` is seen.
    wait::eventually_every(total, Duration::from_millis(50), || {
        stop.load(Ordering::Relaxed)
    });
}

/// One Application's requests, one after another, the first not before
/// `after`, until `stop`: each waits `HOLD_MS` on a timer. Answers do not
/// matter here; the test looks at what the other two Applications are told.
fn hold(vm: &Vm, application: &str, user: &User, after: Duration, stop: &AtomicBool) {
    pause(after, stop);
    while !stop.load(Ordering::Relaxed) {
        drop(
            vm.request(
                application,
                &format!("/wait?ms={HOLD_MS}&say=held-{application}"),
            )
            .as_user(user)
            .timeout(Duration::from_secs(40))
            .try_send(),
        );
    }
}

/// Red now: not known; finding 1 of the review of stage 2 says the request
/// whose process is ended for `room` between its Version being loaded and
/// being run is answered `500` (`engine-failed`, `run-not-loaded`). If the
/// program holds, this passes and pins the promise.
///
/// About two minutes when green: 63 starts, then 80 requests that each wait
/// for a process of their own to be started. Worst case while red: 64
/// engine processes and 126 requests in flight, for as long as the test
/// runs (at most about four minutes: 63 starts, 80 requests of at most 40
/// seconds each in two threads, then the held requests ended); the rig caps
/// the program and its engine processes at 5,632 MiB
/// (`VmOptions::memory_cap_mib`), and the harness ends the program and its
/// engine processes (`Vm`'s drop) whatever happens.
/// `GET /plain` on `application` as `user`, sent again 2 ms after each `503`
/// that has a `retry-after` (the place was taken: every one of the 64 had a
/// request in flight), until it is answered anything else or `within` is
/// over. Returns the answer and how many `503`s came first.
fn pressing(
    vm: &Vm,
    application: &str,
    user: &User,
    within: Duration,
) -> Result<(blackbox::Response, u32), String> {
    let mut refused = 0u32;
    let ended = wait::probe(within, Duration::from_millis(2), || {
        let sent = vm
            .request(application, "/plain")
            .as_user(user)
            .timeout(Duration::from_secs(30))
            .try_send();
        match sent {
            Ok(response) if response.status == 503 => {
                if response
                    .header("retry-after")
                    .and_then(|v| v.trim().parse::<u64>().ok())
                    .is_none()
                {
                    return Probe::GiveUp(format!(
                        "a `503` with no `retry-after` in whole seconds: {}",
                        response.describe()
                    ));
                }
                refused += 1;
                Probe::Again(String::new())
            }
            Ok(response) => Probe::Done(response),
            Err(e) => Probe::GiveUp(format!(
                "no answer: {}",
                e.chars().take(160).collect::<String>()
            )),
        }
    });
    match ended {
        Ok(response) => Ok((response, refused)),
        Err(Missed::GaveUp(why)) => Err(why),
        Err(Missed::TimedOut(_)) => {
            Err(format!("still `503` after {within:?} and {refused} tries"))
        }
    }
}

#[test]
fn two_applications_taking_turns_at_the_last_place_are_each_answered_every_time() {
    let _lock = locked();
    let names: Vec<String> = (0..=MOST).map(|n| format!("app-{n:02}")).collect();
    let options = names.iter().fold(
        VmOptions::new().stand_in_sign_in().memory_cap_mib(5632),
        |options, name| options.application(name, "engine-process.js"),
    );
    let vm = Vm::start(&options);
    let held_names = &names[..HELD];
    let left = &names[HELD];
    let right = &names[HELD + 1];

    let stop = AtomicBool::new(false);
    // Where the program's log stood once the 63 were held: a Version sent
    // starts its Application's process ("Started when first asked for"), so
    // the 65 installs, and the held requests' first starts, make `room`
    // ends of their own before the two take turns; only those after are
    // this test's.
    let mark = AtomicUsize::new(0);
    let outcome: Result<Vec<Turn>, String> = std::thread::scope(|scope| {
        let _stop = StopOnDrop(&stop);
        for name in held_names {
            for (k, after) in [Duration::ZERO, OFFSET].into_iter().enumerate() {
                let (vm, stop) = (&vm, &stop);
                let user = User::new(&format!("holder-{k}"));
                scope.spawn(move || hold(vm, name, &user, after, stop));
            }
        }

        // All 63 have a request in flight, given to the code (each has
        // printed `waiting held-<name>`), before the two at the last place
        // begin. Not counted by processes: a Version sent starts one, so
        // about 64 run before any holder's request is in flight.
        let held = |vm: &Vm| -> usize {
            let records = vm.records();
            held_names
                .iter()
                .filter(|name| {
                    let said = format!("waiting held-{name}");
                    records
                        .iter()
                        .any(|r| event(r) == "printed" && r["message"] == said.as_str())
                })
                .count()
        };
        let in_flight = wait::poll_until(
            Duration::from_secs(120),
            Duration::from_millis(100),
            || held(&vm),
            |n| *n >= HELD,
        );
        if in_flight < HELD {
            return Err(format!(
                "expected each of the {HELD} Applications held busy to have a request in flight within 120 seconds, {in_flight} had"
            ));
        }
        // Every `room` end the holders' first requests made is before this.
        mark.store(vm.records().len(), Ordering::Relaxed);

        let drivers: Vec<_> = [left, right]
            .into_iter()
            .map(|name| {
                let vm = &vm;
                scope.spawn(move || {
                    (0..TURNS)
                        .map(|n| {
                            let answered = pressing(
                                vm,
                                name,
                                &User::new(&format!("driver-{name}")),
                                Duration::from_secs(40),
                            )
                            .map(|(r, refused)| (r.status, r.json()["plain"] == true, refused));
                            // Rest, so that the other driver takes the place.
                            std::thread::sleep(Duration::from_millis(20));
                            (name.clone(), n, answered)
                        })
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        let mut all = Vec::new();
        for driver in drivers {
            all.extend(driver.join().expect("a driver thread"));
        }
        Ok(all)
    });
    let answers = outcome.unwrap_or_else(|problem| panic!("{problem}"));

    // Each of the 80 requests answered `200` with the fixture's body.
    let wrong: Vec<String> = answers
        .iter()
        .filter_map(|(name, n, answered)| match answered {
            Ok((200, true, _)) => None,
            Ok((status, plain, refused)) => Some(format!(
                "{name} request {n}: status {status}, plain {plain}, after {refused} 503s"
            )),
            Err(e) => Some(format!("{name} request {n}: {e}")),
        })
        .collect();
    assert_eq!(answers.len(), 2 * TURNS, "the harness's own check");
    assert!(
        wrong.is_empty(),
        "expected each of the {} requests of the two Applications taking turns at the last place to be answered `200` with the plain body (a `503` with `retry-after` being waited out and sent again), these were not:\n{}",
        2 * TURNS,
        wrong.join("\n")
    );

    // What the program wrote.
    let records = vm.records();
    let failed: Vec<String> = records
        .iter()
        .filter(|r| {
            event(r) == "engine-failed"
                || event(r) == engine::FAULT
                || (event(r) == engine::ENDED
                    && matches!(r["reason"].as_str(), Some("fault" | "memory")))
        })
        .map(ToString::to_string)
        .collect();
    assert!(
        failed.is_empty(),
        "expected no `engine-failed`, no `{}` and no `{}` with `reason` `fault` or `memory`: a process ended for `room` is not a fault, and a request that finds its process ended for it starts another; found:\n{}",
        engine::FAULT,
        engine::ENDED,
        failed.join("\n")
    );
    let rooms: Vec<&serde_json::Value> = records
        .iter()
        .skip(mark.load(Ordering::Relaxed))
        .filter(|r| event(r) == engine::ENDED && r["reason"] == "room")
        .collect();
    assert!(
        rooms.len() >= TURNS_NEEDED,
        "the harness did not make the two Applications take turns: expected at least {TURNS_NEEDED} `{}` with `reason` `room`, found {}",
        engine::ENDED,
        rooms.len()
    );
    // The held Applications were held: a place was only ever made by ending
    // the process of one of the two taking turns.
    let wrongly: Vec<String> = rooms
        .iter()
        .filter(|r| {
            let application = r["application"].as_str().unwrap_or_default();
            application != left && application != right
        })
        .map(ToString::to_string)
        .collect();
    assert!(
        wrongly.is_empty(),
        "expected every `room` end to be of one of the two Applications taking turns ({left}, {right}), since the other {HELD} each had a request in flight all along; found:\n{}",
        wrongly.join("\n")
    );
    assert!(
        running_engines(&vm).len() <= MOST,
        "expected never more than {MOST} engine processes at once, found {}",
        running_engines(&vm).len()
    );
}
