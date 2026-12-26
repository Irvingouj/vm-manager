//! Form 6 and form 7 startup upgrades to the current form, from real earlier
//! programs, and cross-form retry after failed platform publication
//! (CONTRACT.md, "The platform's part of an own database is out of a
//! migration's reach").

use std::time::Duration;

use serde_json::{Value, json};

use blackbox::changed_outside::{assert_capture_check_entry, capture_checks, stop};
use blackbox::history::{
    APP, changed_columns, history, keyed_by, outbox_count, platform_sql, row_json, send_later,
    table_rows,
};
use blackbox::history_earlier::{
    CURRENT_FORM, FORM_FOUR, FORM_SEVEN, FORM_SIX, Programs, assert_form, binary_of, duplicate_ids,
    with_programs,
};
use blackbox::history_reading::{public, read_ok, write};
use blackbox::history_rewrite::assert_refused;
use blackbox::out_of_reach::{ON_UPDATE, capture_triggers};
use blackbox::own_database::{Migration, Own, literal, own_execute};
use blackbox::people::alice;
use blackbox::vm::{Vm, VmOptions};

enum Drift {
    Clean,
    BeforePublication,
    AfterFailedPublication,
}

// Form 6 -> current form startup upgrade.

#[test]
fn form_six_database_upgrades_to_current_form_with_include_payload() {
    let test = "form_six_database_upgrades_to_current_form_with_include_payload";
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
            "form 6 -> current form must preserve the INCLUDE-keyed rows exactly"
        );
        assert_eq!(table_rows(&db, "plain"), plain_before);
        let after_start = history(&db);
        assert_eq!(
            after_start, before,
            "the form 6 -> current form upgrade must preserve every earlier change once, unchanged, without re-recording rows"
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

// Form 7 -> current form startup upgrade: the strict partition audit is
// enabled, with no persistent touch trigger left outside a migration.

#[test]
fn form_seven_database_upgrades_to_current_form_with_partition_audit() {
    let test = "form_seven_database_upgrades_to_current_form_with_partition_audit";
    with_programs(test, &FORM_SEVEN, |programs| {
        let earlier = Own::start();
        let mut sent = vec![Migration::new(
            "0000_parts",
            &[
                "CREATE TABLE parts (id int PRIMARY KEY, v int) PARTITION BY RANGE (id);",
                "CREATE TABLE low PARTITION OF parts FOR VALUES FROM (0) TO (10);",
                "INSERT INTO parts VALUES (1, 7);",
            ],
        )];
        let db = earlier.install(APP, &sent);
        earlier.api().share_with_everyone(APP);
        assert_form(&db, 7);
        write(
            &earlier,
            APP,
            &alice(),
            "user",
            "INSERT INTO parts VALUES (2, 8)",
        );
        let rows_before = table_rows(&db, "parts");
        let history_before = history(&db);
        assert_eq!(history_before.len(), 1, "fixture history");
        let stopped = stop(earlier);

        programs.use_current();
        let current = stopped.start();
        assert_form(&db, CURRENT_FORM);
        assert_eq!(
            table_rows(&db, "parts"),
            rows_before,
            "form 7 -> current form must preserve the partitioned table's rows exactly"
        );
        let after_start = history(&db);
        assert_eq!(
            after_start, history_before,
            "the upgrade must preserve the earlier change once, unchanged"
        );
        assert_eq!(duplicate_ids(&after_start), Vec::<i64>::new());
        assert_eq!(outbox_count(&db), 0);
        assert!(
            capture_checks(&current, APP).is_empty(),
            "the upgrade must not report a capture-check entry"
        );
        assert!(
            outside_reports(&current, APP).is_empty(),
            "the upgrade must not be reported as an outside change"
        );
        let triggers = capture_triggers(&db);
        assert!(
            triggers
                .iter()
                .all(|t| !t.function.starts_with("vm.capture_touch")),
            "expected no persistent partition-touch trigger after the upgrade; got {triggers:#?}"
        );

        let migration = "0001_create_and_write";
        let block = r#"DO $$ BEGIN
  CREATE TABLE high PARTITION OF parts FOR VALUES FROM (10) TO (20);
  INSERT INTO parts VALUES (11, 9);
END $$;"#;
        let database_before = db.fingerprint();
        let history_after_upgrade = history(&db);
        let response = send_later(&current, &mut sent, &[Migration::new(migration, &[block])]);
        assert_refused(
            &response,
            "partition-capture",
            migration,
            &["line 1", "public.high", "split", "capture"],
            "the form 7 -> current form upgrade enables the partition audit",
        );
        assert!(
            !db.has_table("high"),
            "expected the new partition rolled back"
        );
        assert_eq!(
            db.fingerprint(),
            database_before,
            "the refused Version must leave the database unchanged"
        );
        assert_eq!(history(&db), history_after_upgrade);
        let triggers = capture_triggers(&db);
        assert!(
            triggers
                .iter()
                .all(|t| !t.function.starts_with("vm.capture_touch")),
            "expected no partition-touch trigger left after the refused Version; got {triggers:#?}"
        );
        assert_eq!(current.version_numbers(APP), vec![1]);
        assert_eq!(current.serving(&alice(), APP), 1);

        let high = send_later(
            &current,
            &mut sent,
            &[Migration::new(
                "0002_high",
                &["CREATE TABLE high PARTITION OF parts FOR VALUES FROM (10) TO (20);"],
            )],
        );
        assert_eq!(high.status, 201, "{}", high.describe());
        let before_update = history(&db);
        let update = write(
            &current,
            APP,
            &alice(),
            "user",
            "UPDATE parts SET v = 9 WHERE id = 1",
        );
        let after_update = history(&db);
        assert_eq!(
            after_update.len(),
            before_update.len() + 1,
            "expected the in-place update recorded once"
        );
        assert_eq!(&after_update[..before_update.len()], &before_update[..]);
        let updated = keyed_by(&after_update, &update);
        assert_eq!(updated["key"], json!({"id": 1}));
        assert_eq!(updated["old"], json!({"id": 1, "v": 7}));
        assert_eq!(updated["new"], json!({"id": 1, "v": 9}));
        assert_eq!(changed_columns(updated), ["v"]);
        let (response, answer) = current.one(
            &alice(),
            APP,
            &own_execute("user", "UPDATE parts SET id = 12 WHERE id = 2"),
        );
        assert_eq!(
            answer["error"]["kind"], "database",
            "expected a database error for the move after upgrade, got {answer}"
        );
        assert_eq!(
            answer["error"]["code"], "VM007",
            "expected VM007 for the move after upgrade, got {answer}"
        );
        let message = answer["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .to_lowercase();
        assert!(
            message.contains("public.parts"),
            "expected the VM007 message to name public.parts, got {message:?}"
        );
        let entry = current.entry_of(&response);
        assert_eq!(entry["outcome"], "failed", "move after upgrade: {entry}");
        assert_eq!(entry["error"], "VM007", "move after upgrade: {entry}");
        assert_eq!(
            history(&db),
            after_update,
            "the refused move must leave the history unchanged"
        );
    });
}

// A form 6 upgrade commits in the own database but platform publication fails;
// the current-form program retries at startup and handles drift exactly once.

fn form_six_retry(drift: &Drift, programs: &Programs) {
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
        "the data, including any outside column, must be preserved by the current-form retry"
    );
    assert_eq!(
        history(&db),
        before,
        "the current-form retry must preserve earlier history"
    );
    let checks = capture_checks(&current, APP);
    let reports = outside_reports(&current, APP);
    let expected = if expects_drift { 1 } else { 0 };
    assert_eq!(
        checks.len(),
        expected,
        "expected {expected} capture-check entries after the current-form retry, got {checks:?}"
    );
    assert_eq!(
        reports.len(),
        expected,
        "expected {expected} capture-changed-outside records after the current-form retry, got {reports:?}"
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
fn form_six_retry_without_drift_has_no_false_report() {
    let test = "form_six_retry_without_drift_has_no_false_report";
    binary_of(&FORM_SIX);
    with_programs(test, &FORM_FOUR, |programs| {
        form_six_retry(&Drift::Clean, programs);
    });
}

#[test]
fn form_six_retry_reports_drift_before_publication() {
    let test = "form_six_retry_reports_drift_before_publication";
    binary_of(&FORM_SIX);
    with_programs(test, &FORM_FOUR, |programs| {
        form_six_retry(&Drift::BeforePublication, programs);
    });
}

#[test]
fn form_six_retry_reports_drift_after_failed_publication() {
    let test = "form_six_retry_reports_drift_after_failed_publication";
    binary_of(&FORM_SIX);
    with_programs(test, &FORM_FOUR, |programs| {
        form_six_retry(&Drift::AfterFailedPublication, programs);
    });
}
