//! Native console and uncaught errors. At most one 32 MiB text while red.
//! One program at a time under the 768 MiB watchdog.

use blackbox::Vm;
use blackbox::body::collect;
use blackbox::engine_memory::{MILLION_CALLS, around_get, assert_served, start_hostile};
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

/// Thrown in the handler (20,000 bytes and 16 MiB), and the handler's
/// promise rejected (16 MiB).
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
