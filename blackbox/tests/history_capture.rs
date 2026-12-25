//! Change history: pairing updates, comparing recorded values and capturing partitions.

use std::process::Command;
use std::time::Duration;

use blackbox::INSTALLER;
use blackbox::history::{APP, Change, assert_change, history, history_where, send_later_ok};
use blackbox::own_database::{Migration, Own, assert_ok, own_execute};
use blackbox::people::alice;
use blackbox::program::run_to_exit;
use blackbox::sdk::TempProject;
use serde_json::{Value, json};

fn execute(own: &Own, sql: &str) -> String {
    let (response, answer) = own.one(&alice(), APP, &own_execute("user", sql));
    assert_ok(&answer, sql);
    response.request_id()
}

#[test]
fn every_update_pairs_the_original_row_with_its_successor_even_when_all_keys_change() {
    let own = Own::start();
    let db = own.install(
        APP,
        &[Migration::new(
            "0000_pairs",
            &[
                "CREATE TABLE keyed (id int PRIMARY KEY, marker int, total int);",
                "CREATE TABLE keyless (LIKE keyed);",
                "INSERT INTO keyed SELECT i, i * 7, i * 2 FROM generate_series(1, 257) i;",
                "INSERT INTO keyless SELECT * FROM keyed;",
            ],
        )],
    );
    let user = alice();
    for table in ["keyed", "keyless"] {
        let request = execute(
            &own,
            &format!("UPDATE {table} SET id = 1000 - id, total = total + id"),
        );
        let mut rows = history_where(&db, &format!("h.table_name = '{table}'"));
        assert_eq!(rows.len(), 257, "{table}");
        // No assumption about the order in which Postgres visits the rows.
        rows.sort_by_key(|r| r["old"]["id"].as_i64());
        for (id, row) in (1..=257).zip(rows) {
            let key = if table == "keyed" {
                json!({"id":id})
            } else {
                Value::Null
            };
            assert_change(
                &row,
                &Change::by(&user.id, "user", &request)
                    .on("public", table)
                    .update(
                        key,
                        json!({"id":id,"marker":id*7,"total":id*2}),
                        json!({"id":1000-id,"marker":id*7,"total":id*3}),
                        json!(["id", "total"]),
                    ),
                table,
            );
        }
    }
}

#[test]
fn changed_distinguishes_numeric_scale_and_sql_null_from_json_null() {
    let own = Own::start();
    let db = own.install(
        APP,
        &[Migration::new(
            "0000_values",
            &[
                "CREATE TABLE samples (amount numeric, stable numeric, doc jsonb, other jsonb);",
                "INSERT INTO samples VALUES (1.0, 2.00, NULL, 'null');",
            ],
        )],
    );
    let request = execute(
        &own,
        "UPDATE samples SET other = NULL, doc = 'null', stable = 2.00, amount = 1.00",
    );
    let rows = history(&db);
    assert_eq!(rows.len(), 1);
    let values = json!({"amount":1.0,"stable":2.0,"doc":null,"other":null});
    assert_change(
        &rows[0],
        &Change::by(&alice().id, "user", &request)
            .on("public", "samples")
            .update(
                Value::Null,
                values.clone(),
                values,
                json!(["amount", "doc", "other"]),
            ),
        "scale and nulls",
    );
}

#[test]
fn money_is_recorded_in_the_c_locale_even_when_the_writer_uses_german() {
    // A host with only C and en_US installed would give the same spelling
    // either way. Give this test's Postgres a private locale without changing
    // the environment of other tests or installing anything on the host.
    if std::env::var_os("VIBE_TEST_PRIVATE_MONETARY").is_none() {
        let locales = TempProject::new("monetary");
        let mut define = Command::new("localedef");
        define
            .args(["--no-archive", "-i", "de_DE", "-f", "UTF-8"])
            .arg(locales.path("de_DE.utf8"));
        let made = run_to_exit(define, Duration::from_secs(30)).unwrap();
        assert!(made.status.is_some_and(|s| s.success()), "{made:?}");
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .arg("--exact")
            .arg(std::thread::current().name().unwrap())
            .env("LOCPATH", &locales.dir)
            .env("VIBE_TEST_PRIVATE_MONETARY", "1");
        let ran = run_to_exit(child, Duration::from_secs(180)).unwrap();
        assert!(
            ran.status.is_some_and(|s| s.success()) && ran.stdout.contains("1 passed"),
            "{}\n{}",
            ran.stdout,
            ran.stderr
        );
        return;
    }
    let own = Own::start();
    let db = own.install(
        APP,
        &[Migration::new(
            "0000_prices",
            &[
                "CREATE TABLE prices (price money, printed text);",
                "CREATE FUNCTION record_price() RETURNS int LANGUAGE plpgsql AS $$ BEGIN
            SET LOCAL lc_monetary = 'de_DE.utf8';
            INSERT INTO prices SELECT p, p::text FROM (VALUES (1234.56::money)) v(p);
            RETURN 1;
        END $$;",
            ],
        )],
    );
    execute(&own, "SELECT record_price()");
    let rows = history(&db);
    assert_eq!(rows.len(), 1);
    assert!(
        rows[0]["new"]["printed"]
            .as_str()
            .unwrap()
            .contains("1.234,56")
    );
    assert_eq!(rows[0]["new"]["price"], "$1,234.56");
}

fn partitions() -> Vec<Migration> {
    vec![Migration::new(
        "0000_parts",
        &[
            "CREATE TABLE parts (id int PRIMARY KEY, v int) PARTITION BY RANGE (id);",
            "CREATE TABLE low PARTITION OF parts FOR VALUES FROM (0) TO (10);",
            "CREATE TABLE mid PARTITION OF parts FOR VALUES FROM (10) TO (20);",
            "INSERT INTO parts VALUES (1, 7);",
        ],
    )]
}

#[test]
fn partitioned_writes_include_one_update_for_a_move_with_the_original_key() {
    let own = Own::start();
    let db = own.install(APP, &partitions());
    let insert = execute(&own, "INSERT INTO parts VALUES (2, 3)");
    let update = execute(&own, "UPDATE parts SET v = 4 WHERE id = 2");
    let movement = execute(&own, "UPDATE parts SET id = 12, v = 5 WHERE id = 2");
    let delete = execute(&own, "DELETE FROM parts WHERE id = 12");
    let rows = history(&db);
    assert_eq!(rows.len(), 4, "{rows:#?}");
    let user = alice();
    let change = |request| Change::by(&user.id, "user", request).on("public", "parts");
    let key = json!({"id":2});
    let first = json!({"id":2,"v":3});
    let second = json!({"id":2,"v":4});
    let third = json!({"id":12,"v":5});
    assert_change(
        &rows[0],
        &change(&insert).insert(key.clone(), first.clone()),
        "insert",
    );
    assert_change(
        &rows[1],
        &change(&update).update(key.clone(), first, second.clone(), json!(["v"])),
        "update",
    );
    assert_change(
        &rows[2],
        &change(&movement).update(key, second, third.clone(), json!(["id", "v"])),
        "move",
    );
    assert_change(
        &rows[3],
        &change(&delete).delete(json!({"id":12}), third),
        "delete",
    );
}

#[test]
fn one_update_moving_rows_across_partitions_pairs_each_old_key_with_its_new_row() {
    struct MovedRow {
        old_id: i64,
        marker: i64,
        old_payload: i64,
        new_id: i64,
        new_payload: i64,
    }
    let fixture = [
        MovedRow {
            old_id: 1,
            marker: 11,
            old_payload: 10,
            new_id: 200,
            new_payload: 110,
        },
        MovedRow {
            old_id: 2,
            marker: 22,
            old_payload: 20,
            new_id: 300,
            new_payload: 120,
        },
        MovedRow {
            old_id: 101,
            marker: 33,
            old_payload: 30,
            new_id: 201,
            new_payload: 130,
        },
        MovedRow {
            old_id: 102,
            marker: 44,
            old_payload: 40,
            new_id: 301,
            new_payload: 140,
        },
    ];
    let own = Own::start();
    let db = own.install(
        APP,
        &[Migration::new(
            "0000_moved",
            &[
                "CREATE TABLE moved (id int PRIMARY KEY, marker int, payload int) PARTITION BY RANGE (id);",
                "CREATE TABLE moved_0 PARTITION OF moved FOR VALUES FROM (0) TO (100);",
                "CREATE TABLE moved_1 PARTITION OF moved FOR VALUES FROM (100) TO (200);",
                "CREATE TABLE moved_2 PARTITION OF moved FOR VALUES FROM (200) TO (300);",
                "CREATE TABLE moved_3 PARTITION OF moved FOR VALUES FROM (300) TO (400);",
                "INSERT INTO moved VALUES (1, 11, 10), (2, 22, 20), (101, 33, 30), (102, 44, 40);",
            ],
        )],
    );
    let request = execute(
        &own,
        "UPDATE moved SET id = CASE WHEN id % 2 = 1 THEN 200 ELSE 300 END + id / 100, payload = payload + 100",
    );
    let mut rows = history(&db);
    assert_eq!(rows.len(), 4, "{rows:#?}");
    rows.sort_by_key(|r| r["key"]["id"].as_i64());
    let user = alice();
    for (row, want) in rows.iter().zip(fixture) {
        assert_change(
            row,
            &Change::by(&user.id, "user", &request)
                .on("public", "moved")
                .update(
                    json!({"id": want.old_id}),
                    json!({"id": want.old_id, "marker": want.marker, "payload": want.old_payload}),
                    json!({"id": want.new_id, "marker": want.marker, "payload": want.new_payload}),
                    json!(["id", "payload"]),
                ),
            "partition move",
        );
    }
}

#[test]
fn a_partition_made_during_migration_captures_direct_changes_immediately() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    let migration = "0001_move";
    send_later_ok(
        &own,
        &mut sent,
        &[Migration::new(
            migration,
            &[
                "CREATE TABLE high PARTITION OF parts FOR VALUES FROM (20) TO (30);",
                "UPDATE parts SET id = 21 WHERE id = 1;",
                "UPDATE high SET v = 8 WHERE id = 21;",
                "DELETE FROM high WHERE id = 21;",
            ],
        )],
    );
    let rows = history(&db);
    assert_eq!(rows.len(), 3, "{rows:#?}");
    let change = || Change::by_migration(INSTALLER, migration).on("public", "parts");
    let moved = json!({"id":21,"v":7});
    let updated = json!({"id":21,"v":8});
    assert_change(
        &rows[0],
        &change().update(
            json!({"id":1}),
            json!({"id":1,"v":7}),
            moved.clone(),
            json!(["id"]),
        ),
        "move",
    );
    assert_change(
        &rows[1],
        &change().update(json!({"id":21}), moved, updated.clone(), json!(["v"])),
        "direct update",
    );
    assert_change(
        &rows[2],
        &change().delete(json!({"id":21}), updated),
        "direct delete",
    );
}

fn create_partition_and_write_through_parent(migration: &str, write: &str) -> Value {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    let block = format!(
        "DO $$ BEGIN
            CREATE TABLE high PARTITION OF parts FOR VALUES FROM (20) TO (30);
            {write}
        END $$;"
    );
    send_later_ok(&own, &mut sent, &[Migration::new(migration, &[&block])]);
    let rows = history(&db);
    assert_eq!(rows.len(), 1, "{block}: {rows:#?}");
    rows.into_iter().next().unwrap()
}

#[test]
fn a_parent_insert_in_the_block_that_creates_the_partition_is_recorded_once() {
    let migration = "0001_insert_in_block";
    let row =
        create_partition_and_write_through_parent(migration, "INSERT INTO parts VALUES (21, 7);");
    assert_change(
        &row,
        &Change::by_migration(INSTALLER, migration)
            .on("public", "parts")
            .insert(json!({"id":21}), json!({"id":21,"v":7})),
        "one insert through the parent",
    );
}

#[test]
fn a_parent_move_in_the_block_that_creates_the_partition_is_one_update() {
    let migration = "0001_move_in_block";
    let row = create_partition_and_write_through_parent(
        migration,
        "UPDATE parts SET id = 21 WHERE id = 1;",
    );
    assert_change(
        &row,
        &Change::by_migration(INSTALLER, migration)
            .on("public", "parts")
            .update(
                json!({"id":1}),
                json!({"id":1,"v":7}),
                json!({"id":21,"v":7}),
                json!(["id"]),
            ),
        "one move through the parent with the original key",
    );
}

fn check_attachment(before_attach: &[&str]) {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    let mut statements = vec![
        "CREATE TABLE incoming (LIKE parts);",
        "INSERT INTO incoming VALUES (22, 8), (21, 7);",
    ];
    statements.extend_from_slice(before_attach);
    statements.push("ALTER TABLE parts ATTACH PARTITION incoming FOR VALUES FROM (20) TO (30);");
    let migration = "0001_attach";
    send_later_ok(&own, &mut sent, &[Migration::new(migration, &statements)]);
    let mut rows = history_where(
        &db,
        "h.kind = 'insert' OR h.kind = 'delete' OR h.kind = 'update'",
    );
    assert_eq!(rows.len(), 2, "{rows:#?}");
    rows.sort_by_key(|r| r["new"]["id"].as_i64());
    for (id, row) in (21..=22).zip(rows) {
        assert_change(
            &row,
            &Change::by_migration(INSTALLER, migration)
                .on("public", "parts")
                .insert(json!({"id":id}), json!({"id":id,"v":id-14})),
            "one insert per attached row",
        );
    }
}

#[test]
fn attaching_a_populated_table_made_in_the_migration_records_each_row() {
    check_attachment(&[]);
}

#[test]
fn attaching_after_rewriting_the_new_table_records_the_same_inserts() {
    check_attachment(&["ALTER TABLE incoming ALTER COLUMN v TYPE int USING v + 0;"]);
}
