//! Retained timer memory, separately from the 10,001st timer check.
//! Worst case while red: one million queued messages (about 390 MiB
//! in the original measurements). Fresh program per variant, 768 MiB cap.
use blackbox::body::collect;
use blackbox::engine_memory::{
    MILLION_CALLS, around_get, assert_same_process_serves, assert_served, start_hostile,
};
use blackbox::memory_cap::locked;

/// A request that does `path` (`{how}` in it) once through the glue and once
/// through the natives: each served, `thrown` 0, a timer after it fires,
/// the engine process within its bound and the same afterwards. Every case
/// is run before the test fails.
fn million_each_way(path: &str, what: &str) {
    let mut failures = Vec::new();
    for how in ["glue", "native"] {
        collect(&mut failures, how, || {
            let h = start_hostile(&MILLION_CALLS);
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

#[test]
fn a_million_timers_set_by_the_native_of_which_10000_are_keep_the_process_within_its_bound() {
    let _lock = locked();
    let h = start_hostile(&MILLION_CALLS);
    // Stop at the first excess timer on an engine without the limit.
    let probe = h.get("/timers-native-set?n=10001");
    assert_served(&probe, "pending timer bound");
    assert_eq!(probe.json()["thrown"], 1);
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

#[test]
fn a_million_timers_set_and_cleared_in_one_turn_keep_nothing() {
    let _lock = locked();
    million_each_way(
        "/timers-set-clear?n=1000000&how={how}",
        "a million set and cleared",
    );
}

#[test]
fn a_million_clears_of_ids_that_are_no_timers_do_nothing_and_keep_nothing() {
    let _lock = locked();
    million_each_way(
        "/timers-clear-none?n=1000000&how={how}",
        "a million ids cleared that are no timers",
    );
}
