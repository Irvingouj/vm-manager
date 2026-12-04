//! Texts read out of the engine to their bound (CONTRACT.md, "Limits per
//! request: What the engine process holds for a request beside its memory
//! is bounded"): a line the code hands the console's native itself
//! (`__console_log(level, text)`, past `console`) is read to the 65,536
//! bytes of "One line of the program's log is bounded"; an error that ends a
//! request or a load (thrown in the handler, the handler's promise rejected,
//! thrown at the top of the module), its message and its stack together, to
//! the 16,384 bytes of an `uncaught` record: an error whose message is
//! 16 MiB has its record, cut and marked `"truncated": true`, as one of
//! 20,000 bytes has, and the request is answered the fixed `500` as code
//! that throws is.
//!
//! The fixtures are `limits.js` (`/console-native`, `/throw-long`,
//! `/reject-long`) and `throws-long-at-load.js`. The request that hands a
//! line of 32 MiB to the native a thousand times is given `request-cpu`
//! 60,000 ms and `request-time` 120 s (`engine_memory::MILLION_CALLS`).
//!
//! The harness's reader keeps a line of the program's log of at most
//! 256 KiB (`blackbox/src/log.rs`): a record of 32 MiB is no record the test
//! can see.
//!
//! Hostile: one program at a time (`locked`), the rig's cap 3,072 MiB on the
//! program and its engine processes. Worst case while red: a thousand
//! copies of a 32 MiB line leave the engine process one after the other
//! (32 GiB sent through the program's log one record at a time; the
//! program's memory holds one at a time) and the engine process holds what
//! it copies until its own 2 GiB; the run is bounded by `request-time`.

use blackbox::Vm;
use blackbox::body::collect;
use blackbox::engine_memory::{
    MILLION_CALLS, around_get, assert_same_process_serves, assert_served, start_hostile,
};
use blackbox::load::LoadsThenFails;
use blackbox::memory_cap::locked;
use blackbox::people::alice;

const LINE: usize = 65_536;
const ERROR: usize = 16_384;
const MIB: usize = 1024 * 1024;

/// Fails unless `response` is the fixed `500` of code that throws (no
/// `x-vm-limit`) with one `uncaught` record cut at 16,384 bytes,
/// `truncated` true.
fn assert_uncaught_cut(vm: &Vm, response: &blackbox::Response, what: &str) {
    assert_eq!(response.status, 500, "{what}: {}", response.describe());
    assert!(
        response.header("x-vm-limit").is_none(),
        "{what}: the fixed `500` of code that throws, no `x-vm-limit`\n{}",
        response.describe()
    );
    let records = vm.records_of(response);
    let uncaught = records.uncaught();
    println!(
        "{what}: records {:?}",
        records
            .all
            .iter()
            .map(|r| (
                blackbox::records::event(r).to_owned(),
                r["error"].as_str().map(str::len),
                r["truncated"].clone()
            ))
            .collect::<Vec<_>>()
    );
    assert_eq!(uncaught.len(), 1, "{what}: one `uncaught` record");
    let error = uncaught[0]["error"].as_str().unwrap_or_default();
    assert!(
        error.len() <= ERROR && error.len() >= ERROR - 3,
        "{what}: the record's `error` cut at 16,384 bytes, got {}",
        error.len()
    );
    assert_eq!(uncaught[0]["truncated"], true, "{what}");
}

/// Passes now; pins the promise: (run 2026-12-04, r4).
#[test]
fn a_line_handed_to_the_console_s_native_is_cut_at_65536_bytes() {
    let _lock = locked();
    let h = start_hostile(&MILLION_CALLS);
    let mut failures = Vec::new();
    collect(&mut failures, "an empty line", || {
        let response = h.get("/console-native?mib=0&times=1");
        assert_served(&response, "an empty line");
        let records = h.printed_of(&response);
        assert_eq!(records.len(), 1, "{records:?}");
        assert!(records[0].get("truncated").is_none(), "{records:?}");
    });
    collect(&mut failures, "a line of 32 MiB once", || {
        let response = h.get("/console-native?mib=32&times=1");
        assert_served(&response, "a line of 32 MiB");
        let records = h.printed_of(&response);
        assert_eq!(records.len(), 1, "one record");
        assert_eq!(records[0]["message"].as_str().map(str::len), Some(LINE));
        assert_eq!(records[0]["truncated"], true);
    });
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Passes now; pins the promise: (run 2026-12-04, r4) a thousand records of
/// 65,536 bytes, `truncated`, the engine process within its bound.
#[test]
fn a_line_of_32_mib_handed_to_the_console_s_native_a_thousand_times_keeps_the_process_within_its_bound()
 {
    let _lock = locked();
    let h = start_hostile(&MILLION_CALLS);
    let (response, held) = around_get(&h, "/console-native?mib=32&times=1000");
    assert_served(&response, "a thousand lines of 32 MiB");
    let records = h.printed_of(&response);
    let mut failures = Vec::new();
    collect(&mut failures, "memory", || {
        held.assert_bounded("a thousand lines of 32 MiB to the native");
    });
    collect(&mut failures, "records", || {
        assert_eq!(records.len(), 1000, "a thousand records, one a line");
        assert!(
            records.iter().all(
                |r| r["message"].as_str().map(str::len) == Some(LINE) && r["truncated"] == true
            ),
            "each record 65,536 bytes and `truncated`"
        );
    });
    collect(&mut failures, "the next request", || {
        assert_same_process_serves(&h, held.process);
    });
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Thrown in the handler (20,000 bytes and 16 MiB), and the handler's
/// promise rejected (16 MiB).
///
/// Red now: 20,000 bytes are cut (16,384, `truncated`), but an error of
/// 16 MiB, thrown or rejected, has a record whose `error` is "a thrown value
/// that cannot be shown" (35 bytes), no `truncated`; the `500` is the fixed
/// one and the engine process rose 1 MiB (run 2026-12-04, r4).
#[test]
fn an_error_of_16_mib_that_ends_a_request_has_its_uncaught_record_cut_at_16384() {
    let _lock = locked();
    let h = start_hostile(&[]);
    let mut failures = Vec::new();
    for path in [
        "/throw-long?before=20000".to_owned(),
        format!("/throw-long?before={}", 16 * MIB),
        format!("/reject-long?before={}", 16 * MIB),
    ] {
        collect(&mut failures, &path, || {
            let (response, held) = around_get(&h, &path);
            assert_uncaught_cut(h.vm(), &response, &path);
            held.assert_bounded(&path);
        });
    }
    h.assert_still_served();
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// Thrown at the top of the module, in a request (the Version loaded at its
/// deploy and throws at load from a moment on: `LoadsThenFails`).
///
/// Passes now; pins the promise: (run 2026-12-04, r4).
#[test]
fn an_error_of_16_mib_thrown_at_load_has_its_uncaught_record_cut_at_16384() {
    let _lock = locked();
    let h = start_hostile(&[]);
    LoadsThenFails::new().install_of(h.vm(), "broken", "throws-long-at-load.js");
    let response = h
        .vm()
        .request("broken", "/")
        .as_user(&alice())
        .timeout(blackbox::limits::REQUEST_WAIT)
        .send();
    assert_uncaught_cut(h.vm(), &response, "thrown at load");
    h.assert_still_served();
}
