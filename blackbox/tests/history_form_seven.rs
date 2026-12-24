//! Form 7 startup upgrade from a real form 6 database, cross-form retry after
//! failed publication, and the `VM003` cast guard at the capture points
//! (CONTRACT.md, "The platform's part of an own database is out of a
//! migration's reach" and "The capture itself").

use std::time::Duration;

use serde_json::{Value, json};

use blackbox::changed_outside::{assert_capture_check_entry, capture_checks, stop};
use blackbox::history::{
    APP, history, outbox_count, platform_sql, row_json, send_later, table_rows,
};
use blackbox::history_earlier::{
    CURRENT_FORM, FORM_FOUR, FORM_SIX, assert_form, binary_of, duplicate_ids, with_programs,
};
use blackbox::history_reading::{public, read_ok, write};
use blackbox::out_of_reach::{ON_UPDATE, assert_answer, capture_triggers, failed, refused, start};
use blackbox::own_database::{
    Migration, Own, OwnDatabase, assert_did_not_run, ident, literal, own_execute,
};
use blackbox::people::alice;
use blackbox::vm::{Vm, VmOptions};

enum Drift {
    Clean,
    BeforePublication,
    AfterFailedPublication,
}

fn changed_columns(row: &Value) -> Vec<String> {
    let mut columns: Vec<String> = row["changed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    columns.sort_unstable();
    columns
}

fn keyed_by<'a>(rows: &'a [Value], request: &str) -> &'a Value {
    rows.iter()
        .find(|row| row["request"] == request)
        .unwrap_or_else(|| panic!("no history row for request {request:?} in {rows:?}"))
}

// ---------------------------------------------------------------------------
// Form 6 -> form 7 startup upgrade.
// ---------------------------------------------------------------------------

#[test]
fn form_six_database_from_real_older_program_is_brought_to_form_seven_preserving_history_and_included_payloads()
 {
    let test = "form_six_database_from_real_older_program_is_brought_to_form_seven_preserving_history_and_included_payloads";
    with_programs(test, &FORM_SIX, |programs| {
        let earlier = Own::start();
        let db = earlier.install(
            APP,
            &[Migration::new(
                "0000_included_items",
                &[
                    "CREATE TABLE items (id int NOT NULL, v int NOT NULL, note text, PRIMARY KEY (id) INCLUDE (v));",
                    "CREATE TABLE plain (id int PRIMARY KEY, label text);",
                ],
            )],
        );
        earlier.api().share_with_everyone(APP);
        assert_form(&db, 6);
        let insert = write(
            &earlier,
            APP,
            &alice(),
            "user",
            "INSERT INTO items (id, v, note) VALUES (1, 10, 'one'), (2, 20, 'two')",
        );
        let update = write(
            &earlier,
            APP,
            &alice(),
            "application",
            "UPDATE items SET v = 11, note = 'one plus' WHERE id = 1",
        );
        let delete = write(
            &earlier,
            APP,
            &alice(),
            "user",
            "DELETE FROM items WHERE id = 2",
        );
        write(
            &earlier,
            APP,
            &alice(),
            "user",
            "INSERT INTO plain (id, label) VALUES (5, 'five')",
        );
        let rows_before = table_rows(&db, "items");
        let plain_before = table_rows(&db, "plain");
        let before = history(&db);
        assert_eq!(before.len(), 5, "fixture history: {}", before.len());
        let old_update = keyed_by(&before, &update);
        assert_eq!(old_update["key"], json!({"id": 1}));
        assert_eq!(old_update["old"], json!({"id": 1, "v": 10, "note": "one"}));
        assert_eq!(
            old_update["new"],
            json!({"id": 1, "v": 11, "note": "one plus"})
        );
        assert_eq!(changed_columns(old_update), ["note", "v"]);
        for row in before
            .iter()
            .filter(|row| row["table_name"] == "items" && row["kind"] != "structure")
        {
            let key = row["key"].as_object().expect("an item key object");
            assert_eq!(key.keys().cloned().collect::<Vec<_>>(), ["id"]);
        }
        assert_eq!(keyed_by(&before, &insert)["key"], json!({"id": 1}));
        assert_eq!(keyed_by(&before, &delete)["key"], json!({"id": 2}));
        let max_before = before
            .iter()
            .filter_map(|row| row["id"].as_i64())
            .max()
            .unwrap_or_default();
        let stopped = stop(earlier);

        programs.use_current();
        let current = stopped.start();
        assert_form(&db, CURRENT_FORM);
        assert_eq!(
            table_rows(&db, "items"),
            rows_before,
            "form 6 -> form 7 must preserve the INCLUDE-keyed rows exactly"
        );
        assert_eq!(table_rows(&db, "plain"), plain_before);
        let after_start = history(&db);
        assert_eq!(
            after_start, before,
            "the form 6 -> form 7 upgrade must preserve every earlier change once, unchanged, without re-recording rows"
        );
        assert_eq!(duplicate_ids(&after_start), Vec::<i64>::new());
        assert_eq!(outbox_count(&db), 0);

        let insert_after = write(
            &current,
            APP,
            &alice(),
            "application",
            "INSERT INTO items (id, v, note) VALUES (3, 30, 'three')",
        );
        let update_after = write(
            &current,
            APP,
            &alice(),
            "user",
            "UPDATE items SET v = 12 WHERE id = 1",
        );
        let delete_after = write(
            &current,
            APP,
            &alice(),
            "user",
            "DELETE FROM items WHERE id = 3",
        );
        let after = history(&db);
        assert_eq!(&after[..before.len()], &before[..]);
        let later: Vec<&Value> = after.iter().skip(before.len()).collect();
        assert_eq!(later.len(), 3, "three new writes after the form upgrade");
        assert!(
            later
                .iter()
                .all(|row| row["id"].as_i64().unwrap_or(0) > max_before),
            "new changes must have ids greater than earlier ones"
        );
        let new_insert = keyed_by(&after, &insert_after);
        assert_eq!(new_insert["key"], json!({"id": 3}));
        assert_eq!(
            new_insert["new"],
            json!({"id": 3, "v": 30, "note": "three"})
        );
        let new_update = keyed_by(&after, &update_after);
        assert_eq!(new_update["key"], json!({"id": 1}));
        assert_eq!(
            new_update["old"],
            json!({"id": 1, "v": 11, "note": "one plus"})
        );
        assert_eq!(
            new_update["new"],
            json!({"id": 1, "v": 12, "note": "one plus"})
        );
        assert_eq!(changed_columns(new_update), ["v"]);
        let new_delete = keyed_by(&after, &delete_after);
        assert_eq!(new_delete["key"], json!({"id": 3}));
        assert_eq!(
            new_delete["old"],
            json!({"id": 3, "v": 30, "note": "three"})
        );

        let (_, found, _) = read_ok(
            &current,
            APP,
            &alice(),
            &public("user", "items", &json!({"key": {"id": 1}, "limit": 1000})),
        );
        let found_requests: Vec<&str> = found
            .iter()
            .filter_map(|row| row["request"].as_str())
            .collect();
        assert!(
            found_requests.contains(&insert.as_str())
                && found_requests.contains(&update.as_str())
                && found_requests.contains(&update_after.as_str()),
            "keyed read by {{id:1}} after form upgrade must answer old and new changes: {found:?}"
        );
        let (_, by_payload, _) = read_ok(
            &current,
            APP,
            &alice(),
            &public(
                "user",
                "items",
                &json!({"key": {"id": 1, "v": 11}, "limit": 1000}),
            ),
        );
        assert!(
            by_payload.is_empty(),
            "the INCLUDE payload must not be accepted as a key: {by_payload:?}"
        );

        let triggers = capture_triggers(&db);
        drop(current);
        let restarted = stopped.start();
        assert_form(&db, CURRENT_FORM);
        assert_eq!(history(&db), after);
        assert_eq!(capture_triggers(&db), triggers);
        drop(restarted);
    });
}

// ---------------------------------------------------------------------------
// A form 6 upgrade commits in the own database but platform publication fails;
// the form 7 program retries at startup and handles drift exactly once.
// ---------------------------------------------------------------------------

fn form_six_retry(drift: Drift, programs: &blackbox::history_earlier::Programs) {
    programs.use_earlier();
    let earlier = Own::start();
    let db = earlier.install(
        APP,
        &[Migration::new(
            "0000_items",
            &["CREATE TABLE items (id int PRIMARY KEY, v int);"],
        )],
    );
    earlier.api().share_with_everyone(APP);
    assert_form(&db, 4);
    write(
        &earlier,
        APP,
        &alice(),
        "user",
        "INSERT INTO items (id, v) VALUES (1, 10)",
    );
    let before = history(&db);
    assert_eq!(before.len(), 1);
    if matches!(drift, Drift::BeforePublication) {
        db.rows("ALTER TABLE items ADD COLUMN extra int DEFAULT 7");
    }
    let options = VmOptions::new().platform(earlier.vm.platform());
    let stopped = stop(earlier);
    let admin = platform_sql(&db);
    admin.batch(
        "CREATE SEQUENCE public.middle_form_attempt;
         CREATE FUNCTION public.reject_middle_form() RETURNS trigger LANGUAGE plpgsql SECURITY DEFINER AS $$
         BEGIN
           PERFORM nextval('public.middle_form_attempt');
           RAISE EXCEPTION 'test rejects form 6 publication';
         END $$;
         CREATE TRIGGER reject_middle_form BEFORE UPDATE OF form ON own_databases
         FOR EACH ROW WHEN (OLD.form = 4 AND NEW.form = 6)
         EXECUTE FUNCTION public.reject_middle_form()",
    );
    programs.use_intermediate(&FORM_SIX);
    drop(Vm::try_start(&options, Duration::from_secs(45)));
    assert_eq!(
        admin
            .value("SELECT is_called FROM public.middle_form_attempt")
            .as_deref(),
        Some("t"),
        "the form 6 program must reach platform publication after committing its own-database upgrade"
    );
    assert_form(&db, 4);
    assert!(
        capture_triggers(&db)
            .iter()
            .any(|trigger| trigger.table == "items" && trigger.tgtype == (ON_UPDATE | 1)),
        "the form 6 upgrade must have committed the row capture in the own database"
    );
    assert_eq!(
        history(&db),
        before,
        "failed platform publication must preserve earlier history"
    );
    assert_eq!(
        admin
            .value(&format!(
                "SELECT count(*)::text FROM operation_log WHERE operation = 'capture-check' AND application = {}",
                literal(&db.application)
            ))
            .as_deref(),
        Some("0"),
        "failed platform publication must not record a capture-check entry"
    );
    if matches!(drift, Drift::AfterFailedPublication) {
        db.rows("ALTER TABLE items ADD COLUMN extra int DEFAULT 7");
    }
    admin.batch(
        "DROP TRIGGER reject_middle_form ON own_databases;
         DROP FUNCTION public.reject_middle_form();
         DROP SEQUENCE public.middle_form_attempt",
    );

    programs.use_current();
    let current = stopped.start();
    assert_form(&db, CURRENT_FORM);
    let expects_drift = !matches!(drift, Drift::Clean);
    let expected_row = if expects_drift {
        json!({"id": 1, "v": 10, "extra": 7})
    } else {
        json!({"id": 1, "v": 10})
    };
    assert_eq!(
        row_json(&db, "items", "id = 1"),
        expected_row,
        "the data, including any outside column, must be preserved by the form 7 retry"
    );
    assert_eq!(
        history(&db),
        before,
        "the form 7 retry must preserve earlier history"
    );
    let checks = capture_checks(&current, APP);
    let reports = outside_reports(&current, APP);
    let expected = if expects_drift { 1 } else { 0 };
    assert_eq!(
        checks.len(),
        expected,
        "expected {expected} capture-check entries after the form 7 retry, got {checks:?}"
    );
    assert_eq!(
        reports.len(),
        expected,
        "expected {expected} capture-changed-outside records after the form 7 retry, got {reports:?}"
    );
    if expects_drift {
        assert_capture_check_entry(&checks[0], APP);
        assert_eq!(reports[0]["tables"], json!(["public.items"]));
        assert_eq!(reports[0]["uncaptured"], json!([]));
    }
    let installed = capture_triggers(&db);
    write(
        &current,
        APP,
        &alice(),
        "user",
        "INSERT INTO items (id, v) VALUES (2, 20)",
    );
    let after = history(&db);
    assert_eq!(after.len(), before.len() + 1);
    assert_eq!(&after[..before.len()], &before[..]);
    assert_eq!(after.last().unwrap()["key"], json!({"id": 2}));
    let expected_new = if expects_drift {
        json!({"id": 2, "v": 20, "extra": 7})
    } else {
        json!({"id": 2, "v": 20})
    };
    assert_eq!(after.last().unwrap()["new"], expected_new);
    assert_eq!(capture_checks(&current, APP).len(), expected);
    drop(current);

    let restarted = stopped.start();
    assert_form(&db, CURRENT_FORM);
    assert_eq!(capture_triggers(&db), installed);
    assert_eq!(history(&db), after);
    assert_eq!(
        capture_checks(&restarted, APP).len(),
        expected,
        "a second start must not report the same drift again"
    );
    assert!(
        outside_reports(&restarted, APP).is_empty(),
        "a second start must not report a new outside change"
    );
    drop(restarted);
}

fn outside_reports(own: &Own, application: &str) -> Vec<Value> {
    own.vm
        .records()
        .into_iter()
        .filter(|record| {
            record["event"] == "capture-changed-outside" && record["application"] == application
        })
        .collect()
}

#[test]
fn form_six_committed_without_publication_retries_without_false_drift() {
    let test = "form_six_committed_without_publication_retries_without_false_drift";
    binary_of(&FORM_SIX);
    with_programs(test, &FORM_FOUR, |programs| {
        form_six_retry(Drift::Clean, programs);
    });
}

#[test]
fn form_six_committed_without_publication_retries_with_drift_before_publication() {
    let test = "form_six_committed_without_publication_retries_with_drift_before_publication";
    binary_of(&FORM_SIX);
    with_programs(test, &FORM_FOUR, |programs| {
        form_six_retry(Drift::BeforePublication, programs);
    });
}

#[test]
fn form_six_committed_without_publication_retries_with_drift_after_failed_publication() {
    let test = "form_six_committed_without_publication_retries_with_drift_after_failed_publication";
    binary_of(&FORM_SIX);
    with_programs(test, &FORM_FOUR, |programs| {
        form_six_retry(Drift::AfterFailedPublication, programs);
    });
}

// ---------------------------------------------------------------------------
// VM003 guard correctness, recovery, and allowed/refused cast coexistence.
// ---------------------------------------------------------------------------

fn guard_migrations() -> Vec<Migration> {
    vec![Migration::new(
        "0000_guard",
        &[
            r#"CREATE TYPE "mood_ok" AS ENUM ('ok', 'sad');"#,
            r#"CREATE TYPE "mood_bad" AS ENUM ('ok', 'sad');"#,
            r#"CREATE TABLE "items" (
                "id" integer PRIMARY KEY NOT NULL,
                "label" text NOT NULL,
                "n" integer NOT NULL
            );"#,
            r#"CREATE TABLE "parts" (
                "id" integer NOT NULL,
                "v" integer NOT NULL,
                PRIMARY KEY ("id") INCLUDE ("v")
            ) PARTITION BY RANGE ("id");"#,
            r#"CREATE TABLE "parts_low" PARTITION OF "parts" FOR VALUES FROM (0) TO (10);"#,
            r#"CREATE TABLE "parts_high" PARTITION OF "parts" FOR VALUES FROM (10) TO (100);"#,
        ],
    )]
}

fn guard_fixture() -> (Own, OwnDatabase, Vec<Migration>) {
    let own = start();
    let sent = guard_migrations();
    let db = own.install(APP, &sent);
    write(
        &own,
        APP,
        &alice(),
        "user",
        "INSERT INTO items (id, label, n) VALUES (1, 'one', 10), (2, 'two', 20)",
    );
    write(
        &own,
        APP,
        &alice(),
        "application",
        "INSERT INTO parts (id, v) VALUES (5, 50), (20, 200)",
    );
    (own, db, sent)
}

fn as_owner(db: &OwnDatabase, sql: &str) {
    let session = db.superuser();
    session.batch(&format!("SET ROLE {}", ident(&db.owner)));
    session.batch(sql);
}

fn create_permitted_json_casts(db: &OwnDatabase) {
    as_owner(
        db,
        r#"CREATE CAST (public."mood_ok" AS json) WITH FUNCTION pg_catalog.to_json(anyelement);
           CREATE CAST (public."mood_ok" AS jsonb) WITH FUNCTION pg_catalog.to_jsonb(anyelement);"#,
    );
}

fn create_refused_json_cast(db: &OwnDatabase) {
    as_owner(
        db,
        r#"CREATE OR REPLACE FUNCTION public."mood_bad_json"(m public."mood_bad") RETURNS json LANGUAGE sql AS $f$
               SELECT pg_catalog.to_json(m::text)
           $f$;
           CREATE CAST (public."mood_bad" AS json) WITH FUNCTION public."mood_bad_json"(public."mood_bad");"#,
    );
}

fn drop_refused_json_cast(db: &OwnDatabase) {
    db.superuser()
        .batch(r#"DROP CAST (public."mood_bad" AS json)"#);
}

fn guard_rows(db: &OwnDatabase) -> String {
    format!(
        "items={:?}\nparts={:?}\n",
        table_rows(db, "items"),
        table_rows(db, "parts")
    )
}

fn assert_vm003(own: &Own, actor: &str, sql: &str) {
    let context = format!("{actor}: {sql}");
    let (_, answer) = own.one(&alice(), APP, &own_execute(actor, sql));
    let code = assert_did_not_run(&answer, &context);
    assert_eq!(
        answer["error"]["kind"], "database",
        "{context}: expected a database error, got {answer}"
    );
    assert_eq!(
        code.as_deref(),
        Some("VM003"),
        "{context}: expected SQLSTATE VM003, got {answer}"
    );
}

fn permitted_cast_count(db: &OwnDatabase) -> String {
    db.superuser()
        .value(
            "SELECT count(*)::text FROM pg_cast c
               JOIN pg_type s ON s.oid = c.castsource
              WHERE s.typname = 'mood_ok'
                AND c.casttarget IN ('json'::regtype, 'jsonb'::regtype)",
        )
        .unwrap_or_default()
}

#[test]
fn refused_json_cast_refuses_capture_points_without_side_effects_and_recovers() {
    let (own, db, mut sent) = guard_fixture();
    let rows_before = guard_rows(&db);
    let history_before = history(&db);
    assert_eq!(history_before.len(), 4);
    create_refused_json_cast(&db);
    for (actor, sql) in [
        (
            "user",
            "INSERT INTO items (id, label, n) VALUES (3, 'three', 30)",
        ),
        ("application", "UPDATE items SET n = 11 WHERE id = 1"),
        ("user", "UPDATE items SET n = n WHERE id = 1"),
        ("application", "DELETE FROM items WHERE id = 2"),
        ("user", "UPDATE parts SET id = 50 WHERE id = 5"),
    ] {
        assert_vm003(&own, actor, sql);
    }
    assert_eq!(
        guard_rows(&db),
        rows_before,
        "refused writes must leave rows unchanged"
    );
    assert_eq!(
        history(&db),
        history_before,
        "refused writes must leave no Change history"
    );
    assert_eq!(outbox_count(&db), 0);

    let migration = "0001_migration_change";
    let response = send_later(
        &own,
        &mut sent,
        &[Migration::new(
            migration,
            &["UPDATE items SET label = 'changed by migration' WHERE id = 1;"],
        )],
    );
    assert_answer(&response, const { &[failed("VM003")] }, migration, None);
    assert_eq!(guard_rows(&db), rows_before);
    assert_eq!(history(&db), history_before);
    assert_eq!(own.version_numbers(APP), [1]);

    let migration = "0002_rewrite";
    let response = send_later(
        &own,
        &mut sent,
        &[Migration::new(
            migration,
            &["ALTER TABLE items ALTER COLUMN n TYPE bigint USING n + 100;"],
        )],
    );
    assert_answer(
        &response,
        const { &[refused("json-cast")] },
        migration,
        None,
    );
    assert_eq!(guard_rows(&db), rows_before);
    assert_eq!(history(&db), history_before);
    assert_eq!(own.version_numbers(APP), [1]);

    let migration = "0003_attach";
    let response = send_later(
        &own,
        &mut sent,
        &[Migration::new(
            migration,
            &[
                "CREATE TABLE incoming (LIKE parts);",
                "INSERT INTO incoming VALUES (150, 15);",
                "ALTER TABLE parts ATTACH PARTITION incoming FOR VALUES FROM (100) TO (200);",
            ],
        )],
    );
    // Reading rows for a rewrite/attach capture with the refused cast present
    // may be refused as `json-cast`; a capture that runs fails `VM003`.
    assert_answer(
        &response,
        const { &[failed("VM003"), refused("json-cast")] },
        migration,
        None,
    );
    assert_eq!(guard_rows(&db), rows_before);
    assert_eq!(history(&db), history_before);
    assert_eq!(db.column("SELECT to_regclass('public.incoming')"), ["NULL"]);
    assert_eq!(own.version_numbers(APP), [1]);

    // A permitted cast added beside the refused one must not hide it.
    create_permitted_json_casts(&db);
    assert_eq!(permitted_cast_count(&db), "2");
    assert_vm003(
        &own,
        "user",
        "INSERT INTO items (id, label, n) VALUES (4, 'four', 40)",
    );
    assert_eq!(guard_rows(&db), rows_before);
    assert_eq!(history(&db), history_before);

    drop_refused_json_cast(&db);
    let insert = write(
        &own,
        APP,
        &alice(),
        "user",
        "INSERT INTO items (id, label, n) VALUES (3, 'three', 30)",
    );
    let update = write(
        &own,
        APP,
        &alice(),
        "application",
        "UPDATE items SET n = 11 WHERE id = 1",
    );
    let delete = write(
        &own,
        APP,
        &alice(),
        "user",
        "DELETE FROM items WHERE id = 2",
    );
    let move_request = write(
        &own,
        APP,
        &alice(),
        "user",
        "UPDATE parts SET id = 50 WHERE id = 5",
    );
    let after = history(&db);
    assert_eq!(after.len(), history_before.len() + 4);
    assert_eq!(&after[..history_before.len()], &history_before[..]);
    assert_eq!(keyed_by(&after, &insert)["kind"], "insert");
    assert_eq!(changed_columns(keyed_by(&after, &update)), ["n"]);
    assert_eq!(keyed_by(&after, &delete)["kind"], "delete");
    let moved = keyed_by(&after, &move_request);
    assert_eq!(moved["kind"], "update");
    assert_eq!(moved["key"], json!({"id": 5}));
    assert_eq!(moved["old"], json!({"id": 5, "v": 50}));
    assert_eq!(moved["new"], json!({"id": 50, "v": 50}));

    let migration = "0004_after_drop";
    let response = send_later(
        &own,
        &mut sent,
        &[Migration::new(
            migration,
            &["UPDATE items SET label = 'after drop' WHERE id = 1;"],
        )],
    );
    assert_eq!(response.status, 201, "{}", response.describe());
    let final_rows = history(&db);
    assert_eq!(final_rows.len(), after.len() + 1);
    assert_eq!(final_rows.last().unwrap()["actor"], "migration");
    assert_eq!(final_rows.last().unwrap()["migration"], migration);
}

#[test]
fn permitted_json_cast_does_not_refuse_capture_points() {
    let (own, db, mut sent) = guard_fixture();
    create_permitted_json_casts(&db);
    assert_eq!(permitted_cast_count(&db), "2");
    let insert = write(
        &own,
        APP,
        &alice(),
        "user",
        "INSERT INTO items (id, label, n) VALUES (3, 'three', 30)",
    );
    let update = write(
        &own,
        APP,
        &alice(),
        "application",
        "UPDATE items SET n = 11 WHERE id = 1",
    );
    let delete = write(
        &own,
        APP,
        &alice(),
        "user",
        "DELETE FROM items WHERE id = 2",
    );
    let move_request = write(
        &own,
        APP,
        &alice(),
        "user",
        "UPDATE parts SET id = 50 WHERE id = 5",
    );
    let rows = history(&db);
    assert_eq!(rows.len(), 8);
    assert_eq!(keyed_by(&rows, &insert)["kind"], "insert");
    assert_eq!(changed_columns(keyed_by(&rows, &update)), ["n"]);
    assert_eq!(keyed_by(&rows, &delete)["kind"], "delete");
    assert_eq!(keyed_by(&rows, &move_request)["key"], json!({"id": 5}));

    let migration = "0001_update";
    let response = send_later(
        &own,
        &mut sent,
        &[Migration::new(
            migration,
            &["UPDATE items SET label = 'permitted' WHERE id = 1;"],
        )],
    );
    assert_eq!(response.status, 201, "{}", response.describe());
    let rows = history(&db);
    assert_eq!(rows.len(), 9);
    assert_eq!(rows.last().unwrap()["actor"], "migration");

    let migration = "0002_rewrite";
    let before_rewrite = history(&db).len();
    let response = send_later(
        &own,
        &mut sent,
        &[Migration::new(
            migration,
            &["ALTER TABLE items ALTER COLUMN n TYPE bigint USING n + 10;"],
        )],
    );
    assert_eq!(response.status, 201, "{}", response.describe());
    let rows = history(&db);
    let rewritten = &rows[before_rewrite..];
    let row_updates: Vec<&Value> = rewritten
        .iter()
        .filter(|row| row["kind"] == "update" && row["actor"] == "migration")
        .collect();
    assert_eq!(row_updates.len(), 2, "two rows rewritten: {rewritten:?}");
    for row in &row_updates {
        assert_eq!(row["migration"], migration);
        assert!(
            changed_columns(row).contains(&"n".to_owned()),
            "rewrite changed n: {row}"
        );
    }

    let migration = "0003_attach";
    let before_attach = history(&db).len();
    let response = send_later(
        &own,
        &mut sent,
        &[Migration::new(
            migration,
            &[
                "CREATE TABLE incoming (LIKE parts);",
                "INSERT INTO incoming VALUES (150, 15);",
                "ALTER TABLE parts ATTACH PARTITION incoming FOR VALUES FROM (100) TO (200);",
            ],
        )],
    );
    assert_eq!(response.status, 201, "{}", response.describe());
    let rows = history(&db);
    let attached: Vec<&Value> = rows[before_attach..]
        .iter()
        .filter(|row| row["kind"] == "insert" && row["actor"] == "migration")
        .collect();
    assert_eq!(
        attached.len(),
        1,
        "one attached row: {:?}",
        &rows[before_attach..]
    );
    assert_eq!(attached[0]["migration"], migration);
    assert_eq!(attached[0]["table_name"], "parts");
    assert_eq!(attached[0]["key"], json!({"id": 150}));
    assert_eq!(attached[0]["new"], json!({"id": 150, "v": 15}));
}

#[test]
fn refused_cast_coexisting_with_permitted_cast_still_fails_and_dropping_it_recovers() {
    let (own, db, _sent) = guard_fixture();
    create_permitted_json_casts(&db);
    assert_eq!(permitted_cast_count(&db), "2");
    write(
        &own,
        APP,
        &alice(),
        "user",
        "UPDATE items SET n = 11 WHERE id = 1",
    );
    let permitted_rows = history(&db);
    assert_eq!(permitted_rows.len(), 5);

    create_refused_json_cast(&db);
    let rows_before = guard_rows(&db);
    for (actor, sql) in [
        (
            "user",
            "INSERT INTO items (id, label, n) VALUES (3, 'three', 30)",
        ),
        ("application", "UPDATE items SET n = 12 WHERE id = 1"),
        ("user", "DELETE FROM items WHERE id = 2"),
        ("application", "UPDATE parts SET id = 50 WHERE id = 5"),
    ] {
        assert_vm003(&own, actor, sql);
    }
    assert_eq!(guard_rows(&db), rows_before);
    assert_eq!(history(&db), permitted_rows);

    drop_refused_json_cast(&db);
    assert_eq!(
        permitted_cast_count(&db),
        "2",
        "the permitted casts must remain after dropping only the refused cast"
    );
    let insert = write(
        &own,
        APP,
        &alice(),
        "user",
        "INSERT INTO items (id, label, n) VALUES (3, 'three', 30)",
    );
    let update = write(
        &own,
        APP,
        &alice(),
        "application",
        "UPDATE items SET n = 12 WHERE id = 1",
    );
    let after = history(&db);
    assert_eq!(after.len(), permitted_rows.len() + 2);
    assert_eq!(&after[..permitted_rows.len()], &permitted_rows[..]);
    assert_eq!(keyed_by(&after, &insert)["key"], json!({"id": 3}));
    assert_eq!(keyed_by(&after, &update)["key"], json!({"id": 1}));

    // A previous successful write gives no assurance for the next one.
    create_refused_json_cast(&db);
    let rows_before_again = guard_rows(&db);
    let history_before_again = history(&db);
    assert_vm003(
        &own,
        "user",
        "INSERT INTO items (id, label, n) VALUES (4, 'four', 40)",
    );
    assert_eq!(guard_rows(&db), rows_before_again);
    assert_eq!(history(&db), history_before_again);

    drop_refused_json_cast(&db);
    assert_eq!(permitted_cast_count(&db), "2");
    let last = write(
        &own,
        APP,
        &alice(),
        "user",
        "INSERT INTO items (id, label, n) VALUES (4, 'four', 40)",
    );
    let final_rows = history(&db);
    assert_eq!(final_rows.len(), history_before_again.len() + 1);
    assert_eq!(keyed_by(&final_rows, &last)["key"], json!({"id": 4}));
}
