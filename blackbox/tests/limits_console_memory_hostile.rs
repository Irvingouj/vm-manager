//! Nine 32 MiB lines cross the 256 MiB bound if copied and retained.
//! At most 288 MiB of input while red; one program, 768 MiB watchdog.
use blackbox::body::collect;
use blackbox::engine_memory::{
    MILLION_CALLS, around_get, assert_same_process_serves, assert_served, start_hostile,
};
use blackbox::memory_cap::locked;
const LINE: usize = 65_536;

#[test]
fn a_line_of_32_mib_handed_to_the_console_s_native_nine_times_keeps_the_process_within_its_bound() {
    let _lock = locked();
    let h = start_hostile(&MILLION_CALLS);
    let (response, held) = around_get(&h, "/console-native?mib=32&times=9");
    assert_served(&response, "nine lines of 32 MiB");
    let records = h.printed_of(&response);
    let mut failures = Vec::new();
    collect(&mut failures, "memory", || {
        held.assert_bounded("nine lines of 32 MiB to the native");
    });
    collect(&mut failures, "records", || {
        assert_eq!(records.len(), 9, "nine records, one a line");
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
