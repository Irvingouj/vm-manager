//! A bundle that loads is deployed as before (CONTRACT.md, "A Version is
//! made only of a bundle that loads": "A bundle that loads is deployed as
//! before"; "The load": what it prints goes to the program's log with a
//! null `request`, "and nowhere else"; "The program's log": "A load that
//! succeeds has no record of its own").

use std::time::{Duration, Instant};

use blackbox::Vm;
use blackbox::api::marked_bundle;
use blackbox::logs::logs;
use blackbox::people::alice;
use blackbox::records::{event, request_of};
use blackbox::wait;

/// The longest a Version of a small bundle may take: the load's 30 seconds.
const LOAD_TIME: Duration = Duration::from_secs(30);

fn keys(value: &serde_json::Value) -> Vec<String> {
    let mut keys: Vec<String> = value
        .as_object()
        .map(|o| o.keys().cloned().collect())
        .unwrap_or_default();
    keys.sort();
    keys
}

/// Passes now; pins the `201` and its members for a bundle that loads,
/// with top-level work or without, and the load's time.
#[test]
fn a_bundle_that_loads_is_201_with_the_same_members_within_the_load_s_time() {
    let vm = Vm::with_stand_in(&[]);
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    api.create_application("board").expect_status(201);
    let started = Instant::now();
    let plain = api.send_bundle_verified("board", &marked_bundle("plain"));
    assert!(started.elapsed() < LOAD_TIME, "{:?}", started.elapsed());
    plain.expect_status(201);
    let worked = format!(
        "let total = 0;\nfor (let i = 0; i < 100000; i++) total += i;\nconsole.log(\"LOAD-OK-PRINT \" + total);\n{}",
        marked_bundle("worked")
    );
    let started = Instant::now();
    let second = api.send_bundle_verified("board", &worked);
    assert!(started.elapsed() < LOAD_TIME, "{:?}", started.elapsed());
    second.expect_status(201);
    assert_eq!(keys(&plain.json()), keys(&second.json()));
    assert_eq!(second.json()["number"], 2, "{}", second.text());
}

/// Red now: no bundle is loaded when it is sent, so nothing is printed
/// before a request.
#[test]
fn what_a_successful_load_prints_is_in_the_program_s_log_only() {
    let vm = Vm::with_stand_in(&[]);
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    api.create_application("board").expect_status(201);
    let bundle = format!(
        "console.log(\"LOAD-OK-PRINT\");\n{}",
        marked_bundle("printing")
    );
    api.send_bundle_verified("board", &bundle)
        .expect_status(201);
    let printed = vm.wait_for_record("the load's `printed` record, before any request", |r| {
        event(r) == "printed" && r["message"] == "LOAD-OK-PRINT"
    });
    assert!(
        request_of(&printed).is_none(),
        "a null `request`: {printed}"
    );
    assert!(
        !vm.records()
            .iter()
            .any(|r| event(r) == "version-not-loaded"),
        "a load that succeeds has no record of its own"
    );
    wait::rounds(10, Duration::from_millis(100), |_| {
        let answer = logs(&api, "board", "");
        answer.expect_status(200);
        assert!(
            !answer.text().contains("LOAD-OK-PRINT"),
            "the load's line in the Application's logs: {}",
            answer.text()
        );
    });
}
