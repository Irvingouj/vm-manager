//! Reusing an Application name and Version number must run the new bundle.

use std::time::Duration;

use blackbox::admin::{expire_board, platform_sql, start, start_with_board};
use blackbox::api::{assert_served_by, marked_bundle};
use blackbox::engine_process::{
    RECORD_WAIT, engine_of, engines, note_engines, processes_started, wait_for_ended,
    wait_for_started,
};
use blackbox::own_database::{
    Migration, OwnDatabase, literal, own_args, version_body_with_migrations,
};
use blackbox::people::{alice, bob};
use blackbox::{Vm, wait};
use serde_json::json;

// Observe Load before sending any request that could itself start an engine.
fn loaded(vm: &Vm, previous: &[u64]) -> Vec<u64> {
    let starts = wait_for_started(vm, "board", previous.len() + 1);
    let current = u64::from(engine_of(vm, "board"));
    assert!(!previous.contains(&current), "reused process {current}");
    assert_eq!(starts, [previous, &[current]].concat());
    starts
}

#[test]
fn a_replacement_serves_its_own_version_one_without_a_restart() {
    let vm = start_with_board();
    let first = loaded(&vm, &[]);
    let old = note_engines(vm.pid());
    let old_pid = u32::try_from(first[0]).unwrap();
    assert_eq!(old.pids(), [old_pid]);
    let original = vm.get_as(&bob(), "board", "/");
    assert_served_by(&vm, &original, "board", "one", 1);
    assert_eq!(processes_started(&vm, "board"), first);

    expire_board(&vm, &platform_sql(&vm));
    vm.api_as(&alice())
        .create_with_bundle("board", &marked_bundle("replacement"));
    let starts = loaded(&vm, &first);
    let replacement = vm.get_as(&bob(), "board", "/");
    assert_served_by(&vm, &replacement, "board", "replacement", 1);
    assert_eq!(processes_started(&vm, "board"), starts);

    // Cleanup may already have reaped the old child. If it is still ours,
    // end only the single process captured before replacement, by start time.
    if engines(&vm).contains(&old_pid) {
        old.end();
        let ended = wait_for_ended(&vm, "board", 1, RECORD_WAIT);
        assert_eq!(ended[0]["process"], old_pid);
        let after_exit = vm.get_as(&bob(), "board", "/");
        assert_served_by(&vm, &after_exit, "board", "replacement", 1);
        assert_eq!(processes_started(&vm, "board"), starts);
    }
}

fn run_digest(vm: &Vm, marker: &str, previous: &[u64]) -> Vec<u64> {
    // The marker belongs to the code. Both submissions are identical.
    let write = own_args(
        "user",
        &format!("INSERT INTO effects (marker) VALUES ({})", literal(marker)),
    );
    let bundle = format!(
        "{}
         globalThis.default.job = async () => {{
           const result = await env.VM.invoke('execute', {write});
           if (result.error) throw new Error('write failed');
         }};",
        marked_bundle("board")
    );
    let migration = Migration::new(
        "0000_effects",
        &["CREATE TABLE effects (marker text PRIMARY KEY NOT NULL);"],
    );
    let mut version = version_body_with_migrations(&bundle, &[], &[migration]);
    version["declared_access"]["jobs"] = json!(["digest"]);
    let owner = vm.api_as(&alice());
    owner.create_application("board").expect_status(201);
    owner
        .send_version_verified("board", &version)
        .expect_status(201);
    let starts = loaded(vm, previous);
    let db = OwnDatabase::find(vm.platform(), "board").unwrap();
    assert!(db.column("SELECT marker FROM effects").is_empty());

    let path = "/v1/applications/board/jobs";
    let job = owner
        .post(path, &json!({"name":"digest"}))
        .expect_status(201)
        .json();
    let listed = wait::poll_until(
        Duration::from_secs(25),
        Duration::from_millis(80),
        || owner.get(path).expect_status(200).json(),
        |list| list["jobs"][0]["state"] == "succeeded",
    );
    let done = &listed["jobs"][0];
    assert_eq!(done["id"], job["id"]);
    assert_eq!(done["state"], "succeeded", "{listed}");
    let request = done["last_run"]["request"].as_str().unwrap();
    assert_eq!(vm.records_of_id(request).request["version"], 1);
    assert_eq!(db.column("SELECT marker FROM effects"), [marker]);
    assert_eq!(processes_started(vm, "board"), starts);
    starts
}

#[test]
fn a_replacement_runs_its_own_version_one_job_without_a_restart() {
    let vm = start();
    let first = run_digest(&vm, "original-job", &[]);
    expire_board(&vm, &platform_sql(&vm));
    run_digest(&vm, "replacement-job", &first);
}
