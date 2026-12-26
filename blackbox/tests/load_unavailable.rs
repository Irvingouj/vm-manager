//! When the program cannot load, the Version is not made (CONTRACT.md, "A
//! Version is made only of a bundle that loads": "When the program cannot
//! load (no engine process can be had: the processes' bound, a back-off
//! after a fall, ...) ... `503` `unavailable` with `retry-after`, nothing
//! changed").
//!
//! The way in: the Application's engine process is ended (SIGKILL) five
//! times, each soon after it started, so that it is in the wait of "An
//! Application that falls again and again" (250 ms after the first early
//! fall, doubling: 4 s after the fifth). A Version sent at once falls in
//! that wait.
//!
//! Red now: the Version is made (`201`), since no bundle is loaded when it
//! is sent.

use std::time::Duration;

use blackbox::Vm;
use blackbox::api::{assert_api_error, marked_bundle};
use blackbox::engine_process::{engine_of, signal_engine, wait_for_ended, wait_for_started};
use blackbox::people::{alice, installer};
use blackbox::wait::poll_until;

const APP: &str = "falls";
const FALLS: usize = 5;

#[test]
fn a_version_sent_while_the_application_waits_after_its_falls_is_503_and_not_made() {
    let vm = Vm::with_stand_in(&[]);
    vm.install(APP, &marked_bundle("first"));
    for fall in 0..FALLS {
        // Out of the wait after the last fall (at most 2 s here).
        let answer = poll_until(
            Duration::from_secs(10),
            Duration::from_millis(100),
            || vm.get_as(&alice(), APP, "/"),
            |answer| answer.status == 200,
        );
        answer.expect_status(200);
        wait_for_started(&vm, APP, fall + 1);
        let pid = engine_of(&vm, APP);
        signal_engine(&vm, pid, "KILL");
        wait_for_ended(&vm, APP, fall + 1, Duration::from_secs(10));
    }
    let api = vm.api_as(&installer());
    let sent = api.send_bundle_verified(APP, &marked_bundle("second"));
    assert_api_error(&sent, 503, "unavailable");
    assert!(
        sent.header("retry-after")
            .is_some_and(|s| s.parse::<u64>().is_ok_and(|s| s >= 1)),
        "a `retry-after` of whole seconds: {}",
        sent.describe()
    );
    let versions = api.versions(APP);
    assert_eq!(versions.len(), 1, "no Version made: {versions:?}");
    assert_eq!(api.application(APP)["serving_version"], 1);
}
