//! Source availability for new Versions (CONTRACT.md, "Every new Version
//! requires verified source", product decision #202 review): a matching
//! hosted receipt is not enough when the built-in Git source cannot actually
//! be read. The Version is refused as `503 unavailable` with no effect, and
//! succeeds once the source is restored.

use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

use blackbox::admin::{self, platform_sql};
use blackbox::api::version_body;
use blackbox::deploy::BUILDERS;
use blackbox::git_backup::{DisplacedPath, installed, repository};
use blackbox::lost_answer::HeldPostgres;
use blackbox::own_database::{Migration, Own, OwnDatabase, comment_of, literal, migrations_json};
use blackbox::people::{dana, installer};
use blackbox::records::{event, request_of};
use blackbox::sql::Sql;
use blackbox::{Response, Vm, VmOptions, assert_api_error, wait};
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

const CHECKPOINT_MIGRATION: &str = "0001_checkpoint_source";
const CHECKPOINT_TABLE: &str = "checkpoint_added";

fn checkpoint_bundle(marker: &str) -> String {
    format!("globalThis.default = {{ fetch() {{ return new Response('{marker}'); }} }};")
}

struct SourceLossAttempt {
    waiting: Option<String>,
    answer: Response,
    displaced: DisplacedPath,
}

fn held_own_database_name(postgres: &HeldPostgres, application: &str) -> String {
    postgres
        .superuser()
        .value(&format!(
            "SELECT datname FROM pg_database WHERE shobj_description(oid, 'pg_database') = {}",
            literal(&comment_of(application))
        ))
        .expect("the Application's own database on the held Postgres")
}

#[test]
fn source_loss_after_committed_migration_refuses_without_version_and_retry_records_once() {
    let held = HeldPostgres::start();
    // Keep platform writes asynchronous; the migration itself opts its
    // COMMIT into synchronous waiting with SET LOCAL below.
    held.superuser()
        .batch("ALTER ROLE CURRENT_USER RESET synchronous_commit");
    let platform = held.platform("vm_platform_checkpoint_source");
    let own = Own::start_with(&VmOptions::new().memory_cap_mib(768).platform(&platform));
    own.create(APP);
    let first = own.send_body_verified(APP, &body(&checkpoint_bundle("before-source"), &[]));
    first.expect_status(201);
    let first_record = first.json();
    assert_eq!(first_record["number"], 1);
    assert_eq!(first_record["source"]["status"], "hosted");

    let owner = own.api();
    let versions_before = owner.versions(APP);
    assert_eq!(versions_before.len(), 1);
    let application_before = owner.application(APP);
    assert_eq!(application_before["serving_version"], 1);
    assert_eq!(application_before["latest_version"], 1);
    let platform_before = platform_sql(&own.vm).batch(&format!(
        "SELECT to_jsonb(a)::text FROM applications a WHERE name = '{APP}'"
    ));
    let pushes_before = owner
        .get(&format!("/v1/applications/{APP}/pushes"))
        .expect_status(200)
        .json();
    assert_eq!(
        own.vm
            .get_as(&installer(), APP, "/")
            .expect_status(200)
            .text(),
        "before-source"
    );

    let db_name = held_own_database_name(&held, APP);
    let app_db = Sql::connect(&held.postgres().url(&db_name)).expect("connect the own database");
    assert_eq!(
        app_db.value(&format!(
            "SELECT to_regclass('public.{CHECKPOINT_TABLE}')::text"
        )),
        None
    );
    let migrations_before = app_db.batch("SELECT m::text FROM vm.migrations m ORDER BY 1");
    assert!(migrations_before.is_empty());

    let migration = Migration::new(
        CHECKPOINT_MIGRATION,
        &[
            &format!(
                "CREATE TABLE {CHECKPOINT_TABLE} (id integer PRIMARY KEY, note text NOT NULL);"
            ),
            "SET LOCAL synchronous_commit = on;",
            &format!("INSERT INTO {CHECKPOINT_TABLE} (id, note) VALUES (1, 'committed once');"),
        ],
    );
    let next_body = owner.verified_version_body(
        APP,
        &body(
            &checkpoint_bundle("after-source"),
            std::slice::from_ref(&migration),
        ),
    );

    let repo = repository(own.vm.platform());
    let saved = own
        .vm
        .platform()
        .data_home()
        .join("checkpoint-source-repository");
    held.hold();
    let SourceLossAttempt {
        waiting,
        answer,
        displaced,
    } = thread::scope(|scope| {
        let request = owner
            .request(&format!("/v1/applications/{APP}/versions"))
            .method("POST")
            .json(&next_body)
            .timeout(Duration::from_secs(60));
        let sender = scope.spawn(move || request.try_send());
        let waiting = wait::poll_until(
            Duration::from_secs(10),
            Duration::from_millis(25),
            || {
                held.superuser().value(&format!(
                    "SELECT pid::text FROM pg_stat_activity
                     WHERE datname='{db_name}' AND usename='{db_name}_owner'
                       AND wait_event='SyncRep' AND query ILIKE 'COMMIT%'"
                ))
            },
            |pid| pid.is_some() || sender.is_finished(),
        );
        let displaced = DisplacedPath::move_aside(&repo, &saved);
        assert!(!repo.try_exists().unwrap());
        held.let_through();
        let answer = sender
            .join()
            .expect("the Version request thread ended")
            .expect("the Version request was answered");
        SourceLossAttempt {
            waiting,
            answer,
            displaced,
        }
    });
    assert!(
        waiting.is_some(),
        "expected the own database migration COMMIT to wait while the repository was moved aside"
    );
    assert_api_error(&answer, 503, "unavailable");
    assert!(
        !repo.try_exists().unwrap(),
        "the refused Version recreated the unavailable repository"
    );
    assert_eq!(
        owner.application(APP)["serving_version"],
        json!(1),
        "a refused post-migration Version changed serving"
    );
    assert_eq!(owner.application(APP)["latest_version"], json!(1));
    assert_eq!(
        platform_sql(&own.vm).batch(&format!(
            "SELECT to_jsonb(a)::text FROM applications a WHERE name = '{APP}'"
        )),
        platform_before,
        "the Application row (serving version and generation) changed"
    );
    assert_eq!(owner.versions(APP), versions_before);
    assert_eq!(
        owner.get_version(APP, 1).expect_status(200).json(),
        first_record
    );
    assert_eq!(
        owner
            .get(&format!("/v1/applications/{APP}/pushes"))
            .expect_status(200)
            .json(),
        pushes_before
    );
    assert_eq!(
        own.vm
            .get_as(&installer(), APP, "/")
            .expect_status(200)
            .text(),
        "before-source"
    );

    let migrations_after = app_db.batch("SELECT m::text FROM vm.migrations m ORDER BY 1");
    assert_eq!(
        migrations_after.len(),
        migrations_before.len() + 1,
        "the migration record committed before the refusal must remain"
    );
    assert!(
        migrations_after.iter().any(|row| {
            row.first()
                .and_then(|cell| cell.as_deref())
                .is_some_and(|text| text.contains(CHECKPOINT_MIGRATION))
        }),
        "{migrations_after:?}"
    );
    assert_eq!(
        app_db.value(&format!("SELECT count(*) FROM {CHECKPOINT_TABLE}")),
        Some("1".to_owned()),
        "the migration's inserted row must remain committed"
    );
    assert_eq!(
        app_db
            .value(&format!("SELECT note FROM {CHECKPOINT_TABLE} WHERE id = 1"))
            .as_deref(),
        Some("committed once")
    );

    displaced.restore();
    assert!(repo.is_dir());
    let retried = owner.send_version_raw(APP, &next_body);
    retried.expect_status(201);
    let made = retried.json();
    assert_eq!(made["number"], 2);
    assert_eq!(made["source"]["status"], "hosted");
    assert_eq!(own.version_numbers(APP), [1, 2]);
    assert_eq!(owner.application(APP)["serving_version"], json!(2));
    assert_eq!(owner.application(APP)["latest_version"], json!(2));
    assert_eq!(
        own.vm
            .get_as(&installer(), APP, "/")
            .expect_status(200)
            .text(),
        "after-source"
    );
    assert_eq!(
        app_db.batch("SELECT m::text FROM vm.migrations m ORDER BY 1"),
        migrations_after,
        "the retry re-applied an already committed migration record"
    );
    assert_eq!(
        app_db.value(&format!("SELECT count(*) FROM {CHECKPOINT_TABLE}")),
        Some("1".to_owned()),
        "the retry re-applied the migration"
    );
    assert_eq!(
        owner.get_version(APP, 1).expect_status(200).json(),
        first_record
    );
    assert_eq!(owner.versions(APP).len(), 2);
}
