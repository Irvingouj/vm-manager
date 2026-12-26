//! Source availability for new Versions (CONTRACT.md, "Every new Version
//! requires verified source", product decision #202 review): a matching
//! hosted receipt is not enough when the built-in Git source cannot actually
//! be read. The Version is refused as `503 unavailable` with no effect, and
//! succeeds once the source is restored.

use std::path::{Path, PathBuf};

use blackbox::admin::{self, platform_sql};
use blackbox::api::version_body;
use blackbox::deploy::BUILDERS;
use blackbox::git_backup::{DisplacedPath, installed, repository};
use blackbox::own_database::{Migration, OwnDatabase, migrations_json};
use blackbox::people::dana;
use blackbox::records::{event, request_of};
use blackbox::{Vm, assert_api_error};
use serde_json::{Value, json};

const APP: &str = "source-availability";
const LOAD_MARKER: &str = "SOURCE-AVAILABILITY-LOAD";
const INITIAL_TABLE: &str = "initial_source";
const RESTORED_TABLE: &str = "after_source_restored";

#[derive(Clone, Copy)]
enum Fault {
    Repository,
    Head,
    Pack,
    Index,
}

fn body(bundle: &str, migrations: &[Migration]) -> Value {
    let mut body = version_body(bundle);
    body["migrations"] = migrations_json(migrations);
    body
}

struct Prepared {
    next_body: Value,
    versions_before: Vec<Value>,
    pushes_before: Value,
    source_before: Value,
}

/// Creates the Application, sends Version 1 with verified source, and returns
/// a second verified body whose receipt is already valid for this Application,
/// commit and User.
fn prepare(vm: &Vm) -> Prepared {
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    owner.create_application(APP).expect_status(201);
    let initial_migration = Migration::new(
        "0000_initial_source",
        &[&format!("CREATE TABLE {INITIAL_TABLE} (id integer);")],
    );
    let restored_migration = Migration::new(
        "0001_after_source_restored",
        &[&format!("CREATE TABLE {RESTORED_TABLE} (id integer);")],
    );
    let initial = owner.verified_version_body(
        APP,
        &body(
            "globalThis.default = { fetch() { return new Response('initial-source'); } };",
            std::slice::from_ref(&initial_migration),
        ),
    );
    let first = owner
        .send_version_raw(APP, &initial)
        .expect_status(201)
        .json();
    assert_eq!(first["source"]["status"], "hosted");
    let source_before = owner.get_version(APP, 1).expect_status(200).json()["source"].clone();
    let versions_before = owner.versions(APP);
    assert_eq!(versions_before.len(), 1);
    let pushes_before = owner
        .get(&format!("/v1/applications/{APP}/pushes"))
        .expect_status(200)
        .json();

    let next_body = owner.verified_version_body(
        APP,
        &body(
            &format!(
                "console.log(\"{LOAD_MARKER}\");\nglobalThis.default = {{ fetch() {{ return new Response('restored-source'); }} }};"
            ),
            &[initial_migration, restored_migration],
        ),
    );
    assert_eq!(next_body["application_id"], source_before["application_id"]);
    assert_eq!(next_body["hosted_receipt"], source_before["receipt"]);
    Prepared {
        next_body,
        versions_before,
        pushes_before,
        source_before,
    }
}

fn fault_target(vm: &Vm, fault: Fault) -> PathBuf {
    let repo = repository(vm.platform());
    match fault {
        Fault::Repository => repo,
        Fault::Head => repo.join("HEAD"),
        Fault::Pack => installed(&repo)
            .into_iter()
            .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("pack"))
            .unwrap_or_else(|| panic!("no installed pack in {}", repo.display())),
        Fault::Index => installed(&repo)
            .into_iter()
            .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("idx"))
            .unwrap_or_else(|| panic!("no installed pack index in {}", repo.display())),
    }
}

fn run_case(fault: Fault) {
    let vm = admin::start();
    let Prepared {
        next_body,
        versions_before,
        pushes_before,
        source_before,
    } = prepare(&vm);
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let db = OwnDatabase::find(vm.platform(), APP).expect("Version 1 made its own database");
    assert!(db.has_table(INITIAL_TABLE));
    assert!(!db.has_table(RESTORED_TABLE));
    let serving_before = vm
        .get_as(&dana().in_groups(&[BUILDERS]), APP, "/")
        .expect_status(200)
        .text();
    assert_eq!(serving_before, "initial-source");
    let version_rows = || {
        platform_sql(&vm)
            .value("SELECT count(*) FROM versions")
            .expect("version count")
    };
    assert_eq!(version_rows(), "1");
    let marker_seen = || {
        vm.records()
            .iter()
            .any(|record| event(record) == "printed" && record["message"] == LOAD_MARKER)
    };
    assert!(!marker_seen());

    let target = fault_target(&vm, fault);
    let saved = vm.platform().data_home().join(format!(
        "saved-source-availability-{}",
        target_segment(&target)
    ));
    let displaced = DisplacedPath::move_aside(&target, &saved);
    assert!(std::fs::symlink_metadata(&target).is_err());

    let refused = owner.send_version_raw(APP, &next_body);
    assert_api_error(&refused, 503, "unavailable");
    assert!(std::fs::symlink_metadata(&target).is_err());
    assert!(!marker_seen(), "the refused Version loaded its bundle");
    assert_eq!(owner.versions(APP), versions_before);
    assert_eq!(
        owner.get_version(APP, 1).expect_status(200).json()["source"],
        source_before
    );
    assert_eq!(owner.application(APP)["serving_version"], 1);
    assert_eq!(
        owner
            .get(&format!("/v1/applications/{APP}/pushes"))
            .expect_status(200)
            .json(),
        pushes_before
    );
    assert_eq!(version_rows(), "1");
    assert!(db.has_table(INITIAL_TABLE));
    assert!(!db.has_table(RESTORED_TABLE));
    assert_eq!(
        vm.get_as(&dana().in_groups(&[BUILDERS]), APP, "/")
            .expect_status(200)
            .text(),
        "initial-source"
    );

    displaced.restore();
    assert!(std::fs::symlink_metadata(&target).is_ok());
    let response = owner.send_version_raw(APP, &next_body);
    response.expect_status(201);
    let made = response.json();
    assert_eq!(made["number"], 2);
    assert_eq!(made["source"]["status"], "hosted");
    assert_eq!(
        made["source"]["application_id"],
        next_body["application_id"]
    );
    assert_eq!(made["source"]["receipt"], next_body["hosted_receipt"]);
    assert_eq!(made["source"]["receipt"], source_before["receipt"]);
    assert_eq!(owner.application(APP)["serving_version"], 2);
    assert_eq!(version_rows(), "2");
    assert!(db.has_table(INITIAL_TABLE));
    assert!(db.has_table(RESTORED_TABLE));
    assert_eq!(
        owner.get_version(APP, 1).expect_status(200).json()["source"],
        source_before
    );
    assert_eq!(
        vm.get_as(&dana().in_groups(&[BUILDERS]), APP, "/")
            .expect_status(200)
            .text(),
        "restored-source"
    );
    let printed = vm.wait_for_record("the restored Version's load marker", |record| {
        event(record) == "printed"
            && record["application"] == json!(APP)
            && record["message"] == LOAD_MARKER
    });
    assert_eq!(printed["level"], "log", "{printed}");
    assert!(
        request_of(&printed).is_none(),
        "the program-log `printed` record of a load has no request: {printed}"
    );
}

fn target_segment(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("path")
        .replace('.', "_")
}

#[test]
fn version_submission_refuses_while_repository_is_unavailable_and_succeeds_after_restore() {
    run_case(Fault::Repository);
}

#[test]
fn version_submission_refuses_while_head_is_missing_and_succeeds_after_restore() {
    run_case(Fault::Head);
}

#[test]
fn version_submission_refuses_while_pack_is_missing_and_succeeds_after_restore() {
    run_case(Fault::Pack);
}

#[test]
fn version_submission_refuses_while_pack_index_is_missing_and_succeeds_after_restore() {
    run_case(Fault::Index);
}
