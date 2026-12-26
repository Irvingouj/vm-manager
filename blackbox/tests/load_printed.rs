//! What a refused load printed, and what the program's log says of it
//! (CONTRACT.md, "A Version is made only of a bundle that loads": `printed`
//! in every refusal, its bounds; "The program's log": `printed` records with
//! a null `request`, `version-not-loaded`, an `uncaught` record with a null
//! `request`; the load's lines in no entry of the Application's logs).
//!
//! Red now: every bundle is a Version (`201`).

use blackbox::Vm;
use blackbox::api::marked_bundle;
use blackbox::load::assert_refused;
use blackbox::logs::logs;
use blackbox::people::alice;
use blackbox::records::{application_of, event, request_of};
use serde_json::{Value, json};

const PRINTS_THEN_THROWS: &str = "console.log(\"LOAD-LOG-1\");\nconsole.warn(\"LOAD-WARN-2\");\nconsole.error(\"LOAD-ERROR-3\");\nthrow new Error(\"LOAD-THROWN-4\");\n";

#[test]
fn the_refusal_holds_the_lines_printed_with_their_levels_and_the_log_says_it() {
    let vm = Vm::with_stand_in(&[]);
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    api.create_with_bundle("board", &marked_bundle("kept"));
    let answer = api.send_bundle_verified("board", PRINTS_THEN_THROWS);
    let error = assert_refused(&answer, "load-threw");
    let printed: Vec<(Value, Value)> = error["printed"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|p| (p["level"].clone(), p["message"].clone()))
        .collect();
    assert_eq!(
        printed,
        [
            (json!("log"), json!("LOAD-LOG-1")),
            (json!("warn"), json!("LOAD-WARN-2")),
            (json!("error"), json!("LOAD-ERROR-3")),
        ],
        "{error}"
    );
    // The program's log.
    let not_loaded = vm.wait_for_record("a `version-not-loaded` record", |r| {
        event(r) == "version-not-loaded"
    });
    assert_eq!(not_loaded["application"], "board", "{not_loaded}");
    assert_eq!(not_loaded["user"], "alice", "{not_loaded}");
    assert_eq!(not_loaded["reason"], "load-threw", "{not_loaded}");
    let uncaught = vm.wait_for_record("an `uncaught` record of the load", |r| {
        event(r) == "uncaught" && application_of(r) == Some("board")
    });
    assert!(
        request_of(&uncaught).is_none(),
        "a null `request`: {uncaught}"
    );
    assert!(uncaught.to_string().contains("LOAD-THROWN-4"), "{uncaught}");
    for line in ["LOAD-LOG-1", "LOAD-WARN-2", "LOAD-ERROR-3"] {
        let record = vm.wait_for_record(&format!("a `printed` record of {line}"), |r| {
            event(r) == "printed" && r["message"] == line
        });
        assert!(request_of(&record).is_none(), "a null `request`: {record}");
    }
    // No entry of the Application's logs has them.
    let answer = logs(&api, "board", "");
    answer.expect_status(200);
    for line in ["LOAD-LOG-1", "LOAD-WARN-2", "LOAD-ERROR-3", "LOAD-THROWN-4"] {
        assert!(
            !answer.text().contains(line),
            "{line} in the logs: {}",
            answer.text()
        );
    }
}

#[test]
fn printed_is_bounded_to_200_lines_and_a_line_to_8192_bytes() {
    let vm = Vm::with_stand_in(&[]);
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    api.create_application("board").expect_status(201);
    let many =
        "for (let i = 0; i < 201; i++) console.log(\"line \" + i);\nthrow new Error(\"MANY\");\n";
    let error = assert_refused(&api.send_bundle_verified("board", many), "load-threw");
    let printed = error["printed"].as_array().cloned().unwrap_or_default();
    assert_eq!(printed.len(), 200, "201 lines give 200");
    assert_eq!(printed[0]["message"], "line 0");
    assert_eq!(printed[199]["message"], "line 199");
    let long = "console.log(\"x\".repeat(9000));\nthrow new Error(\"LONG\");\n";
    let error = assert_refused(&api.send_bundle_verified("board", long), "load-threw");
    let kept = error["printed"][0]["message"].as_str().unwrap_or_default();
    assert!(
        (8191..=8192).contains(&kept.len()) && kept.chars().all(|c| c == 'x'),
        "a line of 9,000 bytes is cut to 8,192: {} bytes",
        kept.len()
    );
}

#[test]
fn a_load_not_finished_says_its_limit_in_the_log() {
    let vm = Vm::with_stand_in(&[]);
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    api.create_application("board").expect_status(201);
    // Worst case while red: `201` at once.
    let error = assert_refused(
        &api.send_bundle_verified("board", "for (;;) {}\n"),
        "load-not-finished",
    );
    let record = vm.wait_for_record("a `version-not-loaded` record", |r| {
        event(r) == "version-not-loaded"
    });
    assert_eq!(record["limit"], error["limit"], "{record}");
}
