//! Deletion and restoration through the public interfaces. Only the disposable
//! fixture's clock for this one Application is moved, while its program is down.

use std::thread;
use std::time::{Duration, Instant};

use blackbox::admin::{
    self, check_deadline, create_when_free, delete, deletion, expire_and_restart, platform_sql,
    restart_after_expiry, restoration, restore, set_expiry_in_past, stop_and_expire,
    thirty_days_from_now,
};
use blackbox::api::{assert_served_by, marked_bundle, state_of};
use blackbox::dashboard::Dashboard;
use blackbox::history::{self, APP};
use blackbox::history_op::{changes_of, history_call};
use blackbox::history_shipping::{BATCH_ROWS, count_with};
use blackbox::logs::{from_to, go_back};
use blackbox::out_of_reach::{self, platform_role};
use blackbox::own_database::{
    Own, OwnDatabase, assert_ok, ident, literal, own_execute, version_body_with_migrations,
};
use blackbox::people::{administrator, alice, bob, carol, installer};
use blackbox::project::checked_project;
use blackbox::secrets::{self, Dummy};
use blackbox::sessions::{ADA, administered, application_of_tool, post_as_tool};
use blackbox::sharing::{add, group, user};
use blackbox::sql::Sql;
use blackbox::static_files::{File, send_site};
use blackbox::storage::{
    FILE_WRITERS, MARKETING, Stopped, Storage, kill, legacy_private_application,
    legacy_private_user, tree,
};
use blackbox::tool::{assert_delete_help, signed_in_as};
use blackbox::{Vm, assert_api_error, fixture_bundle, sdk, wait};
use serde_json::{Value, json};

#[test]
fn only_a_current_contributor_can_confirm_and_only_an_administrator_can_restore() {
    let vm = admin::start();
    let owner = vm.api_as(&alice());
    let admin = vm.api_as(&administrator());
    let path = deletion(APP);
    let undo = restoration(APP);
    let confirmed = json!({"confirm":APP});
    assert_api_error(&owner.post(&path, &confirmed), 404, "not-found");
    assert_api_error(&admin.post(&undo, &json!({})), 404, "not-found");
    owner.create_with_bundle(APP, &marked_bundle("alive"));
    owner
        .change_contributors(APP, &add(&[group("staff")]))
        .expect_status(200);
    let before = state_of(&owner, APP);
    assert_api_error(&admin.post(&undo, &json!({})), 404, "not-found");
    for body in [
        json!({}),
        json!({"confirm":"Board"}),
        json!({"confirm":"other"}),
        confirmed,
    ] {
        for outsider in [&admin, &vm.api_as(&bob())] {
            assert_api_error(&outsider.post(&path, &body), 403, "not-a-contributor");
        }
        if body["confirm"] != APP {
            assert_api_error(&owner.post(&path, &body), 409, "confirmation-required");
        }
    }
    assert_eq!(state_of(&owner, APP), before);
    assert_served_by(&vm, &vm.get_as(&bob(), APP, "/"), APP, "alive", 1);
    delete(&vm.api_as(&bob().in_groups(&["staff"])), APP);
    assert_api_error(&owner.post(&undo, &json!({})), 403, "not-an-administrator");
    assert_api_error(
        &owner.post(&path, &json!({"confirm":APP})),
        404,
        "not-found",
    );
    restore(&vm, APP);
    assert_eq!(state_of(&owner, APP), before);
    assert_api_error(&admin.post(&undo, &json!({})), 404, "not-found");
}

fn asks_the_builder(message: &str) {
    let words = message.to_lowercase();
    for required in ["ask", "builder", "confirm"] {
        assert!(words.contains(required), "{message}");
    }
}

#[test]
fn the_tool_requires_the_exact_name_and_warns_the_coding_agent_before_deleting() {
    let vm = admin::start();
    let owner = vm.api_as(&alice());
    owner.create_with_bundle(APP, &marked_bundle("live"));
    let builder = signed_in_as(&vm, &alice());
    let admin = signed_in_as(&vm, &administrator());
    let help = builder.run(&["delete", "--help"]).ok_text();
    asks_the_builder(&help);
    assert_delete_help(&help);
    let missing = builder.run(&["delete", APP]).text_error(3);
    let wrong = builder
        .run(&["delete", "--json", APP, "--confirm", "other"])
        .json_error(3, "confirmation-required");
    for message in [missing, wrong] {
        asks_the_builder(&message);
        let words = message.to_lowercase();
        assert!(
            words.contains(APP) && words.contains("stop") && words.contains("permanent"),
            "{message}"
        );
    }
    assert_served_by(&vm, &vm.get_as(&bob(), APP, "/"), APP, "live", 1);
    let earliest = thirty_days_from_now();
    let deleted = builder
        .run(&["delete", "--json", APP, "--confirm", APP])
        .ok_json();
    check_deadline(&deleted, APP, earliest);
    vm.get_as(&bob(), APP, "/").expect_status(404);
    builder
        .run(&["admin", "restore", "--json", APP])
        .json_error(3, "not-an-administrator");
    assert_eq!(
        admin.run(&["admin", "restore", "--json", APP]).ok_json(),
        json!({"application":APP})
    );
    assert_served_by(&vm, &vm.get_as(&bob(), APP, "/"), APP, "live", 1);
}

fn hidden(vm: &Vm) {
    let owner = vm.api_as(&alice());
    let admin = vm.api_as(&administrator());
    for api in [&owner, &admin] {
        for answer in [
            api.get_application(APP),
            api.list_versions(APP),
            api.get_version(APP, 1),
            api.get(&secrets::collection(APP)),
            api.get("/v1/applications/board/jobs"),
        ] {
            assert_api_error(&answer, 404, "not-found");
        }
    }
    assert_eq!(
        owner.list_applications().expect_status(200).json()["applications"],
        json!([])
    );
    assert!(admin::every_application(vm, 10).0.is_empty());
    for user in [alice(), bob(), administrator()] {
        let dashboard = Dashboard::new(vm, &user);
        assert!(dashboard.every_listed().is_empty());
        dashboard.get("/applications/board").expect_status(404);
        vm.get_as(&user, APP, "/").expect_status(404);
        vm.get_as(&user, APP, "/old.txt").expect_status(404);
    }
    let dashboard = Dashboard::new(vm, &administrator());
    let page = dashboard.page("/admin/applications", 200, "deleted Application");
    assert_eq!(page.count("data-vm-application"), 0);
    dashboard
        .get(&blackbox::admin_pages::disable_target(APP))
        .expect_status(404);
    for answer in [
        admin::enable(vm, &administrator(), APP),
        owner.send_bundle(APP, &marked_bundle("replacement")),
        owner.change_sharing(APP, &add(&[user("carol")])),
        owner.change_contributors(APP, &add(&[user("carol")])),
        go_back(&owner, APP, &from_to(2, Some(1))),
    ] {
        assert_api_error(&answer, 404, "not-found");
    }
    assert_api_error(
        &vm.api_as(&carol()).create_application(APP),
        409,
        "name-taken",
    );
}

#[test]
fn restart_keeps_the_reservation_deadline_versions_files_and_access_lists() {
    let vm = admin::start();
    let owner = vm.api_as(&alice());
    owner.create_application(APP).expect_status(201);
    owner
        .change_contributors(APP, &add(&[group("staff")]))
        .expect_status(200);
    owner
        .change_sharing(APP, &add(&[user("bob")]))
        .expect_status(200);
    send_site(
        &owner,
        APP,
        "first",
        "handler",
        &[File::new("old.txt", "first file")],
    )
    .expect_status(201);
    owner
        .send_bundle(APP, &marked_bundle("second"))
        .expect_status(201);
    let before = state_of(&owner, APP);
    let deleted = delete(&owner, APP);
    hidden(&vm);
    let vm = vm.restart();
    hidden(&vm);
    let sql = platform_sql(&vm);
    assert_eq!(
        sql.value(&format!(
            "SELECT expires_at = {}::timestamptz FROM applications WHERE name='board'",
            literal(deleted["expires_at"].as_str().unwrap())
        ))
        .as_deref(),
        Some("t")
    );
    restore(&vm, APP);
    assert_eq!(state_of(&vm.api_as(&alice()), APP), before);
    assert_served_by(&vm, &vm.get_as(&bob(), APP, "/"), APP, "second", 2);
    vm.get_as(&carol(), APP, "/").expect_status(403);
    let staff = vm.api_as(&carol().in_groups(&["staff"]));
    go_back(&staff, APP, &from_to(2, Some(1))).expect_status(200);
    assert_served_by(&vm, &vm.get_as(&bob(), APP, "/"), APP, "first", 1);
    assert_eq!(
        vm.get_as(&bob(), APP, "/old.txt").expect_status(200).body(),
        b"first file"
    );
}

#[test]
fn restore_preserves_an_existing_disable() {
    let vm = admin::start();
    let api = vm.api_as(&alice());
    api.create_with_bundle(APP, &marked_bundle("disabled"));
    admin::disable_ok(&vm, APP);
    let disabled = api.application(APP);
    delete(&api, APP);
    restore(&vm, APP);
    assert_eq!(api.application(APP), disabled);
    vm.get_as(&bob(), APP, "/").expect_status(503);
    admin::enable_ok(&vm, APP);
    assert_served_by(&vm, &vm.get_as(&bob(), APP, "/"), APP, "disabled", 1);
}

#[test]
fn deletion_interrupts_a_request_already_running_application_code() {
    let vm = admin::start();
    let api = vm.api_as(&alice());
    api.create_with_bundle(APP, &fixture_bundle(admin::WAITS));
    thread::scope(|scope| {
        let pending = scope.spawn(|| {
            let answer = vm.get_as(&bob(), APP, "/held?ms=8000");
            (answer, Instant::now())
        });
        vm.wait_for_record("held request entered Application code", |r| {
            r["event"] == "printed" && r["message"] == "waits: began /held"
        });
        delete(&api, APP);
        let deleted = Instant::now();
        let (answer, ended) = pending.join().unwrap();
        assert!(ended.saturating_duration_since(deleted) <= admin::IN_FLIGHT_ALLOWED);
        assert!(matches!(answer.status, 404 | 503), "{}", answer.describe());
    });
    vm.get_as(&bob(), APP, "/").expect_status(404);
}

fn replace(vm: &Vm, name: &str) {
    let api = vm.api_as(&carol());
    create_when_free(|| api.create_application(name));
    assert!(api.versions(name).is_empty());
}

#[test]
fn an_old_application_cookie_cannot_sign_the_same_contributor_into_a_replacement() {
    let mut at = administered(&[]);
    let tool = at.tool_credential_for(ADA);
    application_of_tool(&at, &tool, APP);
    let mut browser = at.browser_as(ADA);
    at.sign_in(&mut browser, APP, "/");
    let user = at.user_seen(&mut browser, APP);
    post_as_tool(&at, &tool, &deletion(APP), &json!({"confirm":APP})).expect_status(200);
    at.vm = expire_and_restart(at.vm, APP);
    browser.reach(at.vm.address());
    create_when_free(|| post_as_tool(&at, &tool, "/v1/applications", &json!({"name":APP})));
    post_as_tool(
        &at,
        &tool,
        "/v1/applications/board/versions",
        &blackbox::api::version_body(&fixture_bundle("honest.js")),
    )
    .expect_status(201);
    at.me(&mut browser).expect_status(200);
    at.assert_no_session(&mut browser, APP, "old cookie on a reused address");
    at.sign_in(&mut browser, APP, "/");
    assert_eq!(at.user_seen(&mut browser, APP), user);
}

#[test]
fn a_busy_own_database_keeps_the_name_reserved_until_cleanup_can_retry() {
    let (own, db) = history::installed();
    let holder = db.superuser();
    holder.batch("BEGIN");
    let sql = platform_sql(&own.vm);
    let database = format!(
        "SELECT oid FROM pg_database WHERE datname={}",
        literal(&db.name)
    );
    let oid = sql.value(&database).unwrap();
    delete(&own.api(), APP);
    let vm = restart_after_expiry(own.vm, APP);
    wait_for_retirement(&sql, &db);
    // Cleanup can defer DROP until the last writer exits. The original
    // database and its open transaction must survive the restart.
    let still_busy = |vm: &Vm| {
        assert_closed_during_cleanup(vm, &db);
        assert_eq!(holder.value("SELECT 1").as_deref(), Some("1"));
        assert_eq!(sql.value(&database).as_ref(), Some(&oid));
    };
    still_busy(&vm);
    let vm = vm.restart();
    still_busy(&vm);
    drop(holder);
    replace(&vm, APP);
    assert!(sql.value(&database).is_none());
    assert!(OwnDatabase::find(vm.platform(), APP).is_none());
}

fn database_roles(db: &OwnDatabase) -> [String; 3] {
    [db.runtime.clone(), platform_role(db), db.owner.clone()]
}

fn role_names(db: &OwnDatabase) -> String {
    let [runtime, platform, owner] = database_roles(db);
    blackbox::own_database::sql_array(&[&runtime, &platform, &owner])
}

// Prepare this before startup. One snapshot from a separate, already open
// session must see both committed claims and no usable expired credentials.
fn retirement_snapshot(first: &OwnDatabase, later: &OwnDatabase) -> String {
    format!(
        "WITH expected(app, roles) AS (VALUES ({}, {}), ({}, {}))
         SELECT e.app, a.retiring, r.rolname
         FROM expected e LEFT JOIN applications a ON a.name=e.app
         LEFT JOIN pg_authid r ON r.rolname::text=ANY(e.roles)
             AND (r.rolcanlogin OR r.rolpassword IS NOT NULL)
         WHERE a.retiring IS DISTINCT FROM true OR r.rolname IS NOT NULL",
        literal(&first.application),
        role_names(first),
        literal(&later.application),
        role_names(later)
    )
}

#[test]
fn readiness_claims_both_offline_expirations_even_when_the_first_database_is_busy() {
    let own = out_of_reach::start();
    let first = own.install("ahead", &[]);
    let later = own.install(APP, &[]);
    let retained = own.install("retained", &[]);
    let live = own.install("live", &[]);
    let holders = [first.superuser(), later.superuser()];
    for holder in &holders {
        holder.batch("BEGIN");
    }
    let sql = history::platform_sql(&first);
    delete(&own.api(), "ahead");
    delete(&own.api(), APP);
    let kept = delete(&own.api(), "retained");
    let stopped = kill(own.vm);
    set_expiry_in_past(&sql, "ahead", 2);
    set_expiry_in_past(&sql, APP, 1);
    assert_eq!(
        sql.value("SELECT count(*) FROM applications WHERE retiring")
            .as_deref(),
        Some("0")
    );
    assert_live_roles(&first);
    assert_live_roles(&later);
    let snapshot = retirement_snapshot(&first, &later);
    let vm = stopped.start();
    let unfinished = sql.batch(&snapshot);
    assert!(
        unfinished.is_empty(),
        "unclaimed or still open at readiness: {unfinished:?}"
    );
    for holder in &holders {
        assert_eq!(holder.value("SELECT 1").as_deref(), Some("1"));
    }
    assert_closed_during_cleanup(&vm, &later);
    assert_eq!(
        sql.value("SELECT count(*) FROM applications WHERE retiring")
            .as_deref(),
        Some("2")
    );
    assert_live_roles(&retained);
    assert_live_roles(&live);
    let own = Own { vm };
    assert_eq!(own.serving(&bob(), "live"), 1);
    own.vm.get_as(&bob(), "retained", "/").expect_status(404);
    assert_eq!(
        sql.value(&format!(
            "SELECT expires_at = {}::timestamptz FROM applications WHERE name='retained'",
            literal(kept["expires_at"].as_str().unwrap())
        ))
        .as_deref(),
        Some("t")
    );
    restore(&own.vm, "retained");
    assert_eq!(own.serving(&bob(), "retained"), 1);
    drop(holders);
}

// Report only the two flags, never the stored credential.
fn remaining_logins(db: &OwnDatabase) -> Vec<String> {
    let instance = db.instance();
    database_roles(db)
        .into_iter()
        .filter_map(|role| {
            instance.value(&format!(
                "SELECT rolname || ': login=' || rolcanlogin::text ||
                    ', password present=' || (rolpassword IS NOT NULL)::text
             FROM pg_authid WHERE rolname={} AND (rolcanlogin OR rolpassword IS NOT NULL)",
                literal(&role)
            ))
        })
        .collect()
}

fn wait_for_retirement(sql: &Sql, db: &OwnDatabase) {
    wait::until(
        "committed retirement with the old logins closed",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            sql.value("SELECT 1 FROM applications WHERE name='board' AND retiring")?;
            remaining_logins(db).is_empty().then_some(())
        },
    );
}

fn assert_closed_during_cleanup(vm: &Vm, db: &OwnDatabase) {
    assert_api_error(
        &vm.api_as(&carol()).create_application(APP),
        409,
        "name-taken",
    );
    assert_api_error(
        &vm.api_as(&administrator())
            .post(&restoration(APP), &json!({})),
        404,
        "not-found",
    );
    let remaining = remaining_logins(db);
    assert!(remaining.is_empty(), "during cleanup: {remaining:?}");
}

// A sequence records an attempted insert even when the fixture rejects
// the transaction. Reset it with the program stopped so ordinary shipping
// cannot be mistaken for an attempt during retirement.
fn pending_changes(db: &OwnDatabase, own: Own, rows: i64) -> (Stopped, Sql) {
    let sql = platform_sql(&own.vm);
    sql.batch(
        "CREATE SEQUENCE fixture_attempt;
         CREATE FUNCTION fixture_refuse() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           PERFORM nextval('fixture_attempt');
           RAISE EXCEPTION 'fixture: shipment unavailable';
         END $$;
         CREATE TRIGGER fixture_hold BEFORE INSERT ON change_history
           FOR EACH ROW EXECUTE FUNCTION fixture_refuse()",
    );
    let (_, answer) = own.one(
        &bob(),
        APP,
        &own_execute(
            "user",
            &format!(
                "INSERT INTO things(title) SELECT 'pending-' || n FROM generate_series(1,{rows}) n"
            ),
        ),
    );
    assert_ok(&answer, "write while shipment is unavailable");
    delete(&own.api(), APP);
    let stopped = stop_and_expire(own.vm, APP);
    assert_eq!(history::outbox_count(db), rows);
    assert_eq!(count_with(&sql, APP, "true"), 0);
    sql.batch("ALTER SEQUENCE fixture_attempt RESTART");
    (stopped, sql)
}

fn retired_name(sql: &Sql) -> String {
    let id = sql
        .value("SELECT id FROM applications WHERE name='board'")
        .unwrap();
    format!(":{id}:{APP}")
}

fn audit_change_inserts(sql: &Sql, table: &str) {
    sql.batch(&format!(
        "CREATE TABLE {table} (title text);
         CREATE FUNCTION {table}_record() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN INSERT INTO {table} VALUES (NEW.new->>'title'); RETURN NEW; END $$;
         CREATE TRIGGER {table}_record AFTER INSERT ON change_history
           FOR EACH ROW EXECUTE FUNCTION {table}_record()"
    ));
}

fn wait_for_shipment(vm: &Vm, db: &OwnDatabase, sql: &Sql, signal: &str) {
    let exists = format!(
        "SELECT 1 FROM pg_database WHERE datname={}",
        literal(&db.name)
    );
    wait::until(
        "retirement shipment",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            assert!(
                sql.value(&exists).is_some(),
                "own database dropped with unacknowledged changes"
            );
            sql.value(signal)
        },
    );
    assert_closed_during_cleanup(vm, db);
}

#[test]
fn only_the_worker_holding_the_own_database_lock_can_ship_and_drop_it() {
    let own = out_of_reach::start();
    let db = own.install(APP, &history::history_standard());
    let (stopped, sql) = pending_changes(&db, own, 1);
    let retired = retired_name(&sql);
    // This platform session stands in for another worker. No connection
    // to the own database stays open to prevent DROP independently.
    let key = sql
        .value(
            "SELECT hashtextextended('vm own database ' || id::bigint::text, 0)
         FROM applications WHERE name='board'",
        )
        .unwrap()
        .parse::<i64>()
        .unwrap();
    sql.batch(&format!("SELECT pg_advisory_lock({key}::bigint)"));
    // Permit every insert, recording even an attempted shipment that rolls back.
    sql.batch(
        "CREATE OR REPLACE FUNCTION fixture_refuse() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           PERFORM nextval('fixture_attempt');
           RETURN NEW;
         END $$",
    );
    let vm = stopped.start();
    wait_for_retirement(&sql, &db);
    assert_closed_during_cleanup(&vm, &db);
    let exists = format!(
        "SELECT 1 FROM pg_database WHERE datname={}",
        literal(&db.name)
    );
    wait::rounds(8, Duration::from_millis(250), |_| {
        assert!(
            sql.value(&exists).is_some(),
            "dropped under another worker's lock"
        );
        assert_eq!(
            sql.value("SELECT is_called FROM fixture_attempt")
                .as_deref(),
            Some("f")
        );
    });
    assert_eq!(history::outbox_count(&db), 1);
    assert_eq!(
        sql.value("SELECT count(*) FROM change_history").as_deref(),
        Some("0")
    );
    assert_eq!(
        sql.value(&format!("SELECT pg_advisory_unlock({key}::bigint)"))
            .as_deref(),
        Some("t")
    );
    replace(&vm, APP);
    assert!(sql.value(&exists).is_none());
    assert_eq!(
        sql.value("SELECT is_called FROM fixture_attempt")
            .as_deref(),
        Some("t"),
        "the pending change was never shipped"
    );
    assert_eq!(count_with(&sql, &retired, "true"), 0);
    assert_eq!(count_with(&sql, APP, "true"), 0);
    assert_eq!(
        sql.value("SELECT count(*) FROM change_history").as_deref(),
        Some("0")
    );
}

#[test]
fn a_silently_skipped_change_keeps_the_batch_pending_until_restart() {
    let own = out_of_reach::start();
    let db = own.install(APP, &history::history_standard());
    let (stopped, sql) = pending_changes(&db, own, 3);
    let retired = retired_name(&sql);
    // Keep the original ids outside the transaction even if the whole
    // shipment rolls back. Only the middle row is silently skipped.
    sql.batch(
        "CREATE SEQUENCE fixture_first;
         CREATE SEQUENCE fixture_middle;
         CREATE SEQUENCE fixture_last;
         CREATE OR REPLACE FUNCTION fixture_refuse() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           CASE NEW.new->>'title'
             WHEN 'pending-1' THEN PERFORM setval('fixture_first', NEW.id);
             WHEN 'pending-2' THEN
               PERFORM setval('fixture_middle', NEW.id);
               PERFORM nextval('fixture_attempt');
               RETURN NULL;
             WHEN 'pending-3' THEN PERFORM setval('fixture_last', NEW.id);
           END CASE;
           RETURN NEW;
         END $$",
    );
    let vm = stopped.start();
    // A second attempt proves the first has settled before checking the outbox.
    wait_for_shipment(
        &vm,
        &db,
        &sql,
        "SELECT 1 FROM fixture_attempt WHERE last_value >= 2",
    );
    assert_eq!(
        history::outbox_count(&db),
        3,
        "acknowledged an incomplete batch"
    );
    let stopped = kill(vm);
    sql.batch("DROP TRIGGER fixture_hold ON change_history");
    let vm = stopped.start();
    replace(&vm, APP);
    for sequence in ["fixture_first", "fixture_middle", "fixture_last"] {
        assert_eq!(
            sql.value(&format!("SELECT is_called FROM {sequence}"))
                .as_deref(),
            Some("t"),
            "{sequence} was never attempted"
        );
    }
    assert_eq!(
        sql.value("SELECT count(*) FROM change_history").as_deref(),
        Some("0")
    );
    assert_eq!(count_with(&sql, &retired, "true"), 0);
    assert_eq!(count_with(&sql, APP, "true"), 0);
}

#[test]
fn failed_retirement_shipment_preserves_the_outbox_and_retries_in_bounded_batches() {
    const ROWS: i64 = BATCH_ROWS + 1;
    let own = out_of_reach::start();
    let db = own.install(APP, &history::history_standard());
    let (stopped, sql) = pending_changes(&db, own, ROWS);
    let retired = retired_name(&sql);
    let vm = stopped.start();
    wait_for_shipment(
        &vm,
        &db,
        &sql,
        "SELECT 1 FROM fixture_attempt WHERE is_called",
    );
    assert_eq!(history::outbox_count(&db), ROWS);
    assert_eq!(
        sql.value("SELECT count(*) FROM change_history").as_deref(),
        Some("0")
    );
    // Record the inserting transactions.
    let roles = role_names(&db);
    let installer = literal(vm.platform().role());
    let observer = sql
        .value("SELECT pg_backend_pid()")
        .unwrap()
        .parse::<i32>()
        .unwrap();
    sql.batch(&format!(
        "BEGIN;
         CREATE TABLE fixture_shipments (batch xid8, amount bigint, reopened boolean, limited_writer boolean);
         CREATE FUNCTION fixture_record() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           INSERT INTO fixture_shipments SELECT pg_current_xact_id(), count(*),
             EXISTS (SELECT FROM pg_roles WHERE rolcanlogin AND rolname::text=ANY({roles})),
             pg_backend_pid() <> {observer} AND SESSION_USER = {installer}
               AND EXISTS (SELECT FROM pg_roles WHERE rolname=SESSION_USER
                           AND rolcanlogin AND rolcreatedb AND rolcreaterole AND NOT rolsuper)
             FROM shipped;
           RETURN NULL;
         END $$;
         CREATE TRIGGER fixture_batches AFTER INSERT ON change_history
           REFERENCING NEW TABLE AS shipped FOR EACH STATEMENT EXECUTE FUNCTION fixture_record();
         DROP TRIGGER fixture_hold ON change_history;
         COMMIT",
    ));
    replace(&vm, APP);
    assert_eq!(
        sql.value("SELECT coalesce(sum(amount),0) FROM fixture_shipments WHERE limited_writer")
            .unwrap()
            .parse::<i64>()
            .unwrap(),
        ROWS,
        "all changes must be shipped by the limited installation login"
    );
    assert!(
        sql.value("SELECT 1 FROM fixture_shipments WHERE reopened")
            .is_none()
    );
    let largest = sql
        .value(
            "SELECT max(n) FROM (SELECT sum(amount) AS n FROM fixture_shipments GROUP BY batch) b",
        )
        .unwrap()
        .parse::<i64>()
        .unwrap();
    assert!(
        (1..=BATCH_ROWS).contains(&largest),
        "largest batch: {largest}"
    );
    assert_eq!(count_with(&sql, &retired, "true"), 0);
    assert_eq!(count_with(&sql, APP, "true"), 0);
    assert_eq!(
        sql.value("SELECT count(*) FROM change_history").as_deref(),
        Some("0"),
        "the shipped Change history was quarantined instead of deleted"
    );
    let own = Own { vm };
    let version = version_body_with_migrations(
        &fixture_bundle("operations.js"),
        &[],
        &history::history_standard(),
    );
    own.vm
        .api_as(&carol())
        .send_version(APP, &version)
        .expect_status(201);
    let history = history_call("user", "public", "things", &json!({}));
    assert!(changes_of(&own.one(&carol(), APP, &history).1).is_empty());
}

#[test]
fn retirement_resumes_final_shipment_after_connections_were_disabled() {
    let own = out_of_reach::start();
    let db = own.install(APP, &history::history_standard());
    let (stopped, sql) = pending_changes(&db, own, 1);
    let retired = retired_name(&sql);
    let vm = stopped.start();
    wait_for_shipment(
        &vm,
        &db,
        &sql,
        "SELECT 1 FROM fixture_attempt WHERE is_called",
    );
    let stopped = kill(vm);
    // Simulate a crash after barring new connections but before transferring
    // the last change. Only the stopped fixture's own database is affected.
    let instance = db.instance();
    instance.batch(&format!(
        "ALTER DATABASE {} ALLOW_CONNECTIONS false",
        ident(&db.name)
    ));
    assert_eq!(
        instance
            .value(&format!(
                "SELECT datallowconn FROM pg_database WHERE datname={}",
                literal(&db.name)
            ))
            .as_deref(),
        Some("f")
    );
    sql.batch("DROP TRIGGER fixture_hold ON change_history");
    audit_change_inserts(&sql, "fixture_resumed_shipments");
    let vm = stopped.start();
    replace(&vm, APP);
    assert_eq!(
        sql.batch("SELECT title FROM fixture_resumed_shipments"),
        vec![vec![Some("pending-1".to_owned())]],
        "the unacknowledged change was not shipped exactly once"
    );
    assert_eq!(count_with(&sql, &retired, "true"), 0);
    assert_eq!(count_with(&sql, APP, "true"), 0);
    assert_eq!(
        sql.value("SELECT count(*) FROM change_history").as_deref(),
        Some("0")
    );
    assert!(OwnDatabase::find(vm.platform(), APP).is_none());
    assert!(remaining_logins(&db).is_empty());
}

#[test]
fn interrupted_outbox_acknowledgment_does_not_duplicate_the_committed_change() {
    let own = out_of_reach::start();
    let db = own.install(APP, &history::history_standard());
    let (stopped, sql) = pending_changes(&db, own, 1);
    let retired = retired_name(&sql);
    db.rows(
        "CREATE FUNCTION fixture_no_ack() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RAISE EXCEPTION 'fixture: interrupted acknowledgment'; END $$;
         CREATE TRIGGER fixture_ack BEFORE DELETE ON vm.outbox
           FOR EACH ROW EXECUTE FUNCTION fixture_no_ack()",
    );
    sql.batch("DROP TRIGGER fixture_hold ON change_history");
    audit_change_inserts(&sql, "fixture_interrupted_shipments");
    let vm = stopped.start();
    wait_for_shipment(&vm, &db, &sql, "SELECT 1 FROM change_history");
    let stopped = kill(vm);
    assert_eq!(history::outbox_count(&db), 1);
    db.rows("DROP TRIGGER fixture_ack ON vm.outbox");
    let vm = stopped.start();
    replace(&vm, APP);
    assert_eq!(
        sql.value("SELECT count(*) FROM fixture_interrupted_shipments")
            .as_deref(),
        Some("1"),
        "interrupted acknowledgment duplicated or lost the change"
    );
    assert_eq!(
        sql.value("SELECT title FROM fixture_interrupted_shipments")
            .as_deref(),
        Some("pending-1")
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM change_history").as_deref(),
        Some("0")
    );
    assert_eq!(count_with(&sql, &retired, "true"), 0);
    assert_eq!(count_with(&sql, APP, "true"), 0);
}

#[test]
fn the_last_transaction_committing_during_retirement_is_shipped_before_drop() {
    let own = out_of_reach::start();
    let db = own.install(APP, &history::history_standard());
    let (stopped, sql) = pending_changes(&db, own, 1);
    let retired = retired_name(&sql);
    sql.batch("DROP TRIGGER fixture_hold ON change_history");
    audit_change_inserts(&sql, "fixture_last_shipments");
    // Stage the one genuine captured change without interpreting its private
    // columns. Only the fixture transaction can see it until COMMIT.
    let writer = db.superuser();
    writer.batch(
        "CREATE TEMP TABLE pending AS WITH moved AS (DELETE FROM vm.outbox RETURNING *)
           SELECT * FROM moved",
    );
    writer.batch("BEGIN; INSERT INTO vm.outbox OVERRIDING SYSTEM VALUE SELECT * FROM pending");
    assert_eq!(
        writer.value("SELECT count(*) FROM vm.outbox").as_deref(),
        Some("1")
    );
    assert_eq!(history::outbox_count(&db), 0);
    let vm = stopped.start();
    wait::until(
        "retirement closing logins",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || remaining_logins(&db).is_empty().then_some(()),
    );
    assert_closed_during_cleanup(&vm, &db);
    writer.batch("COMMIT");
    drop(writer);
    replace(&vm, APP);
    assert_eq!(
        sql.value("SELECT title FROM fixture_last_shipments")
            .as_deref(),
        Some("pending-1"),
        "the last committed outbox change was not shipped"
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM fixture_last_shipments")
            .as_deref(),
        Some("1"),
        "the last committed outbox change was shipped more than once"
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM change_history").as_deref(),
        Some("0")
    );
    assert_eq!(count_with(&sql, &retired, "true"), 0);
    assert_eq!(count_with(&sql, APP, "true"), 0);
}

fn assert_live_roles(db: &OwnDatabase) {
    let instance = db.instance();
    for role in database_roles(db) {
        let ready = instance.value(&format!(
            "SELECT rolcanlogin::text || ',' || (rolpassword IS NOT NULL)::text
             FROM pg_authid WHERE rolname={}",
            literal(&role)
        ));
        assert_eq!(
            ready.as_deref(),
            Some(if role == db.owner {
                "false,false"
            } else {
                "true,true"
            }),
            "{role}"
        );
    }
}

#[test]
fn expiry_closes_only_the_retired_applications_roles_with_limited_platform_privileges() {
    let own = out_of_reach::start();
    let expired = own.install(APP, &history::history_standard());
    let live = own.install("neighbour", &history::history_standard());
    assert_live_roles(&expired);
    assert_live_roles(&live);
    let insert = own_execute("user", "INSERT INTO things(title) VALUES ('live')");
    assert_ok(&own.one(&bob(), "neighbour", &insert).1, "before expiry");
    assert_eq!(history::history(&live).len(), 1);
    delete(&own.api(), APP);
    let own = Own {
        vm: restart_after_expiry(own.vm, APP),
    };
    replace(&own.vm, APP);
    let remaining = remaining_logins(&expired);
    assert_live_roles(&live);
    assert_eq!(own.serving(&bob(), "neighbour"), 1);
    assert_ok(&own.one(&bob(), "neighbour", &insert).1, "after expiry");
    assert_eq!(live.column("SELECT count(*) FROM things"), ["2"]);
    assert_eq!(history::history(&live).len(), 2);
    assert!(remaining.is_empty(), "at name reuse: {remaining:?}");
}

// Model an interrupted cleanup that dropped this fixture's own database
// while its roles still had credentials. Only touch roles that still exist.
fn restart_with_stale_logins(vm: Vm, ahead: &OwnDatabase, db: &OwnDatabase) -> Vm {
    let stopped = kill(vm);
    let sql = history::platform_sql(db);
    set_expiry_in_past(&sql, "ahead", 2);
    sql.batch("ALTER SEQUENCE fixture_retry RESTART");
    let instance = db.instance();
    assert!(
        instance
            .value(&format!(
                "SELECT 1 FROM pg_database WHERE datname={}",
                literal(&db.name)
            ))
            .is_none()
    );
    for role in database_roles(db) {
        if db.role_exists(&role) {
            db.set_known_password(&role);
            instance.batch(&format!("ALTER ROLE {} LOGIN", ident(&role)));
            assert_eq!(instance.value(&format!(
                "SELECT rolcanlogin AND rolpassword IS NOT NULL FROM pg_authid WHERE rolname={}",
                literal(&role)
            )).as_deref(), Some("t"));
        }
    }
    let snapshot = retirement_snapshot(ahead, db);
    let vm = stopped.start();
    let still_open = sql.batch(&snapshot);
    assert!(
        still_open.is_empty(),
        "unclaimed or still open at readiness: {still_open:?}"
    );
    vm
}

#[test]
fn interrupted_batches_preserve_the_reservation_and_leave_the_replacement_alone() {
    let own = Own::start();
    let ahead = own.install("ahead", &[]);
    let db = own.install(APP, &history::history_standard());
    // Exactly 300 small changes and 35 Versions, just beyond cleanup's
    // 256-row and 32-Version bounds.
    let (_, written) = own.one(
        &bob(),
        APP,
        &own_execute(
            "user",
            "INSERT INTO things(title) SELECT 'old-' || n FROM generate_series(1,300) n",
        ),
    );
    assert_ok(&written, "old data");
    assert_eq!(history::history(&db).len(), 300);
    let mut version = version_body_with_migrations(
        &fixture_bundle("operations.js"),
        &[],
        &history::history_standard(),
    );
    version["declared_access"]["jobs"] = json!(["digest"]);
    for number in 2..=35 {
        let sent = own.api().send_version(APP, &version);
        assert_eq!(sent.expect_status(201).json()["number"], number);
    }
    own.vm
        .api_as(&bob())
        .post(
            "/v1/applications/board/jobs",
            &json!({"name":"digest","every_seconds":3600}),
        )
        .expect_status(201);
    let sql = platform_sql(&own.vm);
    let original_id = sql
        .value("SELECT id FROM applications WHERE name='board'")
        .unwrap();
    let retired = format!(":{original_id}:{APP}");
    let retired_changes = format!(
        "SELECT count(*) FROM change_history WHERE application IN ({}, {})",
        literal(APP),
        literal(&retired)
    );
    delete(&own.api(), APP);
    let stopped = kill(own.vm);
    // Fail the second nonempty batch until the fixture releases it. A
    // single unbounded DELETE cannot pass this checkpoint either.
    sql.batch(
        "CREATE SEQUENCE fixture_retry;
         CREATE TABLE fixture_batches (removed integer NOT NULL);
         CREATE FUNCTION fixture_stop() RETURNS trigger LANGUAGE plpgsql AS $$
         DECLARE amount integer := (SELECT count(*) FROM removed_versions
             WHERE application_id=(SELECT id FROM applications WHERE name='board'));
         BEGIN
           IF amount > 32 OR (amount > 0 AND EXISTS (SELECT FROM fixture_batches)) THEN
             PERFORM nextval('fixture_retry');
             RAISE EXCEPTION 'fixture: interrupted cleanup';
           END IF;
           IF amount > 0 THEN INSERT INTO fixture_batches VALUES (amount); END IF;
           RETURN NULL;
         END $$;
         CREATE TRIGGER fixture_pause AFTER DELETE ON versions
           REFERENCING OLD TABLE AS removed_versions FOR EACH STATEMENT EXECUTE FUNCTION fixture_stop();
         CREATE FUNCTION fixture_limit() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF (SELECT count(*) FROM removed_changes) > 256 THEN
             RAISE EXCEPTION 'fixture: oversized Change history batch';
           END IF;
           RETURN NULL;
         END $$;
         CREATE TRIGGER fixture_bound AFTER DELETE ON change_history
           REFERENCING OLD TABLE AS removed_changes FOR EACH STATEMENT EXECUTE FUNCTION fixture_limit()"
    );
    let vm = restart_after_expiry(stopped.start(), APP);
    wait::until(
        "one committed Version batch",
        Duration::from_secs(30),
        Duration::from_millis(100),
        || sql.value("SELECT removed FROM fixture_batches"),
    );
    let holder = ahead.superuser();
    holder.batch("BEGIN");
    delete(&vm.api_as(&installer()), "ahead");
    let vm = restart_with_stale_logins(vm, &ahead, &db);
    assert_eq!(holder.value("SELECT 1").as_deref(), Some("1"));
    drop(holder);
    wait::until(
        "next Version batch blocked after restart",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || sql.value("SELECT 1 FROM fixture_retry WHERE is_called"),
    );
    assert_closed_during_cleanup(&vm, &db);
    assert_eq!(
        sql.value("SELECT removed FROM fixture_batches").as_deref(),
        Some("32")
    );
    assert_eq!(
        sql.value(&format!(
            "SELECT count(*) FROM versions WHERE application_id={}",
            literal(&original_id)
        ))
        .as_deref(),
        Some("3")
    );
    assert!(
        sql.value(&format!(
            "SELECT 1 FROM pg_database WHERE datname={}",
            literal(&db.name)
        ))
        .is_none(),
        "cleanup recreated or retained the expired own database"
    );
    assert!(admin::every_application(&vm, 10).0.is_empty());
    assert_eq!(
        vm.api_as(&installer())
            .list_applications()
            .expect_status(200)
            .json()["applications"],
        json!([])
    );
    assert_api_error(
        &vm.api_as(&bob()).get("/v1/applications/board/jobs"),
        404,
        "not-found",
    );
    sql.batch("DROP TRIGGER fixture_pause ON versions");
    replace(&vm, APP);
    let remaining = remaining_logins(&db);
    assert!(
        remaining.is_empty(),
        "after interrupted cleanup: {remaining:?}"
    );
    assert!(
        sql.value(&format!(
            "SELECT 1 FROM versions WHERE application_id={}",
            literal(&original_id)
        ))
        .is_none()
    );
    assert_eq!(sql.value(&retired_changes).as_deref(), Some("0"));
    assert!(OwnDatabase::find(vm.platform(), APP).is_none());
    let owner = vm.api_as(&carol());
    let version = version_body_with_migrations(
        &fixture_bundle("operations.js"),
        &[],
        &history::history_standard(),
    );
    owner.send_version(APP, &version).expect_status(201);
    let own = Own { vm };
    let fresh = own.own_database(APP);
    let oid = fresh
        .superuser()
        .value("SELECT oid FROM pg_database WHERE datname=current_database()")
        .unwrap();
    let history = history_call("user", "public", "things", &json!({}));
    assert!(changes_of(&own.one(&carol(), APP, &history).1).is_empty());
    let (_, written) = own.one(
        &carol(),
        APP,
        &own_execute("user", "INSERT INTO things(title) VALUES ('new')"),
    );
    assert_ok(&written, "new data");
    history::wait_shipped(&fresh);
    let own = Own {
        vm: own.vm.restart(),
    };
    let restarted = own.own_database(APP);
    assert_eq!(
        restarted
            .superuser()
            .value("SELECT oid FROM pg_database WHERE datname=current_database()"),
        Some(oid)
    );
    assert_eq!(restarted.column("SELECT title FROM things"), ["new"]);
    assert_eq!(changes_of(&own.one(&carol(), APP, &history).1).len(), 1);
    let api = own.vm.api_as(&carol());
    api.share_with_everyone(APP);
    assert_eq!(
        own.vm
            .api_as(&bob())
            .get("/v1/applications/board/jobs")
            .expect_status(200)
            .json()["jobs"],
        json!([])
    );
    assert_eq!(
        sql.value(&format!(
            "SELECT count(*) FROM change_history WHERE application={}",
            literal(&retired)
        ))
        .as_deref(),
        Some("0")
    );
    assert_eq!(
        sql.value(&format!(
            "SELECT count(*) FROM change_history WHERE application={}",
            literal(APP)
        ))
        .as_deref(),
        Some("1"),
        "only the replacement's own Change history remains"
    );
    let listed = admin::every_application(&own.vm, 10).0;
    assert_eq!(admin::names(&listed), [APP]);
    assert_eq!(listed[0]["serving_version"], 1);
    assert_eq!(listed[0]["disabled"], Value::Null);
    let mine = api.list_applications().expect_status(200).json();
    assert_eq!(mine["applications"][0]["serving_version"], 1);
    assert_eq!(mine["applications"][0]["disabled"], false);
    assert_eq!(
        admin::names(mine["applications"].as_array().unwrap()),
        [APP]
    );
}

#[test]
fn data_and_history_restore_then_expire_while_the_operation_log_survives_reuse() {
    let (own, db) = history::installed();
    let (response, answer) = own.one(
        &bob(),
        APP,
        &own_execute("user", "INSERT INTO things(title) VALUES ('retained')"),
    );
    assert_ok(&answer, "write before deletion");
    let entry = own.entry_of(&response);
    let changes = history::history(&db);
    assert!(!changes.is_empty());
    Dummy::fresh().set(&own.vm, APP, secrets::NAME, "api.example.com", "bearer");
    let sql = platform_sql(&own.vm);
    let id = sql
        .value("SELECT id FROM applications WHERE name='board'")
        .unwrap();
    delete(&own.api(), APP);
    assert!(own.log().contains(&entry));
    let own = Own {
        vm: own.vm.restart(),
    };
    restore(&own.vm, APP);
    assert_eq!(
        own.own_database(APP).column("SELECT title FROM things"),
        ["retained"]
    );
    assert_eq!(history::history(&db), changes);
    delete(&own.api(), APP);
    let vm = restart_after_expiry(own.vm, APP);
    let admin = vm.api_as(&administrator());
    assert!(admin.operation_log_entries().contains(&entry));
    replace(&vm, APP);
    assert!(
        sql.value(&format!(
            "SELECT 1 FROM pg_database WHERE datname={}",
            literal(&db.name)
        ))
        .is_none()
    );
    assert!(
        sql.value(&format!(
            "SELECT 1 FROM versions WHERE application_id={}",
            literal(&id)
        ))
        .is_none()
    );
    let new = vm.api_as(&carol());
    assert_eq!(
        new.get(&secrets::collection(APP)).expect_status(200).json(),
        json!({"secrets":[]})
    );
    let version =
        version_body_with_migrations(&marked_bundle("fresh"), &[], &history::history_standard());
    new.send_version(APP, &version).expect_status(201);
    let fresh = OwnDatabase::find(vm.platform(), APP).unwrap();
    assert!(fresh.column("SELECT title FROM things").is_empty());
    assert_served_by(&vm, &vm.get_as(&carol(), APP, "/"), APP, "fresh", 1);
    for previous in [installer(), bob()] {
        vm.get_as(&previous, APP, "/").expect_status(403);
    }
    assert!(admin.operation_log_entries().contains(&entry));
    assert_eq!(
        sql.value(&format!(
            "SELECT count(*) FROM change_history WHERE application IN ({}, {})",
            literal(APP),
            literal(&format!(":{id}:{APP}"))
        ))
        .as_deref(),
        Some("0"),
        "the expired Change history was quarantined instead of deleted"
    );
    assert_eq!(
        sql.value(&format!(
            "SELECT count(*) FROM application_secrets WHERE application_id={}",
            literal(&id)
        ))
        .as_deref(),
        Some("0")
    );
}

#[test]
fn expiry_deletes_all_associated_data_and_leaves_operation_log_neighbour_and_isolated_rows() {
    let (own, db) = history::installed();
    let sql = platform_sql(&own.vm);
    let id = sql
        .value("SELECT id FROM applications WHERE name='board'")
        .unwrap();
    let retired = format!(":{id}:{APP}");
    let owner = own.api();
    owner
        .change_contributors(APP, &add(&[group("staff")]))
        .expect_status(200);
    owner
        .change_sharing(APP, &add(&[user("bob")]))
        .expect_status(200);
    admin::place_usage(&own.vm, APP, 0, &bob().id, 3);
    let old_secret = Dummy::fresh();
    old_secret.set(&own.vm, APP, secrets::NAME, "api.example.com", "bearer");
    let (response, answer) = own.one(
        &bob(),
        APP,
        &own_execute("user", "INSERT INTO things(title) VALUES ('retained')"),
    );
    assert_ok(&answer, "write before expiry");
    let entry = own.entry_of(&response);
    history::wait_shipped(&db);
    own.install("neighbour", &[]);
    let digest = "a".repeat(64);
    let isolated = ":999999:board";
    let isolated_digest = "e".repeat(64);
    sql.batch(&format!(
        "INSERT INTO static_files (application_name, sha256, size, sent_by)
           VALUES ({app}, {digest}, 1, 'alice');
         INSERT INTO static_file_pieces (application_name, sha256, upload, piece, bytes)
           VALUES ({app}, {digest}, 17, 0, decode('6b', 'hex'));
         INSERT INTO version_static_files (application_id, number, application_name, path, sha256, size)
           VALUES ({id}, 1, {app}, 'old.txt', {digest}, 1);
         INSERT INTO external_git_bindings (application_id, repository, generation)
           VALUES ({id}, '/external/board.git', 'generation-1');
         INSERT INTO application_usage (application, day, user_id, requests)
           VALUES ({isolated}, CURRENT_DATE, 'bob', 5);
         INSERT INTO static_files (application_name, sha256, size, sent_by)
           VALUES ({isolated}, {isolated_digest}, 1, 'alice');
         INSERT INTO change_history (application, id, at, schema_name, table_name, kind, key, old, new,
                                     changed, user_id, actor, request, migration, structure)
           VALUES ({isolated}, 999999999, now(), 'public', 'things', 'insert', NULL, NULL,
                   jsonb_build_object('title', 'isolated'), NULL, 'harness', 'user',
                   'isolated', NULL, NULL);
         INSERT INTO users (id, name, email, first_sign_in, updated_at, groups_read)
           VALUES ('seed-session', '', '', now(), now(), 'read');
         WITH s AS (
           INSERT INTO sessions (digest, user_id, groups, started_at, renewed_at, ends_at, groups_read)
           VALUES (decode(repeat('aa', 32), 'hex'), 'seed-session', ARRAY['staff'],
                   now(), now(), now() + interval '1 hour', 'read')
           RETURNING id
         )
         INSERT INTO application_sessions (digest, session_id, application)
           SELECT decode(repeat('bb', 32), 'hex'), id, {app} FROM s;
         INSERT INTO session_codes (digest, session_id, application, state_digest, made_at, application_id)
           VALUES (decode(repeat('cc', 32), 'hex'),
                   (SELECT id FROM sessions WHERE user_id='seed-session'), {app},
                   decode(repeat('dd', 32), 'hex'), now(), {id})",
        app = literal(APP),
        id = id,
        digest = literal(&digest),
        isolated = literal(isolated),
        isolated_digest = literal(&isolated_digest),
    ));
    let count = |table: &str, condition: &str| -> i64 {
        sql.value(&format!("SELECT count(*) FROM {table} WHERE {condition}"))
            .unwrap_or_else(|| panic!("no count for {table}"))
            .parse()
            .unwrap()
    };
    for (table, condition, why) in [
        (
            "application_entries",
            format!("application_id={id}"),
            "permissions",
        ),
        (
            "application_secrets",
            format!("application_id={id}"),
            "Secrets",
        ),
        (
            "application_usage",
            format!("application={}", literal(APP)),
            "usage",
        ),
        (
            "static_files",
            format!("application_name={}", literal(APP)),
            "static files",
        ),
        (
            "static_file_pieces",
            format!("application_name={}", literal(APP)),
            "static pieces",
        ),
        (
            "version_static_files",
            format!("application_id={id}"),
            "Version static files",
        ),
        (
            "change_history",
            format!("application={}", literal(APP)),
            "Change history",
        ),
        (
            "external_git_bindings",
            format!("application_id={id}"),
            "external Git bindings",
        ),
        (
            "application_sessions",
            format!("application={}", literal(APP)),
            "Application sessions",
        ),
        (
            "session_codes",
            format!("application_id={id}"),
            "one-time codes",
        ),
    ] {
        assert!(count(table, &condition) > 0, "the fixture seeded no {why}");
    }

    delete(&owner, APP);
    let stopped = kill(own.vm);
    set_expiry_in_past(&sql, APP, 1);
    let vm = stopped.start();
    wait::until(
        "the expired Application's name is released",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            (sql.value("SELECT 1 WHERE NOT EXISTS (SELECT FROM applications WHERE name='board')")
                .is_some()
                && OwnDatabase::find(vm.platform(), APP).is_none())
            .then_some(())
        },
    );
    assert_eq!(
        sql.value(&format!(
            "SELECT count(*) FROM applications WHERE id={id} OR name IN ({}, {})",
            literal(APP),
            literal(&retired)
        ))
        .as_deref(),
        Some("0"),
        "the expired Application row or a quarantined copy remains"
    );
    for (table, condition, why) in [
        ("versions", format!("application_id={id}"), "Versions"),
        (
            "application_entries",
            format!("application_id={id}"),
            "permissions",
        ),
        (
            "application_secrets",
            format!("application_id={id}"),
            "Secrets",
        ),
        (
            "application_usage",
            format!("application IN ({}, {})", literal(APP), literal(&retired)),
            "usage",
        ),
        (
            "static_files",
            format!(
                "application_name IN ({}, {})",
                literal(APP),
                literal(&retired)
            ),
            "static files",
        ),
        (
            "static_file_pieces",
            format!(
                "application_name IN ({}, {})",
                literal(APP),
                literal(&retired)
            ),
            "static pieces",
        ),
        (
            "version_static_files",
            format!(
                "application_id={id} OR application_name IN ({}, {})",
                literal(APP),
                literal(&retired)
            ),
            "Version static files",
        ),
        (
            "change_history",
            format!("application IN ({}, {})", literal(APP), literal(&retired)),
            "Change history",
        ),
        (
            "hosted_git_pushes",
            format!("application_id={id}"),
            "push records",
        ),
        (
            "external_git_bindings",
            format!("application_id={id}"),
            "external Git bindings",
        ),
        (
            "own_databases",
            format!("application_id={id}"),
            "own database record",
        ),
        (
            "own_database_states",
            format!("application_id={id}"),
            "own database state",
        ),
        (
            "application_sessions",
            format!("application IN ({}, {})", literal(APP), literal(&retired)),
            "Application sessions",
        ),
        (
            "session_codes",
            format!(
                "application_id={id} OR application IN ({}, {})",
                literal(APP),
                literal(&retired)
            ),
            "one-time codes",
        ),
    ] {
        assert_eq!(
            count(table, &condition),
            0,
            "{why} of the expired Application remain"
        );
    }
    // Already isolated rows under a quarantined name are not this retirement.
    assert_eq!(
        count(
            "static_files",
            &format!("application_name={}", literal(isolated))
        ),
        1
    );
    assert_eq!(
        count(
            "application_usage",
            &format!("application={}", literal(isolated))
        ),
        1
    );
    assert_eq!(
        count(
            "change_history",
            &format!("application={}", literal(isolated))
        ),
        1
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM applications WHERE name='neighbour'")
            .as_deref(),
        Some("1")
    );
    assert!(OwnDatabase::find(vm.platform(), "neighbour").is_some());
    let administrator_api = vm.api_as(&administrator());
    assert!(administrator_api.operation_log_entries().contains(&entry));

    let replacement = vm.api_as(&carol());
    replacement.create_application(APP).expect_status(201);
    let fresh = replacement.application(APP);
    assert_eq!(fresh["shared_with"], json!([]), "{fresh}");
    assert!(!fresh.to_string().contains("staff"), "{fresh}");
    assert!(replacement.versions(APP).is_empty());
    assert_eq!(
        replacement
            .get(&secrets::collection(APP))
            .expect_status(200)
            .json(),
        json!({"secrets":[]})
    );
    assert!(admin::usage_rows(&vm, APP).is_empty());
    assert!(OwnDatabase::find(vm.platform(), APP).is_none());
}

#[test]
fn application_private_files_restore_then_expire_and_replacement_starts_empty() {
    check_private_namespaces(Namespace::Current);
}

#[test]
fn upgrading_keeps_legacy_application_files_until_expiry_then_deletes_them() {
    check_private_namespaces(Namespace::Legacy);
}

#[derive(Clone, Copy)]
enum Namespace {
    Current,
    Legacy,
}

fn stored_private_namespace(root: &std::path::Path, text: &str) -> std::path::PathBuf {
    let needle = format!("/docs/file ({} bytes)", text.len());
    let stored = tree(root);
    let matching: Vec<&String> = stored
        .iter()
        .filter(|line| line.ends_with(&needle))
        .collect();
    assert_eq!(
        matching.len(),
        1,
        "expected one private file of {text:?} bytes in {stored:?}"
    );
    root.join(matching[0].strip_suffix(&needle).unwrap())
}

fn check_private_namespaces(namespace: Namespace) {
    let mut storage = Storage::start();
    let version = sdk::version_body_of(&sdk::built("private-files"));
    let owner = storage.vm.api_as(&alice());
    owner.create_application(APP).expect_status(201);
    owner.share_with_everyone(APP);
    owner.send_version(APP, &version).expect_status(201);
    let sql = platform_sql(&storage.vm);
    if matches!(namespace, Namespace::Legacy) {
        let stopped = kill(storage.vm);
        sql.batch("UPDATE applications SET private_by_id=false WHERE name='board'");
        storage.vm = stopped.start();
    }
    let app_text = "private to board";
    let put = storage
        .vm
        .request(APP, "/application/put")
        .as_user(&bob())
        .method("POST")
        .header("content-type", "application/octet-stream")
        .body(app_text.as_bytes())
        .send();
    assert_eq!(put.expect_status(200).json()["size"], app_text.len());
    let app_namespace = stored_private_namespace(&storage.root(), app_text);
    let legacy = legacy_private_application(&storage.root(), APP);
    if matches!(namespace, Namespace::Legacy) {
        assert_eq!(app_namespace, legacy);
    } else {
        assert_ne!(app_namespace, legacy);
    }
    if matches!(namespace, Namespace::Legacy) {
        let stopped = kill(storage.vm);
        admin::revert_retention_step(&sql);
        storage.vm = stopped.start();
        assert_eq!(
            sql.value("SELECT private_by_id FROM applications WHERE name='board'")
                .as_deref(),
            Some("f")
        );
        assert_eq!(stored_private_namespace(&storage.root(), app_text), legacy);
    }
    let old_user = legacy_private_user(&storage.root(), APP, &bob().id).join("docs/file");
    std::fs::create_dir_all(old_user.parent().unwrap()).unwrap();
    std::fs::write(&old_user, b"old-user-file").unwrap();
    storage.register(MARKETING);
    storage.grant(MARKETING, FILE_WRITERS, "write");
    let writer = alice().in_groups(&[FILE_WRITERS]);
    let shared_put = storage
        .vm
        .request(APP, "/shared/put?key=shared.txt")
        .as_user(&writer)
        .method("POST")
        .header("content-type", "application/octet-stream")
        .body(b"shared-data")
        .send();
    assert_eq!(shared_put.expect_status(200).json()["size"], 11);
    let shared = storage.dir(MARKETING).join("shared.txt");

    let owner = storage.vm.api_as(&alice());
    delete(&owner, APP);
    assert!(
        app_namespace.exists(),
        "deletion before expiry removed private files"
    );
    restore(&storage.vm, APP);
    let answer = storage.vm.get_as(&bob(), APP, "/application/serve");
    assert_eq!(answer.expect_status(200).body(), app_text.as_bytes());
    assert_eq!(std::fs::read(&old_user).unwrap(), b"old-user-file");

    delete(&owner, APP);
    admin::expire(&platform_sql(&storage.vm), APP);
    wait::until(
        "the expired Application's name is released",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            (sql.value("SELECT 1 WHERE NOT EXISTS (SELECT FROM applications WHERE name='board')")
                .is_some()
                && !app_namespace.exists())
            .then_some(())
        },
    );
    assert!(
        !app_namespace.exists(),
        "expiry kept the Application's private files"
    );
    assert!(!legacy.exists(), "expiry kept the legacy private namespace");
    assert_eq!(
        std::fs::read(&old_user).unwrap(),
        b"old-user-file",
        "expiry erased or changed old User-scoped files"
    );
    assert_eq!(std::fs::read(&shared).unwrap(), b"shared-data");

    let new = storage.vm.api_as(&carol());
    new.create_application(APP).expect_status(201);
    new.share_with_everyone(APP);
    new.send_version(APP, &version).expect_status(201);
    storage
        .vm
        .get_as(&bob(), APP, "/application/serve")
        .expect_status(404);
    storage
        .vm
        .get_as(&bob(), APP, "/user/serve")
        .expect_status(404);
    let replacement = "replacement file";
    let put = storage
        .vm
        .request(APP, "/application/put")
        .as_user(&bob())
        .method("POST")
        .header("content-type", "application/octet-stream")
        .body(replacement.as_bytes())
        .send();
    assert_eq!(put.expect_status(200).json()["size"], replacement.len());
    assert_eq!(
        storage
            .vm
            .get_as(&bob(), APP, "/application/serve")
            .expect_status(200)
            .body(),
        replacement.as_bytes()
    );
    let replacement_namespace = stored_private_namespace(&storage.root(), replacement);
    assert_ne!(
        replacement_namespace, app_namespace,
        "the replacement reused the old private namespace"
    );
    assert_eq!(std::fs::read(&old_user).unwrap(), b"old-user-file");
    assert_eq!(std::fs::read(&shared).unwrap(), b"shared-data");
    let shared_read = storage
        .vm
        .request(APP, "/shared/serve?key=shared.txt")
        .as_user(&writer)
        .send();
    assert_eq!(shared_read.expect_status(200).body(), b"shared-data");
}

#[test]
fn recurring_work_stops_and_cannot_replay_on_restore_or_follow_the_name() {
    const NAME: &str = "dispatch";
    const JOBS: &str = "/v1/applications/dispatch/jobs";
    let project = checked_project(NAME);
    project
        .write("manifest.ts", include_str!("../fixtures/jobs/manifest.ts"))
        .write("src/index.ts", include_str!("../fixtures/jobs/index.ts"))
        .write(
            "migrations/0000_attempts.sql",
            include_str!("../fixtures/jobs/attempts.sql"),
        );
    let built = sdk::build(&project.dir).unwrap();
    let vm = admin::start();
    let db = sdk::install(&vm, &built);
    let api = vm.api_as(&bob());
    let schedule = api
        .post(JOBS, &json!({"name":"digest","every_seconds":1}))
        .expect_status(201)
        .json();
    let observed = || db.column("SELECT seq FROM attempts ORDER BY seq");
    wait::until(
        "first scheduled write",
        Duration::from_secs(20),
        Duration::from_millis(80),
        || (!observed().is_empty()).then_some(()),
    );
    let owner = vm.api_as(&installer());
    delete(&owner, NAME);
    let before = observed();
    assert_api_error(&api.get(JOBS), 404, "not-found");
    wait::rounds(6, Duration::from_millis(250), |_| {
        assert_eq!(observed(), before)
    });
    restore(&vm, NAME);
    let jobs = api.get(JOBS).expect_status(200).json();
    for job in jobs["jobs"].as_array().unwrap() {
        if job["id"] == schedule["id"] {
            assert_eq!(job["state"], "cancelled");
        }
    }
    wait::rounds(7, Duration::from_millis(250), |_| {
        assert_eq!(observed(), before)
    });
    delete(&owner, NAME);
    let vm = restart_after_expiry(vm, NAME);
    replace(&vm, NAME);
    let new = vm.api_as(&carol());
    new.share_with_everyone(NAME);
    new.send_version(NAME, &sdk::version_body_of(&built))
        .expect_status(201);
    assert_eq!(
        vm.api_as(&bob()).get(JOBS).expect_status(200).json()["jobs"],
        json!([])
    );
}

#[test]
fn a_job_row_changed_by_a_concurrent_update_keeps_release_claimed_until_retried() {
    let vm = admin::start();
    let owner = vm.api_as(&alice());
    owner.create_application(APP).expect_status(201);
    admin::delete(&owner, APP);
    let sql = platform_sql(&vm);
    sql.batch(
        "INSERT INTO jobs (id, application, user_id, name, state, reason, next_at, retry, revision,
                           stand_in_groups, application_id)
         VALUES ('fixture-held-job', 'board', 'alice', 'digest', 'blocked', 'fixture',
                 now() + interval '1 day', false, 0, ARRAY['staff'], NULL);
         CREATE SEQUENCE fixture_job_delete_attempts;
         CREATE FUNCTION fixture_pause_job_delete() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           PERFORM nextval('fixture_job_delete_attempts');
           RAISE EXCEPTION 'fixture: job delete retry paused';
         END $$;
         CREATE TRIGGER fixture_pause_job_delete BEFORE DELETE ON jobs
           FOR EACH ROW WHEN (OLD.id = 'fixture-held-job')
           EXECUTE FUNCTION fixture_pause_job_delete();
         CREATE TABLE fixture_application_deletes (id bigint NOT NULL, job_left boolean NOT NULL);
         CREATE FUNCTION fixture_record_application_delete() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           INSERT INTO fixture_application_deletes
             VALUES (OLD.id, EXISTS (SELECT 1 FROM jobs WHERE id = 'fixture-held-job'));
           RETURN OLD;
         END $$;
         CREATE TRIGGER fixture_record_application_delete BEFORE DELETE ON applications
           FOR EACH ROW WHEN (OLD.name = 'board')
           EXECUTE FUNCTION fixture_record_application_delete()",
    );
    let holder = Sql::connect(vm.platform().url()).unwrap();
    let holder_pid = holder.value("SELECT pg_backend_pid()").unwrap();
    holder.batch("BEGIN");
    let updated = holder.batch(
        "UPDATE jobs SET revision = revision + 1 WHERE id = 'fixture-held-job' RETURNING revision",
    );
    assert_eq!(updated.len(), 1, "the held job row was not updated");
    admin::set_expiry_in_past(&sql, APP, 1);
    wait::until(
        "cleanup's job DELETE waiting on the held row",
        Duration::from_secs(15),
        Duration::from_millis(20),
        || {
            sql.value(&format!(
                "SELECT 1 FROM pg_stat_activity
                  WHERE datname=current_database()
                    AND pid NOT IN (pg_backend_pid(), {holder_pid})
                    AND {holder_pid} = ANY(pg_blocking_pids(pid))"
            ))
            .is_some()
            .then_some(())
        },
    );
    holder.batch("COMMIT");
    drop(holder);
    wait::until(
        "the skipped job row is retried by cleanup",
        Duration::from_secs(15),
        Duration::from_millis(20),
        || {
            let app = sql.value("SELECT 1 FROM applications WHERE name='board'");
            let job = sql.value("SELECT 1 FROM jobs WHERE id='fixture-held-job'");
            if app.is_none() && job.is_some() {
                panic!("the name was released while the expired Application's job row remained");
            }
            sql.value("SELECT 1 FROM fixture_job_delete_attempts WHERE is_called")
                .map(|_| ())
        },
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM applications WHERE name='board' AND retiring")
            .as_deref(),
        Some("1"),
        "the first cleanup turn did not keep the Application claimed"
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM jobs WHERE id='fixture-held-job'")
            .as_deref(),
        Some("1")
    );
    assert_eq!(
        vm.api_as(&carol()).create_application(APP).status,
        409,
        "the name was released while the job row remained"
    );
    assert!(
        sql.value("SELECT 1 FROM fixture_application_deletes WHERE job_left")
            .is_none(),
        "the applications row delete was attempted while the job row remained"
    );
    sql.batch("DROP TRIGGER fixture_pause_job_delete ON jobs");
    wait::until(
        "cleanup deletes the job and releases the name",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            (sql.value("SELECT 1 FROM applications WHERE name='board'")
                .is_none()
                && sql
                    .value("SELECT 1 FROM jobs WHERE id='fixture-held-job'")
                    .is_none())
            .then_some(())
        },
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM fixture_application_deletes")
            .as_deref(),
        Some("1")
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM fixture_application_deletes WHERE job_left")
            .as_deref(),
        Some("0"),
        "the applications row was deleted while the job row remained"
    );
}

#[test]
fn a_remaining_static_row_keeps_release_claimed_until_cleanup_can_delete_it() {
    let vm = admin::start();
    let owner = vm.api_as(&alice());
    owner.create_application(APP).expect_status(201);
    let sql = platform_sql(&vm);
    let digest = "d".repeat(64);
    sql.batch(&format!(
        "INSERT INTO static_files (application_name, sha256, size, sent_by)
           VALUES ('board', {digest}, 1, 'alice');
         CREATE FUNCTION fixture_skip_static_delete() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN RETURN NULL; END $$;
         CREATE TRIGGER fixture_skip_static_delete BEFORE DELETE ON static_files
           FOR EACH ROW WHEN (OLD.application_name = 'board')
           EXECUTE FUNCTION fixture_skip_static_delete()",
        digest = literal(&digest)
    ));
    admin::delete(&owner, APP);
    admin::set_expiry_in_past(&sql, APP, 1);
    wait::until(
        "the expired Application claimed while its static delete is skipped",
        Duration::from_secs(10),
        Duration::from_millis(50),
        || {
            if sql
                .value("SELECT 1 FROM applications WHERE name='board' AND retiring")
                .is_some()
            {
                return Some(());
            }
            if sql
                .value("SELECT 1 FROM applications WHERE name='board'")
                .is_none()
                && sql
                    .value("SELECT 1 FROM static_files WHERE application_name='board'")
                    .is_some()
            {
                panic!("cleanup released the Application while its static row remained");
            }
            None
        },
    );
    let carol_api = vm.api_as(&carol());
    wait::rounds(6, Duration::from_millis(250), |_| {
        assert!(
            sql.value("SELECT 1 FROM applications WHERE name='board' AND retiring")
                .is_some(),
            "cleanup released the Application while a static row remained"
        );
        assert_eq!(carol_api.create_application(APP).status, 409);
        assert_eq!(
            sql.value("SELECT count(*) FROM static_files WHERE application_name='board'")
                .as_deref(),
            Some("1")
        );
    });
    sql.batch("DROP TRIGGER fixture_skip_static_delete ON static_files");
    wait::until(
        "name released after the static row can be deleted",
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            (sql.value("SELECT 1 FROM applications WHERE name='board'")
                .is_none()
                && sql
                    .value("SELECT 1 FROM static_files WHERE application_name='board'")
                    .is_none())
            .then_some(())
        },
    );
}
