//! Form 5: Postgres supplies the old and new values of each ordinary
//! table update together. Identity is checked once per statement.

use blackbox::history::{APP, Change, assert_change, history, platform_sql, send_later};
use blackbox::history_earlier::{CURRENT_FORM, assert_form};
use blackbox::out_of_reach::{CaptureTrigger, ON_UPDATE, assert_answer, capture_triggers, refused};
use blackbox::own_database::{Migration, Own, OwnDatabase, assert_ok, ident, own_execute};
use blackbox::people::{administrator, alice};
use blackbox::scenario::assert_rows;
use blackbox::vm::VmOptions;
use serde_json::json;

fn items(extra: &[&str]) -> Migration {
    let mut sql = vec![
        "CREATE TABLE items (id int PRIMARY KEY, v int NOT NULL);",
        "INSERT INTO items SELECT i, 10*i FROM generate_series(1, 23) i;",
    ];
    sql.extend_from_slice(extra);
    Migration::new("0000_items", &sql)
}

fn write(own: &Own, sql: &str) -> String {
    let call = own_execute("user", sql);
    let (response, result) = own.one(&alice(), APP, &call);
    assert_ok(&result, sql);
    response.request_id()
}

// pg_trigger.tgtype: AFTER has neither the BEFORE nor INSTEAD OF bit.
const ROW: i64 = 1;
const BEFORE: i64 = 2;
const INSTEAD_OF: i64 = 64;

fn update_trigger(db: &OwnDatabase) -> CaptureTrigger {
    let all = capture_triggers(db);
    all.iter()
        .find(|t| {
            t.table == "items"
                && t.tgtype & (ROW | BEFORE | INSTEAD_OF | ON_UPDATE) == ROW | ON_UPDATE
        })
        .unwrap_or_else(|| panic!("expected an AFTER UPDATE row capture on items, found {all:#?}"))
        .clone()
}

#[test]
fn an_update_that_changes_no_value_records_both_images_and_an_empty_list() {
    let own = Own::start();
    let db = own.install(APP, &[items(&[])]);
    let request = write(&own, "UPDATE items SET v = v WHERE id = 1");
    let rows = history(&db);
    assert_eq!(rows.len(), 1, "{rows:?}");
    let image = json!({"id":1,"v":10});
    assert_change(
        &rows[0],
        &Change::by(&alice().id, "user", &request)
            .on("public", "items")
            .update(json!({"id":1}), image.clone(), image, json!([])),
        "no-op update",
    );
}

#[test]
fn an_update_nested_in_a_trigger_keeps_each_statements_pairs() {
    let own = Own::start();
    let db = own.install(
        APP,
        &[items(&[
            "CREATE FUNCTION advance_others() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
            UPDATE items SET v = v + 3 WHERE id IN (3,4);
            RETURN NEW;
        END $$;",
            "CREATE TRIGGER advance AFTER UPDATE ON items FOR EACH ROW WHEN (NEW.id = 1)
            EXECUTE FUNCTION advance_others();",
        ])],
    );
    let request = write(&own, "UPDATE items SET v = v + 1 WHERE id IN (1,2)");
    let mut rows = history(&db);
    assert_eq!(rows.len(), 4, "{rows:?}");
    rows.sort_by_key(|r| r["key"]["id"].as_i64());
    for (id, row) in (1..=4).zip(rows) {
        let increment = if id <= 2 { 1 } else { 3 };
        assert_change(
            &row,
            &Change::by(&alice().id, "user", &request)
                .on("public", "items")
                .update(
                    json!({"id":id}),
                    json!({"id":id,"v":10*id}),
                    json!({"id":id,"v":10*id+increment}),
                    json!(["v"]),
                ),
            "outer and nested updates",
        );
    }
}

#[test]
fn an_after_statement_trigger_nested_update_pairs_every_row_once() {
    let own = Own::start();
    let db = own.install(
        APP,
        &[items(&[
            "CREATE FUNCTION nested_after_statement() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
                IF EXISTS (SELECT 1 FROM app_new WHERE id <= 2) THEN
                    UPDATE items SET v = v + 5 WHERE id = 3;
                END IF;
                RETURN NULL;
            END $$;",
            "CREATE TRIGGER aaa_nested AFTER UPDATE ON items REFERENCING NEW TABLE AS app_new FOR EACH STATEMENT EXECUTE FUNCTION nested_after_statement();",
        ])],
    );
    let request = write(&own, "UPDATE items SET v = v + 1 WHERE id IN (1,2)");
    let mut rows = history(&db);
    assert_eq!(rows.len(), 3, "{rows:?}");
    rows.sort_by_key(|r| r["key"]["id"].as_i64());
    let user = alice();
    for (row, (id, old, new)) in rows.iter().zip([(1, 10, 11), (2, 20, 21), (3, 30, 35)]) {
        assert_change(
            row,
            &Change::by(&user.id, "user", &request)
                .on("public", "items")
                .update(
                    json!({"id": id}),
                    json!({"id": id, "v": old}),
                    json!({"id": id, "v": new}),
                    json!(["v"]),
                ),
            "nested AFTER STATEMENT update",
        );
    }
    assert_eq!(
        db.column("SELECT v::text FROM items WHERE id = 4"),
        vec!["40".to_owned()],
        "expected untouched rows unchanged"
    );
}

#[test]
fn a_nested_row_trigger_updating_the_same_row_records_both_steps() {
    let own = Own::start();
    let db = own.install(
        APP,
        &[items(&[
            "CREATE FUNCTION nested_same_row() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
                UPDATE items SET v = v + 3 WHERE id = 1;
                RETURN NULL;
            END $$;",
            "CREATE TRIGGER aaa_nested_same AFTER UPDATE ON items FOR EACH ROW WHEN (NEW.id = 1 AND NEW.v = 11) EXECUTE FUNCTION nested_same_row();",
        ])],
    );
    let request = write(&own, "UPDATE items SET v = v + 1 WHERE id = 1");
    let mut rows = history(&db);
    assert_eq!(rows.len(), 2, "{rows:?}");
    rows.sort_by_key(|r| r["old"]["v"].as_i64());
    let user = alice();
    assert_change(
        &rows[0],
        &Change::by(&user.id, "user", &request)
            .on("public", "items")
            .update(
                json!({"id": 1}),
                json!({"id": 1, "v": 10}),
                json!({"id": 1, "v": 11}),
                json!(["v"]),
            ),
        "outer update",
    );
    assert_change(
        &rows[1],
        &Change::by(&user.id, "user", &request)
            .on("public", "items")
            .update(
                json!({"id": 1}),
                json!({"id": 1, "v": 11}),
                json!({"id": 1, "v": 14}),
                json!(["v"]),
            ),
        "nested update of the same row",
    );
    assert_eq!(
        db.column("SELECT v::text FROM items WHERE id = 1"),
        vec!["14".to_owned()]
    );
    assert_eq!(
        db.column("SELECT v::text FROM items WHERE id = 2"),
        vec!["20".to_owned()],
        "expected other rows unchanged"
    );
}

#[test]
fn a_nested_trigger_that_moves_a_partitioned_row_reports_vm007_and_rolls_back() {
    let own = Own::start();
    let db = own.install(
        APP,
        &[items(&[
            "CREATE TABLE parts (id int PRIMARY KEY, v int) PARTITION BY RANGE (id);",
            "CREATE TABLE low PARTITION OF parts FOR VALUES FROM (0) TO (10);",
            "CREATE TABLE mid PARTITION OF parts FOR VALUES FROM (10) TO (20);",
            "INSERT INTO parts VALUES (1, 7);",
            "CREATE FUNCTION move_partition_row() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN
                UPDATE parts SET id = 12 WHERE id = 1;
                RETURN NULL;
            END $$;",
            "CREATE TRIGGER aaa_move_partition AFTER UPDATE ON items FOR EACH ROW WHEN (NEW.id = 1) EXECUTE FUNCTION move_partition_row();",
        ])],
    );
    let before_database = db.fingerprint();
    let before_history = history(&db);
    let (response, answer) = own.one(
        &alice(),
        APP,
        &own_execute("user", "UPDATE items SET v = v + 1 WHERE id = 1"),
    );
    assert_eq!(
        answer["error"]["kind"], "database",
        "expected a database error, got {answer}"
    );
    assert_eq!(
        answer["error"]["code"], "VM007",
        "expected VM007 from the nested partition move, got {answer}"
    );
    let message = answer["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase();
    assert!(
        message.contains("public.parts"),
        "expected the message to name public.parts, got {message:?}"
    );
    let entry = own.entry_of(&response);
    assert_eq!(entry["operation"], "execute", "{entry}");
    assert_eq!(entry["outcome"], "failed", "{entry}");
    assert_eq!(entry["error"], "VM007", "{entry}");
    assert_eq!(entry["actor"], "user", "{entry}");
    assert_eq!(entry["application"], APP, "{entry}");
    assert_eq!(db.fingerprint(), before_database, "expected nothing kept");
    assert_eq!(history(&db), before_history, "expected no Change history");
    assert_eq!(
        db.column("SELECT v::text FROM items WHERE id = 1"),
        vec!["10".to_owned()],
        "expected items row unchanged"
    );
    assert_eq!(
        db.column("SELECT v::text FROM parts WHERE id = 1"),
        vec!["7".to_owned()],
        "expected parts row unchanged"
    );
}

#[test]
fn changing_several_keys_pairs_every_cascaded_update_with_its_own_row() {
    let own = Own::start();
    let db = own.install(
        APP,
        &[items(&[
            "CREATE TABLE refs (id int PRIMARY KEY, item int REFERENCES items(id) ON UPDATE CASCADE);",
            "INSERT INTO refs SELECT i, 1 + i % 2 FROM generate_series(101,106) i;",
        ])],
    );
    let request = write(&own, "UPDATE items SET id = 50 - id WHERE id IN (1,2)");
    let mut rows = history(&db);
    assert_eq!(rows.len(), 8, "{rows:?}");
    // The two tables have disjoint original keys. No ordering of the
    // referential actions relative to the parent updates is required.
    rows.sort_by_key(|r| r["key"]["id"].as_i64());
    let user = alice();
    for (id, row) in (1..=2).chain(101..=106).zip(rows) {
        let change = Change::by(&user.id, "user", &request);
        let key = json!({"id":id});
        let expected = if id <= 2 {
            change.on("public", "items").update(
                key,
                json!({"id":id,"v":10*id}),
                json!({"id":50-id,"v":10*id}),
                json!(["id"]),
            )
        } else {
            let item = 1 + id % 2;
            change.on("public", "refs").update(
                key,
                json!({"id":id,"item":item}),
                json!({"id":id,"item":50-item}),
                json!(["item"]),
            )
        };
        assert_change(&row, &expected, "parent key update and ON UPDATE CASCADE");
    }
}

#[test]
fn inherited_updates_use_the_named_tables_columns_and_key() {
    let own = Own::start();
    let db = own.install(
        APP,
        &[Migration::new(
            "0000_inheritance",
            &[
                "CREATE TABLE parent (id int PRIMARY KEY, doc jsonb, other jsonb, stable jsonb);",
                "CREATE TABLE child (local_id int PRIMARY KEY, extra jsonb) INHERITS (parent);",
                "INSERT INTO parent VALUES (1, NULL, 'null', NULL);",
                "INSERT INTO child VALUES (2, NULL, 'null', 'null', 42, 'null');",
            ],
        )],
    );
    let through_parent = write(
        &own,
        "UPDATE parent SET other = NULL, doc = 'null', id = id + 10",
    );
    let direct = write(
        &own,
        "UPDATE child SET extra = NULL, doc = NULL, other = 'null' WHERE local_id = 42",
    );
    let mut rows = history(&db);
    assert_eq!(rows.len(), 3, "{rows:?}");
    let child = rows.pop().unwrap();
    rows.sort_by_key(|r| r["key"]["id"].as_i64());
    let user = alice();
    // Both kinds of null print alike. Only doc and other switch kinds in
    // the parent projection, including for the row stored in child.
    for (id, row) in (1..=2).zip(rows) {
        assert_change(
            &row,
            &Change::by(&user.id, "user", &through_parent)
                .on("public", "parent")
                .update(
                    json!({"id":id}),
                    json!({"id":id,"doc":null,"other":null,"stable":null}),
                    json!({"id":id+10,"doc":null,"other":null,"stable":null}),
                    json!(["id", "doc", "other"]),
                ),
            "UPDATE parent projects inherited rows onto parent",
        );
    }
    let image = json!({"id":12,"doc":null,"other":null,"stable":null,"local_id":42,"extra":null});
    assert_change(
        &child,
        &Change::by(&user.id, "user", &direct)
            .on("public", "child")
            .update(
                json!({"local_id":42}),
                image.clone(),
                image,
                json!(["doc", "other", "extra"]),
            ),
        "UPDATE child includes its own columns and uses its own key",
    );
}

#[test]
fn a_modifying_cte_and_the_main_update_pair_disjoint_rows_of_one_table_once() {
    let own = Own::start();
    let db = own.install(APP, &[items(&[])]);
    let request = write(
        &own,
        "WITH moved AS (
            UPDATE items SET id = 100 - id WHERE id BETWEEN 1 AND 3 RETURNING id
         )
         UPDATE items SET v = v + (SELECT count(*) FROM moved) WHERE id BETWEEN 4 AND 6",
    );
    let mut rows = history(&db);
    assert_eq!(rows.len(), 6, "{rows:?}");
    rows.sort_by_key(|r| r["key"]["id"].as_i64());
    let user = alice();
    for (id, row) in (1..=6).zip(rows) {
        let change = Change::by(&user.id, "user", &request).on("public", "items");
        let key = json!({"id":id});
        let old = json!({"id":id,"v":10*id});
        let expected = if id <= 3 {
            change.update(key, old, json!({"id":100-id,"v":10*id}), json!(["id"]))
        } else {
            change.update(key, old, json!({"id":id,"v":10*id+3}), json!(["v"]))
        };
        assert_change(&row, &expected, "modifying CTE and main UPDATE");
    }
}

#[test]
fn rolling_back_a_completed_update_discards_only_its_pairs() {
    let own = Own::start();
    let db = own.install(
        APP,
        &[items(&[
            "CREATE FUNCTION retry_update() RETURNS int LANGUAGE plpgsql AS $$ BEGIN
            BEGIN
                UPDATE items SET v = v + 100;
                RAISE EXCEPTION 'discard this attempt';
            EXCEPTION WHEN raise_exception THEN NULL;
            END;
            UPDATE items SET v = v + 1 WHERE id = 1;
            RETURN 1;
        END $$;",
        ])],
    );
    let request = write(&own, "SELECT retry_update()");
    assert_eq!(db.column("SELECT id FROM items WHERE v <> 10*id"), ["1"]);
    let rows = history(&db);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_change(
        &rows[0],
        &Change::by(&alice().id, "user", &request)
            .on("public", "items")
            .update(
                json!({"id":1}),
                json!({"id":1,"v":10}),
                json!({"id":1,"v":11}),
                json!(["v"]),
            ),
        "only the second attempt committed",
    );
}

#[test]
fn each_many_row_update_verifies_identity_once_even_in_the_same_transaction() {
    let own = Own::start();
    // As in docs/research/history-capture-cost.rs, read the current backend's
    // counters inside the transaction, excluding setup and commit work.
    let db = own.install(
        APP,
        &[items(&[
            "CREATE FUNCTION verification_count() RETURNS bigint LANGUAGE sql AS $$
            SELECT coalesce(sum(calls),0)::bigint FROM pg_stat_xact_user_functions
            WHERE schemaname = 'vm' AND funcname = 'attached'
        $$;",
            "CREATE FUNCTION measure_updates() RETURNS text LANGUAGE plpgsql AS $$
        DECLARE a bigint; b bigint; c bigint;
        BEGIN
            a := verification_count();
            UPDATE items SET v = v + 1;
            b := verification_count();
            UPDATE items SET v = v + 2 WHERE id <= 7;
            c := verification_count();
            RETURN (b-a)::text || ',' || (c-b)::text;
        END $$;",
        ])],
    );
    db.rows(&format!(
        "ALTER DATABASE {} SET track_functions = 'all'",
        ident(&db.name)
    ));
    let (_, answer) = own.one(
        &alice(),
        APP,
        &own_execute(
            "user",
            "SELECT current_setting('track_functions') AS tracking, measure_updates() AS counts",
        ),
    );
    assert_rows(
        &answer,
        &["tracking", "counts"],
        &json!([["all", "1,1"]]),
        "one verification for each update",
    );
    assert_eq!(history(&db).len(), 30);
}

#[test]
fn a_migration_cannot_disable_rename_or_drop_the_update_row_trigger() {
    let own = Own::start();
    let mut sent = vec![items(&[])];
    let db = own.install(APP, &sent);
    let original = update_trigger(&db);
    let name = ident(&original.name);
    for statements in [
        [
            format!("ALTER TABLE items DISABLE TRIGGER {name};"),
            format!("ALTER TABLE items ENABLE TRIGGER {name};"),
        ],
        [
            format!("ALTER TRIGGER {name} ON items RENAME TO replaced;"),
            format!("ALTER TRIGGER replaced ON items RENAME TO {name};"),
        ],
    ] {
        let migration = "0001_change_capture";
        let change = Migration::new(migration, &statements.each_ref().map(String::as_str));
        let response = send_later(&own, &mut sent, &[change]);
        assert_answer(
            &response,
            const { &[refused("capture-changed")] },
            migration,
            Some("items"),
        );
        assert_eq!(update_trigger(&db), original, "{statements:?}");
    }
    // A drop also leaves the capture incomplete. The gate may name either rule.
    let migration = "0001_drop_capture";
    let change = Migration::new(migration, &[&format!("DROP TRIGGER {name} ON items;")]);
    let response = send_later(&own, &mut sent, &[change]);
    assert_answer(
        &response,
        const { &[refused("capture-changed"), refused("capture-missing")] },
        migration,
        Some("items"),
    );
    assert_eq!(update_trigger(&db), original);
}

fn return_to_form_four(db: &OwnDatabase) {
    // Recreate the earlier trigger set without touching the statement
    // triggers, the migration ledger or the Application's rows.
    for trigger in capture_triggers(db) {
        if trigger.table == "items" && trigger.tgtype & ROW != 0 {
            db.rows(&format!("DROP TRIGGER {} ON items", ident(&trigger.name)));
        }
    }
    let earlier = capture_triggers(db);
    assert!(!earlier.is_empty() && earlier.iter().all(|t| t.tgtype & ROW == 0));
    let admin = platform_sql(db);
    assert_eq!(
        admin
            .value("UPDATE own_databases SET form = 4 WHERE ready RETURNING form")
            .as_deref(),
        Some("4")
    );
}

#[test]
fn a_retained_application_upgrades_before_restore_and_keeps_its_deadline_and_history() {
    let own = Own::start();
    let db = own.install(APP, &[items(&[])]);
    write(&own, "UPDATE items SET v = 11 WHERE id = 1");
    let before = history(&db);
    assert_eq!(before.len(), 1);
    let deleted = own
        .api()
        .post("/v1/applications/board/delete", &json!({"confirm":APP}))
        .expect_status(200)
        .json();
    let deadline = blackbox::own_database::literal(deleted["expires_at"].as_str().unwrap());
    let stopped = blackbox::storage::kill(own.vm);
    return_to_form_four(&db);
    let upgraded = Own {
        vm: stopped.start(),
    };
    let sql = platform_sql(&db);
    assert_form(&db, CURRENT_FORM);
    update_trigger(&db);
    assert_eq!(
        sql.value(&format!(
            "SELECT expires_at = {deadline}::timestamptz FROM applications WHERE name='board'"
        ))
        .as_deref(),
        Some("t")
    );
    upgraded.vm.get_as(&alice(), APP, "/").expect_status(404);
    upgraded
        .vm
        .api_as(&administrator())
        .post("/v1/admin/applications/board/restore", &json!({}))
        .expect_status(200);
    assert_eq!(db.column("SELECT v FROM items WHERE id=1"), ["11"]);
    assert_eq!(history(&db), before);
    let request = write(&upgraded, "UPDATE items SET v = 12 WHERE id = 1");
    let after = history(&db);
    assert_eq!(after.len(), 2);
    assert_eq!(after[0], before[0]);
    assert_change(
        &after[1],
        &Change::by(&alice().id, "user", &request)
            .on("public", "items")
            .update(
                json!({"id":1}),
                json!({"id":1,"v":11}),
                json!({"id":1,"v":12}),
                json!(["v"]),
            ),
        "first update after restore",
    );
}

#[test]
fn startup_upgrades_form_four_once_preserving_history_and_statement_capture() {
    let own = Own::start();
    let db = own.install(APP, &[items(&[])]);
    write(&own, "UPDATE items SET v = 11 WHERE id = 1");
    let before = history(&db);
    assert_eq!(before.len(), 1);
    let platform = own.vm.platform().clone();
    drop(own);
    return_to_form_four(&db);
    let options = VmOptions::new().platform(&platform);
    let upgraded = Own::start_with(&options);
    update_trigger(&db);
    assert_form(&db, CURRENT_FORM);
    assert_eq!(history(&db), before);
    let installed = capture_triggers(&db);
    write(&upgraded, "UPDATE items SET v = 12 WHERE id = 1");
    let after = history(&db);
    assert_eq!(after.len(), 2);
    assert_eq!(after[0], before[0]);
    assert_eq!(after[1]["old"], json!({"id":1,"v":11}));
    assert_eq!(after[1]["new"], json!({"id":1,"v":12}));
    drop(upgraded);

    let restarted = Own::start_with(&options);
    assert_eq!(capture_triggers(&db), installed);
    assert_eq!(history(&db), after);
    write(&restarted, "UPDATE items SET v = 13 WHERE id = 1");
    let rows = history(&db);
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[2]["old"], after[1]["new"]);
    assert_eq!(rows[2]["new"], json!({"id":1,"v":13}));
}
