//! Timers (CONTRACT.md, "Limits per request: What the engine process holds
//! for a request beside its memory is bounded"): a request has at most
//! 10,000 timers pending at once; the call that would make one more throws a
//! `RangeError` whose message names the bound and sets nothing; the pending
//! ones go on; one fired or cleared gives its place back; an interval is one
//! timer while it is set; a timer cleared is given back where it is cleared,
//! so a million set and cleared in one turn keep nothing; clearing what is no
//! timer does nothing and keeps nothing; the natives called directly, past
//! the glue (`__nativeScheduleTimeout`, `__nativeScheduleInterval`,
//! `__nativeClearTimer`, with ids of the code's choosing), meet the same
//! bound. And timers used as they are meant to be work as before.
//!
//! The fixture is `limits.js` (`/timers-*`). A request that makes a million
//! calls in one turn is given `request-cpu` 60,000 ms and `request-time`
//! 120 s (`engine_memory::MILLION_CALLS`): the test is about what the engine
//! process holds, not about the CPU a million calls take.
//!
//! Hostile: one program at a time (`locked`), the rig's cap 3,072 MiB on the
//! program and its engine processes. Worst case while red: the engine
//! process holds what the host keeps for a million timers (or a million
//! cleared ones) until its own 2 GiB, where the program ends it
//! (`application-process-ended`, `memory`); the program itself is not at
//! stake.

use blackbox::body::collect;
use blackbox::engine_memory::{
    MILLION_CALLS, around_get, assert_range_error_naming_ten_thousand, assert_same_process_serves,
    assert_served, start_hostile,
};
use blackbox::memory_cap::locked;
use serde_json::Value;

fn served_json(h: &blackbox::limits::Limited, path: &str) -> Value {
    let response = h.get(path);
    assert_served(&response, path);
    response.json()
}

/// Red now: no bound (run 2026-12-04, r1): all 10,001 were set and fired,
/// no error (`set` 10,001, `first` null, `again` null).
#[test]
fn ten_thousand_timers_are_pending_and_the_next_throws_a_range_error_naming_the_bound() {
    let _lock = locked();
    let h = start_hostile(&[]);
    let body = served_json(&h, "/timers-bound?n=10001&ms=50");
    println!("timers-bound: {body}");
    assert_eq!(body["set"], 10_000, "10,000 set: {body}");
    assert_range_error_naming_ten_thousand(&body["first"], "the 10,001st setTimeout");
    assert_range_error_naming_ten_thousand(&body["again"], "one more while 10,000 are pending");
    assert_eq!(body["fired"], 10_000, "the pending ones all fire: {body}");
    assert_eq!(body["twice"], 0, "each fires once: {body}");
    assert_eq!(
        body["refusedFired"], 0,
        "the refused one set nothing, its callback never runs: {body}"
    );
    assert!(
        body["after"].is_null(),
        "once they fired, the next is served: {body}"
    );
}

/// Red now: no bound (run 2026-12-04, r1): `full` and every other was null
/// (every call served).
#[test]
fn a_timer_cleared_or_fired_gives_its_place_back_and_an_interval_is_one_timer() {
    let _lock = locked();
    let h = start_hostile(&[]);
    let body = served_json(&h, "/timers-give-back");
    println!("timers-give-back: {body}");
    assert_range_error_naming_ten_thousand(&body["full"], "the 10,001st");
    assert!(
        body["afterClear"].is_null(),
        "one cleared, the next is served: {body}"
    );
    assert_range_error_naming_ten_thousand(&body["intervalWhenFull"], "an interval when full");
    assert_range_error_naming_ten_thousand(
        &body["fullWithInterval"],
        "9,999 timeouts and an interval",
    );
    assert_range_error_naming_ten_thousand(
        &body["stillFull"],
        "the interval is one timer after five ticks",
    );
    assert!(
        body["afterIntervalCleared"].is_null(),
        "the interval cleared, the next is served: {body}"
    );
    assert_range_error_naming_ten_thousand(&body["fullBeforeFire"], "9,999 and one short");
    assert!(
        body["afterFire"].is_null(),
        "one fired, the next is served: {body}"
    );
    assert!(body["setAgain"].is_null(), "all cleared: {body}");
    assert_eq!(body["setAgainCount"], 10_000, "10,000 again: {body}");
}

/// The natives called directly, with ids of the code's choosing, meet the
/// same bound; the timers a request left pending are not the next
/// request's.
///
/// Red now: no bound (run 2026-12-04, r1): 10,001 set by
/// `__nativeScheduleTimeout`, none thrown.
#[test]
fn the_natives_called_directly_meet_the_bound_and_a_request_s_timers_are_its_own() {
    let _lock = locked();
    let h = start_hostile(&[]);
    for kind in ["timeout", "interval"] {
        for round in 0..2 {
            let body = served_json(
                &h,
                &format!("/timers-native-set?n=10001&kind={kind}&leave=1"),
            );
            println!("native {kind}, request {round}: {body}");
            assert_eq!(body["set"], 10_000, "{kind}, request {round}: {body}");
            assert_eq!(body["thrown"], 1, "{kind}, request {round}: {body}");
            assert_range_error_naming_ten_thousand(
                &body["first"],
                &format!("the native {kind}'s 10,001st"),
            );
        }
    }
}

/// A request that does `path` (`{how}` in it) once through the glue and once
/// through the natives: each served, `thrown` 0, a timer after it fires,
/// the engine process within its bound and the same afterwards. Every case
/// is run before the test fails.
fn million_each_way(path: &str, what: &str) {
    let h = start_hostile(&MILLION_CALLS);
    let mut failures = Vec::new();
    for how in ["glue", "native"] {
        collect(&mut failures, how, || {
            let (response, held) = around_get(&h, &path.replace("{how}", how));
            assert_served(&response, how);
            let body = response.json();
            println!("{what} ({how}): {body}");
            held.assert_bounded(&format!("{what} ({how})"));
            assert_eq!(body["thrown"], 0, "{how}: none refused: {body}");
            assert_eq!(body["firedAfter"], true, "{how}: a timer after: {body}");
            assert_same_process_serves(&h, held.process);
        });
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Red now: no bound; the million were all set (`set` 1,000,000, `thrown`
/// 0), and the engine process rose from 47 MiB to 420 MiB (372 MiB) and was
/// still 376 MiB afterwards, though the code had cleared every one of them;
/// not ended (run 2026-12-04, r1; r2: 47 to 414 MiB, 339 MiB after).
#[test]
fn a_million_timers_set_by_the_native_of_which_10000_are_keep_the_process_within_its_bound() {
    let _lock = locked();
    let h = start_hostile(&MILLION_CALLS);
    let (response, held) = around_get(&h, "/timers-native-set?n=1000000");
    assert_served(&response, "a million timers set");
    let body = response.json();
    println!("a million set: {body}");
    let mut failures = Vec::new();
    collect(&mut failures, "memory", || {
        held.assert_bounded("a million timers set by the native");
    });
    collect(&mut failures, "the bound", || {
        assert_eq!(body["set"], 10_000, "{body}");
        assert_eq!(body["thrown"], 990_000, "{body}");
    });
    collect(&mut failures, "the next request", || {
        assert_same_process_serves(&h, held.process);
    });
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Red now: the million set and cleared through the glue took the engine
/// process from 47 MiB to 436 MiB (388 MiB) and it stayed at 404 MiB; through
/// the natives, in the same process after it, from 406 MiB to 777 MiB (370
/// MiB), 773 MiB after; not ended, served (run 2026-12-04, r2).
#[test]
fn a_million_timers_set_and_cleared_in_one_turn_keep_nothing() {
    let _lock = locked();
    million_each_way(
        "/timers-set-clear?n=1000000&how={how}",
        "a million set and cleared",
    );
}

/// Red now: the million clears of ids that are no timers through the glue
/// took the engine process from 47 MiB to 233 MiB (186 MiB) and it stayed at
/// 184 MiB, not back within 64 MiB; through the natives, after it, from 186
/// MiB to 358 MiB, 313 MiB after; not ended, served (run 2026-12-04, r2).
#[test]
fn a_million_clears_of_ids_that_are_no_timers_do_nothing_and_keep_nothing() {
    let _lock = locked();
    million_each_way(
        "/timers-clear-none?n=1000000&how={how}",
        "a million ids cleared that are no timers",
    );
}

/// Passes now; pins the promise: (runs 2026-12-04, r1, r2) a timeout fires once, in the order of its
/// time; an interval until it is cleared; a timer cleared in its own
/// callback; 10,000 timeouts set at once all fire.
#[test]
fn timers_used_as_they_are_meant_to_be_work_as_before() {
    let _lock = locked();
    let h = start_hostile(&[]);
    let body = served_json(&h, "/timers-plain");
    println!("plain: {body}");
    assert_eq!(
        body["order"]
            .as_array()
            .map(|o| o.iter().take(3).cloned().collect::<Vec<_>>()),
        Some(vec!["t10".into(), "t20".into(), "t30".into()]),
        "in the order of their time: {body}"
    );
    for label in ["t10", "t20", "t30"] {
        assert_eq!(body["counts"][label], 1, "{label} fires once: {body}");
    }
    assert!(
        body["ticksAtClear"].as_u64().is_some_and(|t| t >= 3),
        "an interval ticks until cleared: {body}"
    );
    assert_eq!(
        body["ticksAfter"], body["ticksAtClear"],
        "and not after: {body}"
    );
    assert_eq!(body["selfTicks"], 3, "cleared in its own callback: {body}");
    assert_eq!(body["selfTimeout"], 1, "{body}");
    assert_eq!(body["fired"], 10_000, "10,000 at once all fire: {body}");
}

/// An interval of 0 ms is one timer for as long as it is set and fires until
/// it is cleared: a hundred ticks, cleared, none after; the engine process
/// within its bound.
///
/// Passes now; pins the promise: (runs 2026-12-04, s1, s4) a hundred ticks,
/// none after the clear, the engine process 48 to 50 MiB.
#[test]
fn an_interval_of_0_fires_until_it_is_cleared_and_not_after() {
    let _lock = locked();
    let h = start_hostile(&[]);
    let (response, held) = around_get(&h, "/interval-zero?times=100");
    assert_served(&response, "an interval of 0");
    let body = response.json();
    println!("interval of 0: {body}");
    assert!(
        body["atClear"].as_u64().is_some_and(|c| c >= 100),
        "at least a hundred ticks: {body}"
    );
    assert_eq!(
        body["after"], body["atClear"],
        "none after the clear: {body}"
    );
    held.assert_bounded("an interval of 0");
}

/// An interval of 0 ms never cleared: its request is ended by its own limit
/// (`request-time` set to 3 s), and a request to the same Application beside
/// it is answered `200` within a second meanwhile.
///
/// Passes now; pins the promise: (runs 2026-12-04, s1, s4) ended `500`
/// `x-vm-limit: time` after 3.0 s; the four requests beside it took about
/// 19 ms each.
#[test]
fn an_interval_of_0_never_cleared_ends_its_request_at_its_own_limit() {
    let _lock = locked();
    let h = start_hostile(&[("request-time", 3)]);
    blackbox::engine_memory::warm(&h);
    let (ended, took, beside) = std::thread::scope(|scope| {
        let hostile = scope.spawn(|| {
            let started = std::time::Instant::now();
            let response = h.get("/interval-zero-forever");
            (response, started.elapsed())
        });
        // Beside it, once it is under way.
        let mut beside = Vec::new();
        blackbox::wait::rounds(4, std::time::Duration::from_millis(400), |_| {
            let started = std::time::Instant::now();
            let response = h.get("/wait?ms=10");
            beside.push((response.status, started.elapsed()));
        });
        let (response, took) = hostile.join().unwrap();
        (response, took, beside)
    });
    println!(
        "never cleared: {} x-vm-limit {:?} after {took:?}; beside {beside:?}",
        ended.status,
        ended.header("x-vm-limit")
    );
    let limit = ended.header("x-vm-limit").map(str::to_owned);
    assert!(
        matches!(limit.as_deref(), Some("time" | "cpu")),
        "ended at `request-time` or `request-cpu`, got\n{}",
        ended.describe()
    );
    blackbox::limits::assert_ended_at(&ended, limit.as_deref().unwrap_or("time"), None);
    assert!(
        took < std::time::Duration::from_secs(10),
        "ended within its limits, took {took:?}"
    );
    assert!(
        beside
            .iter()
            .all(|(status, t)| *status == 200 && *t <= std::time::Duration::from_secs(1)),
        "every request beside answered `200` within a second: {beside:?}"
    );
    h.assert_still_served();
}

/// An id names one timer: the native setting a timer under an id that is
/// pending replaces it. Shown from outside: with the id set three times
/// (once by `setTimeout`, twice more by the native, all 60 s), 9,999 other
/// timers can be set and the next is refused (one timer for the id, not
/// three); the id set again at 20 ms runs its callback once, at about 20 ms,
/// and afterwards 10,000 can be set (the 60 s timer it replaced is gone).
///
/// Passes now; pins the promise: (runs 2026-12-04, s1, s4).
#[test]
fn a_native_setting_a_pending_id_again_replaces_its_timer() {
    let _lock = locked();
    let h = start_hostile(&[]);
    let response = h.get("/timer-same-id");
    assert_served(&response, "an id set again");
    let body = response.json();
    println!("same id: {body}");
    assert_eq!(body["fillers"], 9_999, "9,999 beside the one id: {body}");
    assert_range_error_naming_ten_thousand(&body["past"], "the 10,001st with the id set thrice");
    assert_eq!(body["runs"], 1, "the callback ran once: {body}");
    assert!(
        body["firedAfterMs"]
            .as_u64()
            .is_some_and(|ms| (15..=250).contains(&ms)),
        "at the short time: {body}"
    );
    assert_eq!(body["setAfter"], 10_000, "nothing of the id left: {body}");
}
