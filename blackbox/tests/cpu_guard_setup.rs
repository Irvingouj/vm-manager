//! Initial CPU guard setup failures (CONTRACT.md, "Initial CPU guard setup
//! failures (chosen by the agent)"): when Linux cannot create the POSIX CPU
//! timer for a nonzero CPU budget, every attempt to evaluate Application
//! code is refused at the CPU limit before any of its code runs. The child
//! `vibe serve` is started under `prlimit --sigpending=0:0` so that
//! `timer_create` fails; only that disposable child inherits the limit.
//!
//! Covers the ordinary request of an existing Version (`500` with
//! `x-vm-limit: cpu`, its `request` record, the Application log's `cpu`
//! limit row and existing CPU-limit `uncaught` record, and no top-level,
//! handler, print or host call from the fixture), a new Version load (`422`
//! `load-not-finished` with `limit: cpu`, `printed: []`, the
//! `version-not-loaded` record with no `uncaught` record, and no Version
//! number used or state changed), the normal control on an ordinary child,
//! and recovery on an ordinary child against the same platform after the
//! limited child's failed load consumed no Version number.

#![cfg(target_os = "linux")]

use blackbox::Vm;
use blackbox::api::{assert_served_by, marked_bundle, state_of};
use blackbox::limits::assert_ended_at;
use blackbox::load::assert_refused;
use blackbox::logs::wait_for_entry;
use blackbox::people::alice;
use blackbox::postgres::Platform;
use blackbox::records::{application_of, event, request_of};
use blackbox::vm::{VmOptions, fixture_bundle};
use serde_json::json;

const APP: &str = "guarded";
const FIXTURE: &str = "cpu-guard-markers.js";
const LOAD_MARKER: &str = "cpu-guard: loaded";
const HANDLER_MARKER: &str = "cpu-guard: handled";
const CPU_LIMIT_ERROR: &str = "the request used more CPU time than it may";

/// An ordinary disposable child: no `prlimit`, with the stand-in Sign-in.
fn ordinary_child(platform: Option<&Platform>) -> Vm {
    let options = VmOptions::new().stand_in_sign_in();
    let options = match platform {
        Some(platform) => options.platform(platform),
        None => options,
    };
    Vm::start(&options)
}

/// Preinstalls [`FIXTURE`] as the only Version of [`APP`] on a disposable
/// program, stops that program and returns its platform.
fn preinstall_fixture() -> Platform {
    let vm = ordinary_child(None);
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    let version = api.create_with_bundle(APP, &fixture_bundle(FIXTURE));
    assert_eq!(version["number"], 1, "{version}");
    let platform = vm.platform().clone();
    drop(vm);
    platform
}

/// A disposable child whose initial CPU guard cannot be set up: its own
/// `timer_create` fails because it inherits `RLIMIT_SIGPENDING` of zero.
fn cpu_guard_failing_child(platform: &Platform) -> Vm {
    Vm::start(
        &VmOptions::new()
            .stand_in_sign_in()
            .platform(platform)
            .zero_pending_signals(),
    )
}

/// All `printed` messages of the program's log so far.
fn printed_messages(vm: &Vm) -> Vec<String> {
    vm.records()
        .into_iter()
        .filter(|record| event(record) == "printed")
        .filter_map(|record| record["message"].as_str().map(str::to_owned))
        .collect()
}

/// Fails unless no fixture marker was printed anywhere in the program's log.
fn assert_no_fixture_print(vm: &Vm) {
    let printed = printed_messages(vm);
    for marker in [LOAD_MARKER, HANDLER_MARKER] {
        assert!(
            !printed.iter().any(|message| message == marker),
            "expected {marker:?} never printed by Application code, got {printed:?}"
        );
    }
}

/// The fixture serves on an ordinary disposable child and its top-level and
/// handler both run; it is the normal control for the limited child.
#[test]
fn the_fast_fixture_loads_and_serves_on_an_ordinary_child() {
    let vm = ordinary_child(None);
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    let created = api.create_with_bundle(APP, &fixture_bundle(FIXTURE));
    assert_eq!(created["number"], 1, "{created}");
    let answer = vm.get_as(&alice(), APP, "/");
    assert_eq!(answer.status, 200, "{}", answer.describe());
    assert_eq!(
        answer.json()["marker"],
        "cpu-guard",
        "{}",
        answer.describe()
    );

    let printed = vm.wait_for_record("the fixture's top-level print", |record| {
        event(record) == "printed" && record["message"] == LOAD_MARKER
    });
    assert!(
        request_of(&printed).is_none(),
        "a load print has no request: {printed}"
    );
    let handled = vm.wait_for_record("the fixture's handler print", |record| {
        event(record) == "printed" && record["message"] == HANDLER_MARKER
    });
    assert_eq!(
        request_of(&handled),
        Some(answer.request_id().as_str()),
        "{handled}"
    );
    let records = vm.records_of(&answer);
    assert!(
        records
            .host_calls()
            .iter()
            .any(|call| call["operation"] == "whoami"),
        "expected the fixture handler to call `whoami`, got {:?}",
        records.all
    );
}

/// An existing Version's request under the limited child is answered the
/// fixed `500` at the CPU limit: no fixture code runs, and the request
/// record, Application log and program log say `cpu`.
#[test]
fn an_existing_version_request_under_a_cpu_guard_failing_child_is_refused_before_any_code_runs() {
    let platform = preinstall_fixture();
    let vm = cpu_guard_failing_child(&platform);
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    let before = state_of(&api, APP);

    let answer = vm.get_as(&alice(), APP, "/");
    assert_ended_at(&answer, "cpu", Some(2000));

    let records = vm.records_of(&answer);
    assert_eq!(records.request["limit"], "cpu", "{}", records.request);
    assert_eq!(records.request["version"], 1, "{}", records.request);
    assert!(
        records.printed().is_empty(),
        "expected no `printed` record for the request, got {:?}",
        records.printed()
    );
    assert!(
        records.host_calls().is_empty(),
        "expected no `host-call` record for the request, got {:?}",
        records.host_calls()
    );
    let uncaught = records.uncaught();
    assert_eq!(
        uncaught.len(),
        1,
        "expected the existing CPU `uncaught` record for the request, got {:?}",
        records.all
    );
    let uncaught_error = uncaught[0]["error"].as_str().unwrap_or_default();
    assert_eq!(
        uncaught_error, CPU_LIMIT_ERROR,
        "expected the existing CPU-limit `uncaught` record, got {}",
        uncaught[0]
    );

    assert_no_fixture_print(&vm);

    let (entry, _) = wait_for_entry(&api, APP, &answer.request_id());
    assert_eq!(entry["status"], 500, "{entry}");
    assert_eq!(entry["version"], 1, "{entry}");
    assert_eq!(entry["printed"], json!([]), "{entry}");
    assert_eq!(
        entry["limits"],
        json!([{ "limit": "cpu", "operation": null, "times": 1 }]),
        "{entry}"
    );
    let logged_uncaught = entry["uncaught"].as_array().cloned().unwrap_or_default();
    assert_eq!(logged_uncaught.len(), 1, "{entry}");
    assert_eq!(logged_uncaught[0].as_str(), Some(uncaught_error), "{entry}");

    assert_eq!(
        state_of(&api, APP),
        before,
        "the serving Version state must be unchanged"
    );
}

/// A new Version load under the limited child is refused `422`
/// `load-not-finished` at the CPU limit before the bundle's top level runs:
/// nothing is printed, no Version number is used and the state is unchanged.
#[test]
fn a_new_version_load_under_a_cpu_guard_failing_child_is_refused_before_any_code_runs() {
    let platform = preinstall_fixture();
    let vm = cpu_guard_failing_child(&platform);
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    let before = state_of(&api, APP);

    let refused = api.send_bundle_verified(APP, &fixture_bundle(FIXTURE));
    let error = assert_refused(&refused, "load-not-finished");
    assert_eq!(error["limit"], "cpu", "{error}");
    assert_eq!(error["printed"], json!([]), "{error}");

    let not_loaded = vm.wait_for_record("a `version-not-loaded` record", |record| {
        event(record) == "version-not-loaded" && application_of(record) == Some(APP)
    });
    assert_eq!(not_loaded["reason"], "load-not-finished", "{not_loaded}");
    assert_eq!(not_loaded["limit"], "cpu", "{not_loaded}");
    assert_eq!(not_loaded["user"], "alice", "{not_loaded}");
    // A subsequent request is a barrier after the load: once its own
    // `request` record is in the log, every earlier record of the refused
    // load has settled.
    let barrier = api.me();
    barrier.expect_status(200);
    vm.records_of(&barrier);
    let uncaught_of_load: Vec<serde_json::Value> = vm
        .records()
        .into_iter()
        .filter(|record| {
            event(record) == "uncaught"
                && application_of(record) == Some(APP)
                && request_of(record).is_none()
        })
        .collect();
    assert!(
        uncaught_of_load.is_empty(),
        "expected no `uncaught` record for a load ended at a limit, got {uncaught_of_load:?}"
    );
    assert_no_fixture_print(&vm);

    let after = state_of(&api, APP);
    assert_eq!(
        after, before,
        "no Version made, no number used and state unchanged"
    );
    assert_eq!(after.0["serving_version"], 1, "{}", after.0);
    assert_eq!(after.0["latest_version"], 1, "{}", after.0);
    assert_eq!(after.1.len(), 1, "{:?}", after.1);
}

/// After the limited child, an ordinary disposable child on the same
/// platform serves the existing Version and a normal benign Version load
/// advances the state without a redeploy of the old Version. The limited
/// child's failed load consumed no Version number.
#[test]
fn an_ordinary_child_after_a_cpu_guard_failing_child_serves_and_loads_normally() {
    let platform = preinstall_fixture();
    {
        let limited = cpu_guard_failing_child(&platform);
        let api = limited.api_as(&alice().in_groups(&["staff"]));
        let before = state_of(&api, APP);
        let refused = limited.get_as(&alice(), APP, "/");
        assert_ended_at(&refused, "cpu", Some(2000));
        let refused_load = api.send_bundle_verified(APP, &fixture_bundle(FIXTURE));
        let error = assert_refused(&refused_load, "load-not-finished");
        assert_eq!(error["limit"], "cpu", "{error}");
        assert_eq!(
            state_of(&api, APP),
            before,
            "the failed Version submission changes no state"
        );
    }

    let vm = ordinary_child(Some(&platform));
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    let existing = vm.get_as(&alice(), APP, "/");
    assert_eq!(existing.status, 200, "{}", existing.describe());
    assert_eq!(
        existing.json()["marker"],
        "cpu-guard",
        "{}",
        existing.describe()
    );
    let handled = vm.wait_for_record(
        "the existing Version's handler print after recovery",
        |record| event(record) == "printed" && record["message"] == HANDLER_MARKER,
    );
    assert_eq!(
        request_of(&handled),
        Some(existing.request_id().as_str()),
        "{handled}"
    );

    let next = api.send_bundle_verified(APP, &marked_bundle("recovered"));
    next.expect_status(201);
    assert_eq!(next.json()["number"], 2, "{}", next.text());
    let (application, versions) = state_of(&api, APP);
    assert_eq!(application["serving_version"], 2, "{application}");
    assert_eq!(application["latest_version"], 2, "{application}");
    assert_eq!(versions.len(), 2, "{versions:?}");
    assert_served_by(&vm, &vm.get_as(&alice(), APP, "/"), APP, "recovered", 2);
}
