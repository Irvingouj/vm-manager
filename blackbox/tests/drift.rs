//! The drift report (ADR 0004). Only a successful pull observes a structure.

use std::time::{Duration, Instant};

use blackbox::admin;
use blackbox::api::{marked_bundle, version_body_declaring};
use blackbox::deploy::{
    BUILDERS, Deployed, READS_INCIDENTS_TS, commit_all, deploy_approved, init_repository, signed_in,
};
use blackbox::lost_answer::{HeldPostgres, LOST_WRITE_TIMEOUT, SETTLE};
use blackbox::outbound_surface::DbProxy;
use blackbox::people::{administrator, alice, rita};
use blackbox::postgres::{Platform, shared};
use blackbox::scenario::{READERS, RESOURCE, Scenario};
use blackbox::sql::Sql;
use blackbox::structure::{pull, pull_into};
use blackbox::tool::signed_in_as;
use blackbox::{Api, Vm, VmOptions, assert_api_error, wait};
use serde_json::{Value, json};

const ADMIN: &str = "/v1/admin/drift";
const SHOP: &str = "/v1/applications/shop/drift";

fn observe(s: &Scenario, resource: &str) -> Value {
    let reader = s.vm.api_as(&rita().in_groups(&[READERS]));
    pull(&reader, resource).expect_status(200).json()["fingerprint"].clone()
}

fn report(api: &Api<'_>, path: &str) -> Value {
    api.get(path).expect_status(200).json()
}

fn page(entries: Value) -> Value {
    let mut page = json!({"next":null});
    page["entries"] = entries;
    page
}

fn publish(s: &Scenario, app: &str, built: &Value, number: u64) {
    let owner = s.vm.api_as(&alice());
    if number == 1 {
        owner.create_application(app).expect_status(201);
    }
    let mut body = version_body_declaring(&marked_bundle(app), &[(RESOURCE, "read")]);
    body["structures"] = json!({"devops":built});
    let version = owner
        .send_version_verified(app, &body)
        .expect_status(201)
        .json();
    assert_eq!(version["number"], number);
}

fn finding(app: &str, built: &Value, current: &Value, changes: &[Value]) -> Value {
    let breaking = changes.iter().any(|change| change["breaking"] == true);
    json!({"application":app, "version":1, "resource":RESOURCE, "built":built,
        "current":current, "changes":changes, "breaking":breaking, "more":0})
}

fn change(table: &str, column: Option<&str>, kind: &str) -> Value {
    json!({"schema":"public", "table":table, "column":column, "change":kind,
        "breaking":matches!(kind, "removed" | "retyped")})
}

fn assert_startup(vm: &Vm, applied: &[u64]) {
    let starts: Vec<_> = vm
        .records()
        .into_iter()
        .filter(|record| record["event"] == "platform-database")
        .collect();
    assert_eq!(starts.len(), 1, "{starts:?}");
    assert_eq!(starts[0]["steps_applied"], json!(applied));
    assert_eq!(starts[0]["structure_step"], 32);
}

/// Versions from before the hosted Git upgrade keep every field and their
/// source status is the historical `unverified`: they were stored without a
/// verified receipt in the pre-step-30 schema.
fn assert_historical_versions(before: &[Vec<Value>], after: &[Vec<Value>]) {
    assert_eq!(before.len(), after.len());
    for (old_list, new_list) in before.iter().zip(after) {
        assert_eq!(old_list.len(), new_list.len());
        for (old, new) in old_list.iter().zip(new_list) {
            let mut old_fields = old.clone();
            old_fields.as_object_mut().unwrap().remove("source");
            let mut new_fields = new.clone();
            new_fields.as_object_mut().unwrap().remove("source");
            assert_eq!(
                new_fields, old_fields,
                "an upgrade changed a Version's stored fields other than source"
            );
            assert_eq!(
                new["source"]["status"], "unverified",
                "a Version stored before the hosted Git upgrade must remain unverified: {new}"
            );
            assert!(
                new["source"].get("receipt").is_none_or(Value::is_null),
                "a historical unverified Version gained no receipt: {new}"
            );
        }
    }
}

#[test]
fn upgrading_step_28_preserves_live_source_metadata_and_drift() {
    upgrade_to_hosted_git(28);
}

#[test]
fn upgrading_step_29_preserves_retention_and_drift() {
    upgrade_to_hosted_git(29);
}

fn upgrade_to_hosted_git(from: u64) {
    let mut s = Scenario::ready();
    let built = observe(&s, RESOURCE);
    publish(&s, "shop", &built, 1);
    s.db.superuser()
        .batch("ALTER TABLE incidents ADD COLUMN area text");
    let current = observe(&s, RESOURCE);
    assert_ne!(built, current);
    let drift = report(&s.admin(), ADMIN);
    assert_eq!(drift["entries"][0]["application"], "shop");
    let owner = s.vm.api_as(&alice());
    let versions = owner.versions("shop");
    assert_eq!(versions.len(), 1);
    assert_eq!(
        versions[0]["source"]["status"], "hosted",
        "the fixture Version was recorded with verified source: {}",
        versions[0]
    );
    let db = admin::platform_sql(&s.vm);
    let deadline = if from == 29 {
        owner.create_application("reserved").expect_status(201);
        admin::delete(&owner, "reserved");
        Some(
            db.value("SELECT expires_at FROM applications WHERE name='reserved'")
                .unwrap(),
        )
    } else {
        None
    };
    let options = s.vm.options().clone().platform(s.vm.platform());
    drop(s.vm);
    if from == 28 {
        blackbox::admin::revert_retention_step(&db);
    } else {
        blackbox::admin::revert_hosted_git_step(&db);
    }
    s.vm = Vm::start(&options);
    assert_startup(&s.vm, &((from + 1)..=32).collect::<Vec<_>>());
    for restart in [false, true] {
        if restart {
            s.vm = s.vm.restart();
            assert_startup(&s.vm, &[]);
        }
        let owner = s.vm.api_as(&alice());
        let upgraded = owner.versions("shop");
        assert_historical_versions(
            std::slice::from_ref(&versions),
            std::slice::from_ref(&upgraded),
        );
        // No new Version may be `unverified`: a legacy omission is refused
        // with no Version recorded, even after the upgrade.
        let refused =
            owner.send_version_raw("shop", &blackbox::api::version_body(&marked_bundle("shop")));
        assert_api_error(&refused, 400, "malformed");
        assert_eq!(owner.versions("shop"), upgraded);
        owner.get("/v1/applications/shop/pushes").expect_status(200);
        assert_eq!(report(&s.admin(), ADMIN), drift);
        if let Some(expected) = &deadline {
            assert_eq!(
                &db.value("SELECT expires_at FROM applications WHERE name='reserved'")
                    .unwrap(),
                expected
            );
            assert_api_error(
                &owner.get("/v1/applications/reserved/pushes"),
                404,
                "not-found",
            );
        }
    }
    if deadline.is_some() {
        admin::restore(&s.vm, "reserved");
        s.vm.api_as(&alice())
            .get("/v1/applications/reserved/pushes")
            .expect_status(200);
    }
}

#[test]
fn upgrading_step_27_preserves_versions_until_new_pulls_supply_evidence() {
    let mut s = Scenario::ready();
    assert_startup(&s.vm, &(1..=32).collect::<Vec<_>>());
    let built = observe(&s, RESOURCE);
    publish(&s, "shop", &built, 1);
    // board's Version was sent without structures. Keep both Versions, their
    // serving pointers and the Operation log from the original installation.
    let versions = [s.admin().versions("shop"), s.admin().versions("board")];
    assert_eq!(versions[0][0]["structures"][RESOURCE], built);
    assert_eq!(versions[1][0]["structures"], json!({}));
    for app in ["shop", "board"] {
        let listed = s.admin().versions(app);
        assert_eq!(listed[0]["source"]["status"], "hosted", "in {listed:?}");
    }
    let db = Sql::connect(s.vm.platform().url()).unwrap();
    let options = s.vm.options().clone().platform(s.vm.platform());
    drop(s.vm);
    blackbox::admin::revert_retention_step(&db);
    db.batch(
        "BEGIN;
         DROP TABLE latest_pulls;
         DROP TABLE pulled_structures;
         DELETE FROM structure_steps WHERE number = 28;
         COMMIT",
    );
    assert_eq!(
        db.value("SELECT max(number) FROM structure_steps")
            .as_deref(),
        Some("27")
    );
    s.db.superuser()
        .batch("ALTER TABLE incidents ADD COLUMN area text");
    let before = s.db.statements();
    s.vm = Vm::start(&options);
    assert_startup(&s.vm, &[28, 29, 30, 31, 32]);
    assert_eq!(
        db.value(
            "SELECT (SELECT count(*) FROM latest_pulls) + (SELECT count(*) FROM pulled_structures)"
        )
        .as_deref(),
        Some("0")
    );
    assert_eq!(report(&s.admin(), ADMIN), page(json!([])));
    s.vm = s.vm.restart();
    assert_startup(&s.vm, &[]);
    assert_eq!(report(&s.admin(), ADMIN), page(json!([])));
    assert_eq!(s.db.statements(), before);
    let current = observe(&s, RESOURCE);
    assert_ne!(current, built);
    assert_eq!(
        report(&s.admin(), ADMIN),
        page(
            json!([{"application":"shop","version":1,"resource":RESOURCE,
            "built":built,"current":current,"changes":null,"breaking":null,"more":null}])
        )
    );
    s.db.superuser()
        .batch("ALTER TABLE incidents DROP COLUMN area");
    assert_eq!(observe(&s, RESOURCE), built);
    assert_eq!(report(&s.admin(), ADMIN), page(json!([])));
    s.db.superuser()
        .batch("ALTER TABLE incidents ADD COLUMN area text");
    assert_eq!(observe(&s, RESOURCE), current);
    let changes = [change("incidents", Some("area"), "added")];
    assert_eq!(
        report(&s.admin(), ADMIN),
        page(json!([finding("shop", &built, &current, &changes)]))
    );
    assert_historical_versions(
        &versions,
        &[s.admin().versions("shop"), s.admin().versions("board")],
    );
    for app in ["shop", "board"] {
        assert_eq!(
            s.vm.api_as(&alice())
                .get_application(app)
                .expect_status(200)
                .json()["serving_version"],
            1
        );
    }
    assert_eq!(
        s.vm.get_as(&alice(), "shop", "/").expect_status(200).json()["marker"],
        "shop"
    );
}

/// Release the standby wait even if a harness check fails before the join.
struct HeldCommits<'a>(&'a HeldPostgres);

impl Drop for HeldCommits<'_> {
    fn drop(&mut self) {
        self.0.let_through();
    }
}

#[test]
fn losing_the_publication_commit_reply_keeps_the_allowed_entry_and_its_observation() {
    let held = HeldPostgres::start();
    let platform = held.platform("drift_commit");
    let mut s = Scenario::start_with(&VmOptions::new().platform(&platform));
    s.register(RESOURCE);
    s.grant(RESOURCE, READERS, "read");
    let built = observe(&s, RESOURCE);
    publish(&s, "shop", &built, 1);
    s.db.superuser()
        .batch("ALTER TABLE incidents DROP COLUMN severity");

    let db = Sql::connect(platform.url()).unwrap();
    let request =
        s.vm.api_as(&rita().in_groups(&[READERS]))
            .request("/v1/resources/devops/structure")
            .timeout(LOST_WRITE_TIMEOUT);
    let response = std::thread::scope(|scope| {
        // Keep the start entry's commit free. Only the publication needs
        // a write lock on pulled_structures. Drop this session on unwind.
        let gate = Sql::connect(platform.url()).unwrap();
        gate.batch("BEGIN; LOCK TABLE pulled_structures IN SHARE MODE");
        let pending = scope.spawn(move || request.send());
        let writer = wait::until(
            "snapshot writer waiting on the harness lock",
            Duration::from_secs(5),
            Duration::from_millis(10),
            || {
                db.value("SELECT pid FROM pg_locks WHERE relation = 'pulled_structures'::regclass
                         AND NOT granted AND database = (SELECT oid FROM pg_database WHERE datname = current_database())")
            },
        );
        let writer: u32 = writer.parse().unwrap();
        assert_eq!(db.value("SELECT count(*) FROM operation_log WHERE operation='structure' AND outcome='unfinished'").as_deref(), Some("1"));
        held.hold();
        let commits = HeldCommits(&held);
        gate.batch("ROLLBACK");
        wait::until(
            "the snapshot writer's commit waiting for its standby",
            Duration::from_secs(5),
            Duration::from_millis(20),
            || {
                db.value(&format!(
                    "SELECT 1 FROM pg_stat_activity WHERE pid={writer} AND wait_event='SyncRep'"
                ))
            },
        );
        // A fallback UPDATE can itself be blocked by the committing writer.
        // In that case it must recheck unfinished when the row is unlocked.
        wait::until(
            "the pull's answer or a blocked attempt to finish its log entry",
            Duration::from_secs(35),
            Duration::from_millis(25),
            || {
                if pending.is_finished() {
                    return Some(());
                }
                db.value(&format!(
                    "SELECT 1 FROM pg_stat_activity WHERE datname=current_database()
                     AND {writer}=ANY(pg_blocking_pids(pid)) AND query ILIKE '%operation_log%'"
                ))
                .map(|_| ())
            },
        );
        drop(commits);
        pending.join().unwrap()
    });
    assert_api_error(&response, 503, "unavailable");
    held.wait_until_none_waiting("publication released");
    let entry = wait::until(
        "settled pull entry",
        SETTLE,
        Duration::from_millis(25),
        || {
            let entry = s.entry_of(&response);
            (entry["outcome"] != "unfinished").then_some(entry)
        },
    );
    assert_eq!(entry["outcome"], "allowed", "{entry}");
    assert_eq!(entry["error"], Value::Null);
    let current = db
        .value(&format!(
            "SELECT fingerprint FROM latest_pulls WHERE pull_id = {}",
            entry["id"].as_u64().unwrap()
        ))
        .unwrap();
    let changes = [change("incidents", Some("severity"), "removed")];
    let expected = page(json!([finding("shop", &built, &json!(current), &changes)]));
    assert_eq!(report(&s.admin(), ADMIN), expected);
    s.vm = s.vm.restart();
    assert_eq!(s.entry_of(&response), entry);
    assert_eq!(report(&s.admin(), ADMIN), expected);
}

enum Fault {
    Snapshot,
    DelaySnapshot,
    RejectAllowed,
    SkipAllowed,
    SkipBoth,
}

impl Fault {
    fn install(&self, db: &Sql) {
        let (event, action) = match self {
            Self::Snapshot => (
                "INSERT ON pulled_structures",
                "RAISE EXCEPTION 'snapshot refused';",
            ),
            // One pull, one server-side delay, bounded even without cancellation.
            Self::DelaySnapshot => ("INSERT ON pulled_structures", "PERFORM pg_sleep(13);"),
            Self::RejectAllowed => (
                "UPDATE ON operation_log",
                "IF NEW.outcome = 'allowed' THEN RAISE EXCEPTION 'finish refused'; END IF;",
            ),
            Self::SkipAllowed => (
                "UPDATE ON operation_log",
                "IF NEW.outcome = 'allowed' THEN RETURN NULL; END IF;",
            ),
            Self::SkipBoth => ("UPDATE ON operation_log", "RETURN NULL;"),
        };
        db.batch(&format!(
            "CREATE FUNCTION refuse_publication() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN {action} RETURN NEW; END $$;
             CREATE TRIGGER refuse_publication BEFORE {event}
             FOR EACH ROW EXECUTE FUNCTION refuse_publication()"
        ));
    }
}

fn check_failed_publication(fault: &Fault) {
    let s = Scenario::ready();
    let built = observe(&s, RESOURCE);
    publish(&s, "shop", &built, 1);
    s.db.superuser()
        .batch("ALTER TABLE incidents ADD COLUMN area text");
    let previous = observe(&s, RESOURCE);
    let changes = [change("incidents", Some("area"), "added")];
    let expected = page(json!([finding("shop", &built, &previous, &changes)]));
    assert_eq!(report(&s.admin(), ADMIN), expected);
    let db = Sql::connect(s.vm.platform().url()).unwrap();
    let snapshots = "SELECT fingerprint FROM pulled_structures ORDER BY fingerprint";
    let saved = db.batch(snapshots);
    assert_eq!(saved.len(), 2);
    s.db.superuser()
        .batch("ALTER TABLE incidents DROP COLUMN area, DROP COLUMN severity");
    let reader = s.vm.api_as(&rita().in_groups(&[READERS]));
    fault.install(&db);
    let start = Instant::now();
    let refused = pull(&reader, RESOURCE);
    let elapsed = start.elapsed();
    // Dropping the trigger takes the table lock after any late writer.
    // Check the durable result only once that transaction has settled.
    db.batch("SET lock_timeout = '16s'; DROP FUNCTION refuse_publication() CASCADE");
    assert_api_error(&refused, 503, "unavailable");
    if matches!(fault, Fault::DelaySnapshot) {
        assert!(elapsed < Duration::from_secs(13), "pull waited {elapsed:?}");
    }
    assert_eq!(
        report(&s.admin(), ADMIN),
        expected,
        "failed pull became current"
    );
    assert_eq!(db.batch(snapshots), saved, "failed pull saved a baseline");
    let entry = s.entry_of(&refused);
    assert_eq!(entry["operation"], "structure");
    assert_eq!(entry["resource"], RESOURCE);
    let records = s.vm.records_of(&refused);
    let unwritten = records.of_event("operation-log-unwritten");
    if matches!(fault, Fault::SkipBoth) {
        assert_eq!(entry["outcome"], "unfinished");
        assert_eq!(unwritten.len(), 1, "{unwritten:?}");
        assert_eq!(unwritten[0]["resource"], RESOURCE);
    } else {
        assert_eq!(entry["outcome"], "failed", "{entry}");
        assert_eq!(entry["error"], "unavailable", "{entry}");
        assert!(unwritten.is_empty(), "{unwritten:?}");
    }
    let recovery = pull(&reader, RESOURCE);
    let current = recovery.expect_status(200).json()["fingerprint"].clone();
    assert_ne!(current, previous);
    assert_eq!(s.entry_of(&recovery)["outcome"], "allowed");
    assert_eq!(s.entry_of(&refused), entry);
    let changes = [change("incidents", Some("severity"), "removed")];
    assert_eq!(
        report(&s.admin(), ADMIN),
        page(json!([finding("shop", &built, &current, &changes)]))
    );
}

#[test]
fn a_snapshot_write_error_preserves_the_last_successful_pull() {
    check_failed_publication(&Fault::Snapshot);
}

#[test]
fn a_timed_out_snapshot_write_cannot_publish_later() {
    check_failed_publication(&Fault::DelaySnapshot);
}

#[test]
fn a_log_completion_error_rolls_back_the_snapshot_and_latest_pull() {
    check_failed_publication(&Fault::RejectAllowed);
}

#[test]
fn silently_skipping_allowed_is_a_failed_completion() {
    check_failed_publication(&Fault::SkipAllowed);
}

#[test]
fn silently_skipping_both_completions_reports_an_unwritten_entry() {
    check_failed_publication(&Fault::SkipBoth);
}

#[test]
fn a_deleted_application_leaves_the_drift_report_until_restored() {
    let s = Scenario::ready();
    publish(&s, "shop", &observe(&s, RESOURCE), 1);
    s.db.superuser()
        .batch("ALTER TABLE incidents ADD COLUMN area text");
    observe(&s, RESOURCE);
    let before = report(&s.admin(), ADMIN);
    assert_eq!(before["entries"][0]["application"], "shop");
    let owner = s.vm.api_as(&alice());
    owner
        .post("/v1/applications/shop/delete", &json!({"confirm":"shop"}))
        .expect_status(200);
    assert_api_error(&owner.get(SHOP), 404, "not-found");
    assert_eq!(report(&s.admin(), ADMIN), page(json!([])));
    s.admin()
        .post("/v1/admin/applications/shop/restore", &json!({}))
        .expect_status(200);
    assert_eq!(report(&s.admin(), ADMIN), before);
}

#[test]
fn unknown_path_help_lists_both_drift_routes() {
    let vm = blackbox::scenario::vm();
    let missing = vm.api_as(&administrator()).get("/v1/unknown");
    assert_api_error(&missing, 404, "not-found");
    let body = missing.json();
    let help = body["error"]["message"].as_str().unwrap();
    for pattern in [ADMIN, "/v1/applications/<name>/drift"] {
        assert!(help.contains(pattern), "missing {pattern} in {help}");
    }
}

#[test]
fn both_drift_routes_allow_only_get() {
    let vm = blackbox::scenario::vm();
    let owner = vm.api_as(&alice());
    owner.create_application("shop").expect_status(201);
    let admin = vm.api_as(&administrator());
    for (api, path) in [(&admin, ADMIN), (&owner, SHOP)] {
        for method in ["POST", "OPTIONS", "HEAD"] {
            let response = api.request(path).method(method).send();
            if method == "HEAD" {
                response.expect_status(405);
            } else {
                assert_api_error(&response, 405, "method-not-allowed");
            }
            assert_eq!(response.headers_named("allow"), ["GET"], "{method} {path}");
        }
    }
}

#[test]
fn serving_versions_follow_pulls_redeploys_disable_and_go_back_across_restart() {
    let mut s = Scenario::ready();
    let built = observe(&s, RESOURCE);
    publish(&s, "shop", &built, 1);
    publish(&s, "desk", &built, 1);
    s.install("unrelated", "honest.js", &[]);
    // Scenario::ready also has board, declaring devops without a fingerprint.
    let original = s.admin().get_version("shop", 1).expect_status(200).json();
    s.db.superuser()
        .batch("ALTER TABLE incidents DROP COLUMN severity");
    assert_api_error(&pull(&s.vm.api_as(&alice()), RESOURCE), 403, "no-grant");
    assert_eq!(report(&s.admin(), ADMIN), page(json!([])));
    let current = observe(&s, RESOURCE);
    assert_ne!(built, current);
    s.vm = s.vm.restart();
    let changes = [change("incidents", Some("severity"), "removed")];
    let desk = finding("desk", &built, &current, &changes);
    let shop = finding("shop", &built, &current, &changes);
    let before = s.db.statements();
    assert_eq!(report(&s.admin(), ADMIN), page(json!([desk, shop])));
    assert_eq!(report(&s.admin(), SHOP), page(json!([shop])));
    assert_eq!(
        report(&s.admin(), "/v1/applications/board/drift"),
        page(json!([])),
        "a legacy Version that omitted structures has no fingerprint to compare"
    );
    assert_eq!(
        s.db.statements(),
        before,
        "reports queried the shared database"
    );
    assert_eq!(
        s.vm.get_as(&alice(), "shop", "/").expect_status(200).json()["marker"],
        "shop"
    );
    publish(&s, "shop", &current, 2);
    assert_eq!(report(&s.admin(), ADMIN), page(json!([desk])));
    s.admin()
        .post("/v1/applications/shop/disable", &json!({}))
        .expect_status(200);
    s.vm.api_as(&alice())
        .post("/v1/applications/shop/go-back", &json!({"from":2,"to":1}))
        .expect_status(200);
    assert_eq!(report(&s.admin(), ADMIN), page(json!([desk, shop])));
    assert_eq!(s.admin().get_version("shop", 1).json(), original);
}

#[test]
fn changes_match_objects_by_schema_and_name_and_keep_expressions_and_hidden_objects_private() {
    let s = Scenario::ready();
    let sql = s.db.superuser();
    sql.batch(&format!(
        "CREATE SCHEMA east;
        CREATE TABLE east.items (price numeric(6,2), stable text);
        CREATE TABLE items (price numeric(6,2), stable text);
        CREATE TABLE old_table (a int, b text);
        CREATE TABLE converted (id int);
        GRANT USAGE ON SCHEMA east TO {0};
        GRANT SELECT ON east.items, items, old_table, converted TO {0}",
        s.db.reader.role
    ));
    let built = observe(&s, RESOURCE);
    publish(&s, "shop", &built, 1);
    sql.batch(&format!(
        "ALTER TABLE east.items ALTER COLUMN price TYPE numeric(9,2);
        ALTER TABLE items ADD COLUMN note text;
        ALTER TABLE items ALTER COLUMN stable SET DEFAULT 'private-expression';
        DROP TABLE old_table;
        CREATE TABLE new_table (a int, b text);
        DROP TABLE converted;
        CREATE VIEW converted AS SELECT 1 AS id;
        CREATE TABLE invisible_object (secret text);
        GRANT SELECT ON new_table, converted TO {}",
        s.db.reader.role
    ));
    let current = observe(&s, RESOURCE);
    let mut price = change("items", Some("price"), "retyped");
    price["schema"] = json!("east");
    let expected = [
        price,
        change("items", Some("note"), "added"),
        change("items", Some("stable"), "changed"),
        change("old_table", None, "removed"),
        change("new_table", None, "added"),
        change("converted", None, "retyped"),
    ];
    let actual = report(&s.admin(), ADMIN);
    // The contract orders entries, but leaves the order within a change list open.
    let changes = actual["entries"][0]["changes"].as_array().unwrap();
    assert_eq!(changes.len(), expected.len(), "{changes:?}");
    for item in &expected {
        assert!(changes.contains(item), "missing {item} in {changes:?}");
    }
    assert_eq!(
        actual,
        page(json!([finding("shop", &built, &current, changes)]))
    );
    let machine = signed_in_as(&s.vm, &administrator());
    assert_eq!(machine.run(&["admin", "drift", "--json"]).ok_json(), actual);
    let words = machine.run(&["admin", "drift"]);
    words.expect_code(0);
    for term in [
        "shop",
        "devops",
        "breaking",
        "east",
        "price",
        "old_table",
        "new_table",
        "stable",
        "converted",
    ] {
        assert!(
            words.stdout.to_lowercase().contains(term),
            "{}",
            words.describe()
        );
    }
    for private in [
        "private-expression",
        "invisible_object",
        "Disk full on db-7",
        s.db.reader.password(),
    ] {
        assert!(!words.stdout.contains(private) && !words.stderr.contains(private));
    }
}

#[test]
fn group_contributors_need_a_current_grant_for_details_and_sharing_is_insufficient() {
    let s = Scenario::ready();
    let built = observe(&s, RESOURCE);
    publish(&s, "shop", &built, 1);
    let owner = s.vm.api_as(&alice());
    owner.share_with_everyone("shop");
    owner
        .post(
            "/v1/applications/shop/contributors",
            &json!({"add":[{"group":"maintainers"}]}),
        )
        .expect_status(200);
    s.db.superuser()
        .batch("ALTER TABLE incidents ADD COLUMN district text");
    let current = observe(&s, RESOURCE);
    let shared = s.vm.api_as(&rita().in_groups(&[READERS]));
    assert_api_error(&shared.get(SHOP), 403, "not-a-contributor");
    assert_api_error(
        &shared.get(&format!("{SHOP}?after=bad")),
        403,
        "not-a-contributor",
    );
    assert_api_error(
        &shared.get("/v1/applications/missing/drift"),
        404,
        "not-found",
    );
    assert_api_error(&owner.get(ADMIN), 403, "not-an-administrator");
    let member = rita().in_groups(&["maintainers"]);
    let api = s.vm.api_as(&member);
    let machine = signed_in_as(&s.vm, &member);
    let hidden = page(
        json!([{"application":"shop","version":1,"resource":RESOURCE,"built":built,
        "current":null,"breaking":null,"changes":null,"more":null}]),
    );
    assert_eq!(report(&owner, SHOP), hidden);
    s.grant(RESOURCE, "maintainers", "structure");
    let full = page(json!([finding(
        "shop",
        &built,
        &current,
        &[change("incidents", Some("district"), "added")]
    )]));
    assert_eq!(report(&api, SHOP), full);
    assert_eq!(machine.run(&["drift", "shop", "--json"]).ok_json(), full);
    let words = machine.run(&["drift", "shop"]);
    assert!(words.expect_code(0).stdout.contains("district"));
    blackbox::resources::revoke(&s.admin(), RESOURCE, "maintainers").expect_status(200);
    assert_eq!(report(&api, SHOP), hidden);
    assert_eq!(machine.run(&["drift", "shop", "--json"]).ok_json(), hidden);
    let words = machine.run(&["drift", "shop"]);
    let text = words.expect_code(0).stdout.to_lowercase();
    assert!(
        text.contains(RESOURCE)
            && ["grant", "access", "unavailable", "hidden"]
                .iter()
                .any(|word| text.contains(word)),
        "{text}"
    );
    assert!(!text.contains("district") && !text.contains(current.as_str().unwrap()));
    assert_eq!(report(&s.admin(), ADMIN), full);
}

#[test]
fn client_fingerprints_supply_neither_an_observation_nor_a_baseline() {
    let s = Scenario::ready();
    let built = json!(format!("sha256:{}", "a".repeat(64)));
    publish(&s, "shop", &built, 1);
    assert_eq!(report(&s.admin(), ADMIN), page(json!([])));
    let current = observe(&s, RESOURCE);
    let gap = page(
        json!([{"application":"shop","resource":RESOURCE,"version":1,"built":built,
        "current":current,"breaking":null,"changes":null,"more":null}]),
    );
    assert_eq!(report(&s.admin(), ADMIN), gap);
    let machine = signed_in_as(&s.vm, &administrator());
    let words = machine.run(&["admin", "drift"]);
    let text = words.expect_code(0).stdout.to_lowercase();
    assert!(
        text.contains(RESOURCE)
            && [
                "unknown",
                "unavailable",
                "baseline",
                "missing",
                "not saved",
                "no saved"
            ]
            .iter()
            .any(|word| text.contains(word)),
        "{text}"
    );
}

#[test]
fn a_deploy_pull_updates_other_applications_and_preserves_each_builds_baseline() {
    let s = Scenario::ready();
    s.grant(RESOURCE, BUILDERS, "read");
    let built = observe(&s, RESOURCE);
    publish(&s, "shop", &built, 1);
    let machine = signed_in(&s.vm);
    let project = blackbox::project::checked_project("drift-deploy");
    project.write(
        "manifest.ts",
        &blackbox::local::declaring("desk", &[(RESOURCE, "read")]),
    );
    project.write("src/index.ts", READS_INCIDENTS_TS);
    pull_into(&machine, &project.dir, RESOURCE);
    init_repository(&project.dir);
    commit_all(&project.dir, "initial structure");
    s.db.superuser()
        .batch("ALTER TABLE incidents ADD COLUMN region text");
    let deployed = Deployed::of(&deploy_approved(&machine, &project.dir, &[]));
    let middle = &deployed.structures[RESOURCE];
    assert_ne!(*middle, built);
    let added = change("incidents", Some("region"), "added");
    assert_eq!(
        report(&s.admin(), ADMIN),
        page(json!([finding(
            "shop",
            &built,
            middle,
            std::slice::from_ref(&added)
        )]))
    );
    s.db.superuser()
        .batch("ALTER TABLE incidents ADD COLUMN district text");
    let current = observe(&s, RESOURCE);
    let district = change("incidents", Some("district"), "added");
    let actual = report(&s.admin(), ADMIN);
    assert_eq!(
        actual["entries"][0],
        finding("desk", middle, &current, std::slice::from_ref(&district))
    );
    let changes = actual["entries"][1]["changes"].as_array().unwrap();
    assert!(changes.len() == 2 && changes.contains(&added) && changes.contains(&district));
    assert_eq!(
        actual,
        page(json!([
            actual["entries"][0],
            finding("shop", &built, &current, changes)
        ]))
    );
}

#[test]
fn pages_continue_inside_one_application_and_skip_equal_fingerprints() {
    let s = Scenario::ready();
    let names: Vec<_> = (0..12).rev().map(|i| format!("db{i:02}")).collect();
    let mut body = version_body_declaring(
        &marked_bundle("shop"),
        &names
            .iter()
            .map(|name| (name.as_str(), "read"))
            .collect::<Vec<_>>(),
    );
    for name in &names {
        s.register(name);
        s.grant(name, READERS, "structure");
        body["structures"][name] = observe(&s, name);
    }
    let owner = s.vm.api_as(&alice());
    owner.create_application("shop").expect_status(201);
    owner
        .send_version_verified("shop", &body)
        .expect_status(201);
    s.db.superuser()
        .batch("ALTER TABLE incidents ADD COLUMN region text");
    for name in &names {
        if name != "db04" {
            observe(&s, name);
        }
    }
    let machine = signed_in_as(&s.vm, &administrator());
    for (path, mut args) in [
        (ADMIN, vec!["admin", "drift"]),
        (SHOP, vec!["drift", "shop"]),
    ] {
        let first = report(&s.admin(), path);
        let resources: Vec<_> = first["entries"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| e["resource"].as_str().unwrap())
            .collect();
        assert_eq!(
            resources,
            [
                "db00", "db01", "db02", "db03", "db05", "db06", "db07", "db08", "db09", "db10"
            ]
        );
        assert_eq!(first["next"], "shop:db10");
        assert!(
            machine
                .run(&args)
                .expect_code(0)
                .stdout
                .contains("shop:db10")
        );
        let last = report(&s.admin(), &format!("{path}?after=shop%3Adb10"));
        assert_eq!(last["entries"][0]["resource"], "db11");
        assert_eq!(last, page(json!([last["entries"][0]])));
        args.extend(["--after", "shop:db10", "--json"]);
        assert_eq!(machine.run(&args).ok_json(), last);
        for bad in [
            "shop",
            "shop:",
            ":db01",
            "shop:db01:more",
            "shop:db01&after=shop:db02",
        ] {
            assert_api_error(
                &s.admin().get(&format!("{path}?after={bad}")),
                400,
                "malformed",
            );
        }
    }
}

#[test]
fn the_summary_counts_all_changes_even_when_only_fifty_fit() {
    let s = Scenario::ready();
    let built = observe(&s, RESOURCE);
    publish(&s, "shop", &built, 1);
    let additions = (0..55)
        .map(|n| format!("ADD COLUMN extra{n:02} int"))
        .collect::<Vec<_>>()
        .join(", ");
    s.db.superuser().batch(&format!(
        "ALTER TABLE incidents {additions}, DROP COLUMN severity"
    ));
    let current = observe(&s, RESOURCE);
    let actual = report(&s.admin(), ADMIN);
    let changes = actual["entries"][0]["changes"].as_array().unwrap();
    assert_eq!(changes.len(), 50);
    let mut possible: Vec<_> = (0..55)
        .map(|n| change("incidents", Some(&format!("extra{n:02}")), "added"))
        .collect();
    possible.push(change("incidents", Some("severity"), "removed"));
    for item in changes {
        let index = possible
            .iter()
            .position(|candidate| candidate == item)
            .expect("unexpected or repeated change");
        possible.swap_remove(index);
    }
    let mut expected = finding("shop", &built, &current, changes);
    expected["breaking"] = json!(true);
    expected["more"] = json!(6);
    assert_eq!(actual, page(json!([expected])));
}

fn proxy_scenario() -> (DbProxy, Scenario) {
    let target = format!("{}:{}", shared().host(), shared().port())
        .parse()
        .unwrap();
    let proxy = DbProxy::start(target);
    let platform = Platform::on_address(shared(), Platform::fresh().name(), proxy.address());
    let scenario = Scenario::start_with(&VmOptions::new().platform(&platform));
    (proxy, scenario)
}

fn add_rita(api: &Api<'_>) {
    api.change_contributors("shop", &json!({"add":[{"user":rita().id}]}))
        .expect_status(200);
}

fn retire_shop(vm: &Vm, sql: &Sql) {
    vm.api_as(&alice())
        .post("/v1/applications/shop/delete", &json!({"confirm":"shop"}))
        .expect_status(200);
    assert_eq!(
        sql.batch(
            "UPDATE applications SET expires_at = now() - interval '1 day'
              WHERE name='shop' AND expires_at > now() RETURNING 1"
        )
        .len(),
        1
    );
    wait::until(
        "release of shop",
        Duration::from_secs(30),
        Duration::from_millis(20),
        || sql.value("SELECT 1 WHERE NOT EXISTS (SELECT FROM applications WHERE name='shop')"),
    );
}

#[test]
fn a_named_drift_report_does_not_switch_to_a_same_name_replacement() {
    let (proxy, s) = proxy_scenario();
    s.register(RESOURCE);
    s.grant(RESOURCE, READERS, "structure");
    let built = observe(&s, RESOURCE);
    publish(&s, "shop", &built, 1);
    let owner = s.vm.api_as(&alice());
    add_rita(&owner);
    s.db.superuser()
        .batch("ALTER TABLE incidents ADD COLUMN old_only text");
    let _old_current = observe(&s, RESOURCE);
    let request = s.vm.api_as(&rita().in_groups(&[READERS])).request(SHOP);
    proxy.arm("latest_pulls p");
    std::thread::scope(|scope| {
        let pending = scope.spawn(|| request.send());
        wait::until(
            "drift query waits before Postgres",
            Duration::from_secs(5),
            Duration::from_millis(20),
            || (proxy.held() > 0).then_some(()),
        );
        let platform = blackbox::admin::platform_sql(&s.vm);
        retire_shop(&s.vm, &platform);
        s.db.superuser()
            .batch("ALTER TABLE incidents ADD COLUMN replacement_only text");
        let replacement_built = observe(&s, RESOURCE);
        publish(&s, "shop", &replacement_built, 1);
        add_rita(&owner);
        s.db.superuser()
            .batch("ALTER TABLE incidents ADD COLUMN newest_only text");
        let replacement_current = observe(&s, RESOURCE);
        proxy.release();
        let answer = pending.join().unwrap();
        assert_api_error(&answer, 404, "not-found");
        let expected = page(json!([finding(
            "shop",
            &replacement_built,
            &replacement_current,
            &[change("incidents", Some("newest_only"), "added")]
        )]));
        assert_eq!(
            report(&s.vm.api_as(&rita().in_groups(&[READERS])), SHOP),
            expected
        );
        assert_eq!(report(&s.admin(), ADMIN), expected);
        assert_eq!(report(&s.admin(), SHOP), expected);
    });
}

#[test]
fn a_named_drift_report_rechecks_permission_on_the_same_application() {
    let (proxy, s) = proxy_scenario();
    s.register(RESOURCE);
    s.grant(RESOURCE, READERS, "structure");
    let built = observe(&s, RESOURCE);
    publish(&s, "shop", &built, 1);
    let owner = s.vm.api_as(&alice());
    add_rita(&owner);
    s.db.superuser()
        .batch("ALTER TABLE incidents ADD COLUMN revoked_only text");
    let current = observe(&s, RESOURCE);
    let request = s.vm.api_as(&rita().in_groups(&[READERS])).request(SHOP);
    proxy.arm("latest_pulls p");
    std::thread::scope(|scope| {
        let pending = scope.spawn(|| request.send());
        wait::until(
            "drift query waits before Postgres",
            Duration::from_secs(5),
            Duration::from_millis(20),
            || (proxy.held() > 0).then_some(()),
        );
        owner
            .change_contributors("shop", &json!({"remove":[{"user":rita().id}]}))
            .expect_status(200);
        proxy.release();
        let answer = pending.join().unwrap();
        assert_api_error(&answer, 403, "not-a-contributor");
        let reader = rita().in_groups(&[READERS]);
        let api = s.vm.api_as(&reader);
        assert_api_error(
            &api.get(&format!("{SHOP}?after=bad")),
            403,
            "not-a-contributor",
        );
        add_rita(&owner);
        assert_eq!(
            report(&api, SHOP),
            page(json!([finding(
                "shop",
                &built,
                &current,
                &[change("incidents", Some("revoked_only"), "added")]
            )]))
        );
    });
}
