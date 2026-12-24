//! Bounded concurrent probes: at most 10,001 timer attempts, 10,000
//! invalid reads, 32 MiB of stream errors and 1 MiB of console input
//! while red. One program at a time, capped at 768 MiB.

use std::thread;
use std::time::Duration;

use blackbox::engine_memory::{around, assert_same_process_serves, assert_served, start_hostile};
use blackbox::limits::{APP, OTHER};
use blackbox::memory_cap::locked;
use blackbox::people::alice;
use blackbox::records::event;
use blackbox::wait;

#[test]
fn other_requests_are_served_while_native_work_is_pending() {
    let _lock = locked();
    let h = start_hostile(&[]);
    let (hostile, held) = around(&h, || {
        thread::scope(|scope| {
            let hostile = scope.spawn(|| h.get("/hostile-all"));
            wait::until(
                "the hostile request given to the code",
                Duration::from_secs(10),
                Duration::from_millis(10),
                || {
                    h.vm()
                        .records()
                        .iter()
                        .any(|r| event(r) == "printed" && r["message"] == "hostile started")
                        .then_some(())
                },
            );
            for app in [APP, OTHER] {
                let response = h
                    .vm()
                    .request(app, "/wait?ms=10")
                    .as_user(&alice())
                    .timeout(Duration::from_secs(10))
                    .send();
                assert_served(&response, app);
            }
            assert!(
                !hostile.is_finished(),
                "both probes must overlap the hostile request"
            );
            hostile.join().unwrap()
        })
    });
    assert_served(&hostile, "the hostile request");
    assert_eq!(hostile.json()["steps"]["timers"]["set"], 10_000);
    held.assert_bounded("each hostile thing in one request");
    assert_same_process_serves(&h, held.process);
}
