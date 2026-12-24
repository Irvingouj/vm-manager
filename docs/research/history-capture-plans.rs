//! Feasibility check only. See history-capture-plans.md.
use blackbox::history::APP;
use blackbox::own_database::{Migration, Own, version_body_with_migrations};
use blackbox::people::alice;
use blackbox::transactions::{FIXTURE, TX_REQUEST_TIMEOUT, Target, begin, commit, execute_in};
use blackbox::vm::fixture_bundle;
use serde_json::json;

#[test]
fn check_plan_invalidation() {
    let own = Own::start();
    let migration = Migration::new(
        "0000_items",
        &["CREATE TABLE items(id int PRIMARY KEY, v int NOT NULL);"],
    );
    own.create(APP);
    let version = version_body_with_migrations(&fixture_bundle(FIXTURE), &[], &[migration]);
    assert_eq!(own.send_body(APP, &version).status, 201);
    let server = own
        .own_database(APP)
        .superuser()
        .value("SHOW server_version_num")
        .unwrap()
        .parse::<u32>()
        .unwrap();

    // Use the same operation and transaction for the controls and the treatment.
    // Count only: no identity fields leave the database.
    let control = execute_in("t", "SELECT count(*)::int FROM vm.identity()");
    let steps = [
        begin(Target::Own("user"), "write", "t"),
        control.clone(),
        execute_in("t", "DISCARD PLANS"),
        control,
        commit("t"),
    ];
    let (_, answers) = own.run_body(
        &alice(),
        APP,
        &json!({ "steps": steps }),
        TX_REQUEST_TIMEOUT,
    );
    assert_eq!(answers.len(), steps.len());
    assert!(answers[0]["ok"]["tx"].is_string());
    assert!(answers[4]["ok"].is_object());
    for i in [1, 3] {
        assert_eq!(answers[i]["ok"]["rows"], json!([[1]]));
    }
    let result = if answers[2]["ok"].is_object() {
        "accepted"
    } else {
        assert_eq!(answers[2]["error"]["kind"], "statement");
        assert_eq!(answers[2]["error"]["reason"], "kind-not-allowed");
        "statement kind-not-allowed"
    };
    let log = format!(
        "server_version_num {server}\nbegin ok\nidentity_before 1\nplans {result}\nidentity_after 1\ncommit ok\n"
    );
    std::fs::write("../docs/research/history-capture-plans.log", log).unwrap();
}
