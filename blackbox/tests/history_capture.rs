//! Change history: pairing updates, comparing recorded values and capturing partitions.

use std::process::Command;
use std::time::Duration;

use blackbox::INSTALLER;
use blackbox::history::{
    APP, Change, assert_change, history, history_after, history_where, last_history_id, send_later,
    send_later_ok,
};
use blackbox::history_rewrite::assert_refused;
use blackbox::own_database::{Migration, Own, OwnDatabase, assert_ok, ident, own_execute};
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

#[derive(Clone, Copy)]
struct PartitionRefusal<'a> {
    migration: &'a str,
    line: &'a str,
    partition: &'a str,
    context: &'a str,
}

fn assert_partition_capture_refused(
    own: &Own,
    db: &OwnDatabase,
    sent: &mut Vec<Migration>,
    more: &[Migration],
    refusal: PartitionRefusal<'_>,
) {
    let PartitionRefusal {
        migration,
        line,
        partition,
        context,
    } = refusal;
    let before_database = db.fingerprint();
    let before_history = history(db);
    let before_versions = own.version_numbers(APP);
    let before_serving = own.serving(&alice(), APP);
    let response = send_later(own, sent, more);
    assert_refused(
        &response,
        "partition-capture",
        migration,
        &[line, partition, "capture"],
        context,
    );
    let body = response.json();
    let message = body["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase();
    assert!(
        (message.contains("split") || message.contains("separate"))
            && message.contains("statement"),
        "{context}: expected the message to say to split the work into statements, got {message:?}"
    );
    assert_eq!(
        db.fingerprint(),
        before_database,
        "{context}: expected the whole Version rolled back: database unchanged"
    );
    assert_eq!(
        history(db),
        before_history,
        "{context}: expected the whole Version rolled back: no history or structure entry"
    );
    assert_eq!(
        own.version_numbers(APP),
        before_versions,
        "{context}: expected no Version recorded"
    );
    assert_eq!(
        own.api().application(APP)["serving_version"],
        json!(before_serving),
        "{context}: expected the previous Version still serving"
    );
    assert_eq!(
        own.serving(&alice(), APP),
        before_serving,
        "{context}: expected the previous Version still serving"
    );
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

#[test]
fn a_parent_insert_in_the_block_that_creates_the_partition_is_refused_and_rolled_back() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    let migration = "0001_insert_in_block";
    let block = r#"DO $$ BEGIN
  CREATE TABLE high PARTITION OF parts FOR VALUES FROM (20) TO (30);
  INSERT INTO parts VALUES (21, 7);
END $$;"#;
    assert_partition_capture_refused(
        &own,
        &db,
        &mut sent,
        &[Migration::new(migration, &[block])],
        PartitionRefusal {
            migration,
            line: "line 1",
            partition: "public.high",
            context: "a parent insert in the block that creates the partition",
        },
    );
    assert!(
        !db.has_table("high"),
        "expected the new partition rolled back"
    );
}

#[test]
fn a_parent_move_in_the_block_that_creates_the_partition_is_refused_and_rolled_back() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    let migration = "0001_move_in_block";
    let block = r#"DO $$ BEGIN
  CREATE TABLE high PARTITION OF parts FOR VALUES FROM (20) TO (30);
  UPDATE parts SET id = 21 WHERE id = 1;
END $$;"#;
    assert_partition_capture_refused(
        &own,
        &db,
        &mut sent,
        &[Migration::new(migration, &[block])],
        PartitionRefusal {
            migration,
            line: "line 1",
            partition: "public.high",
            context: "a parent move in the block that creates the partition",
        },
    );
    assert!(
        !db.has_table("high"),
        "expected the new partition rolled back"
    );
}

#[test]
fn a_direct_update_or_a_cancelled_write_in_the_creating_statement_is_refused() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    for (migration, partition, write) in [
        (
            "0001_direct_update",
            "high_update",
            "INSERT INTO high_update VALUES (21, 7); UPDATE high_update SET v = 8 WHERE id = 21;",
        ),
        (
            "0001_insert_delete",
            "high_delete",
            "INSERT INTO parts VALUES (21, 7); DELETE FROM parts WHERE id = 21;",
        ),
        (
            "0001_move_restore",
            "high_restore",
            "UPDATE parts SET id = 21 WHERE id = 1; UPDATE parts SET id = 1 WHERE id = 21;",
        ),
    ] {
        let statement = format!(
            "DO $$ BEGIN\n  CREATE TABLE {partition} PARTITION OF parts FOR VALUES FROM (20) TO (30);\n  {write}\nEND $$;"
        );
        let qualified = format!("public.{partition}");
        assert_partition_capture_refused(
            &own,
            &db,
            &mut sent,
            &[Migration::new(migration, &[statement.as_str()])],
            PartitionRefusal {
                migration,
                line: "line 1",
                partition: &qualified,
                context: migration,
            },
        );
        assert!(
            !db.has_table(partition),
            "{migration}: expected the new partition rolled back"
        );
    }
}

#[test]
fn a_partition_capture_refusal_rolls_back_earlier_statements_and_migrations_of_the_version() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    execute(&own, "INSERT INTO parts VALUES (2, 8)");
    let safe = "CREATE TABLE earlier_schema (id int PRIMARY KEY);";
    let write = "INSERT INTO parts VALUES (3, 9);";
    let unsafe_statement = r#"DO $$ BEGIN
  CREATE TABLE high PARTITION OF parts FOR VALUES FROM (20) TO (30);
  INSERT INTO parts VALUES (21, 9);
END $$;"#;
    let unsafe_migration = "0002_unsafe";
    assert_partition_capture_refused(
        &own,
        &db,
        &mut sent,
        &[
            Migration::new("0001_safe", &[safe, write]),
            Migration::new(unsafe_migration, &["SELECT 1;", unsafe_statement]),
        ],
        PartitionRefusal {
            migration: unsafe_migration,
            line: "line 3",
            partition: "public.high",
            context: "earlier statements and migrations of the Version",
        },
    );
    assert!(
        !db.has_table("earlier_schema"),
        "expected the earlier migration's table rolled back"
    );
}

#[test]
fn dynamic_attach_of_a_populated_table_is_refused_and_rolled_back() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    send_later_ok(
        &own,
        &mut sent,
        &[Migration::new(
            "0001_incoming",
            &[
                "CREATE TABLE incoming (id int PRIMARY KEY, v int);",
                "INSERT INTO incoming VALUES (21, 8);",
            ],
        )],
    );
    let migration = "0002_dynamic_attach";
    let statement = r#"DO $$ BEGIN
  EXECUTE 'ALTER TABLE parts ATTACH PARTITION incoming FOR VALUES FROM (20) TO (30)';
END $$;"#;
    assert_partition_capture_refused(
        &own,
        &db,
        &mut sent,
        &[Migration::new(migration, &[statement])],
        PartitionRefusal {
            migration,
            line: "line 1",
            partition: "public.incoming",
            context: "dynamic ATTACH of a populated table",
        },
    );
    assert_eq!(
        db.superuser()
            .value(
                "SELECT relispartition::text FROM pg_class WHERE oid = 'public.incoming'::regclass"
            )
            .as_deref(),
        Some("false"),
        "expected incoming to remain an ordinary table"
    );
    assert_eq!(
        db.column("SELECT count(*)::text FROM incoming"),
        vec!["1".to_owned()],
        "expected incoming's row kept"
    );
}

#[test]
fn dynamic_attach_of_a_populated_table_hidden_by_forced_row_security_is_refused() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    send_later_ok(
        &own,
        &mut sent,
        &[Migration::new(
            "0001_incoming",
            &[
                "CREATE TABLE incoming (id int PRIMARY KEY, v int);",
                "INSERT INTO incoming VALUES (21, 8);",
                "ALTER TABLE incoming ENABLE ROW LEVEL SECURITY;",
                "ALTER TABLE incoming FORCE ROW LEVEL SECURITY;",
            ],
        )],
    );
    let migration = "0002_dynamic_attach_rls";
    let statement = r#"DO $$ BEGIN
  EXECUTE 'ALTER TABLE parts ATTACH PARTITION incoming FOR VALUES FROM (20) TO (30)';
END $$;"#;
    assert_partition_capture_refused(
        &own,
        &db,
        &mut sent,
        &[Migration::new(migration, &[statement])],
        PartitionRefusal {
            migration,
            line: "line 1",
            partition: "public.incoming",
            context: "dynamic ATTACH of a populated table hidden by forced row security",
        },
    );
    assert_eq!(
        db.superuser()
            .value(
                "SELECT relispartition::text FROM pg_class WHERE oid = 'public.incoming'::regclass"
            )
            .as_deref(),
        Some("false"),
        "expected incoming to remain an ordinary table"
    );
    assert_eq!(
        db.column("SELECT count(*)::text FROM incoming"),
        vec!["1".to_owned()],
        "expected incoming's row kept"
    );
}

#[test]
fn dynamic_attach_of_an_empty_table_is_allowed_and_the_next_statement_is_captured() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    send_later_ok(
        &own,
        &mut sent,
        &[Migration::new(
            "0001_incoming",
            &["CREATE TABLE incoming (id int PRIMARY KEY, v int);"],
        )],
    );
    let last = last_history_id(&db);
    let migration = "0002_dynamic_attach_empty";
    let statements = [
        r#"DO $$ BEGIN
  EXECUTE 'ALTER TABLE parts ATTACH PARTITION incoming FOR VALUES FROM (20) TO (30)';
END $$;"#,
        "INSERT INTO parts VALUES (21, 9);",
    ];
    send_later_ok(&own, &mut sent, &[Migration::new(migration, &statements)]);
    let rows: Vec<Value> = history_after(&db, last)
        .into_iter()
        .filter(|r| r["kind"] != "structure")
        .collect();
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_change(
        &rows[0],
        &Change::by_migration(INSTALLER, migration)
            .on("public", "parts")
            .insert(json!({"id":21}), json!({"id":21,"v":9})),
        "write in the statement after a dynamic empty attach",
    );
}

#[test]
fn a_partition_created_and_written_in_one_statement_is_refused_with_track_counts_off() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    db.superuser().batch(&format!(
        "ALTER DATABASE {} SET track_counts = off",
        ident(&db.name)
    ));
    let migration = "0001_counts_off";
    let guard = r#"DO $d$ BEGIN IF current_setting('track_counts') <> 'off' THEN RAISE EXCEPTION 'track_counts is %', current_setting('track_counts'); END IF; END $d$;"#;
    let block = r#"DO $d$
BEGIN
  CREATE TABLE high PARTITION OF parts FOR VALUES FROM (20) TO (30);
  INSERT INTO parts VALUES (21, 9);
END
$d$;"#;
    assert_partition_capture_refused(
        &own,
        &db,
        &mut sent,
        &[Migration::new(migration, &[guard, block])],
        PartitionRefusal {
            migration,
            line: "line 3",
            partition: "public.high",
            context: "a partition created and written in one statement with track_counts off",
        },
    );
    assert!(
        !db.has_table("high"),
        "expected the new partition rolled back"
    );
}

#[test]
fn a_partition_created_empty_is_captured_before_later_writes_in_separate_statements() {
    for (migration, create) in [
        (
            "0001_statement",
            "CREATE TABLE high PARTITION OF parts FOR VALUES FROM (20) TO (30);",
        ),
        (
            "0001_do",
            r#"DO $$ BEGIN
  EXECUTE 'CREATE TABLE high PARTITION OF parts FOR VALUES FROM (20) TO (30)';
END $$;"#,
        ),
    ] {
        let own = Own::start();
        let mut sent = partitions();
        let db = own.install(APP, &sent);
        let last = last_history_id(&db);
        send_later_ok(
            &own,
            &mut sent,
            &[Migration::new(
                migration,
                &[
                    create,
                    "INSERT INTO parts VALUES (21, 9);",
                    "UPDATE high SET v = 10 WHERE id = 21;",
                ],
            )],
        );
        let rows: Vec<Value> = history_after(&db, last)
            .into_iter()
            .filter(|r| r["kind"] != "structure")
            .collect();
        assert_eq!(rows.len(), 2, "{create}: {rows:#?}");
        let change = || Change::by_migration(INSTALLER, migration).on("public", "parts");
        assert_change(
            &rows[0],
            &change().insert(json!({"id":21}), json!({"id":21,"v":9})),
            "insert after creating the empty partition",
        );
        assert_change(
            &rows[1],
            &change().update(
                json!({"id":21}),
                json!({"id":21,"v":9}),
                json!({"id":21,"v":10}),
                json!(["v"]),
            ),
            "update after creating the empty partition",
        );
    }
}

#[test]
fn touched_partitions_detached_or_dropped_in_the_creating_statement_are_refused() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    for (migration, partition, finish) in [
        (
            "0001_detach_after_write",
            "high_detach",
            "ALTER TABLE parts DETACH PARTITION high_detach;",
        ),
        (
            "0001_drop_after_write",
            "high_drop",
            "DROP TABLE high_drop;",
        ),
    ] {
        let statement = format!(
            "DO $$ BEGIN\n  CREATE TABLE {partition} PARTITION OF parts FOR VALUES FROM (20) TO (30);\n  INSERT INTO parts VALUES (21, 7);\n  {finish}\nEND $$;"
        );
        let qualified = format!("public.{partition}");
        assert_partition_capture_refused(
            &own,
            &db,
            &mut sent,
            &[Migration::new(migration, &[statement.as_str()])],
            PartitionRefusal {
                migration,
                line: "line 1",
                partition: &qualified,
                context: migration,
            },
        );
        assert!(
            !db.has_table(partition),
            "{migration}: expected {partition} absent after rollback"
        );
    }
}

#[test]
fn touched_partitions_detached_or_dropped_with_track_counts_off_are_refused() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    db.superuser().batch(&format!(
        "ALTER DATABASE {} SET track_counts = off",
        ident(&db.name)
    ));
    let guard = r#"DO $d$ BEGIN IF current_setting('track_counts') <> 'off' THEN RAISE EXCEPTION 'track_counts is %', current_setting('track_counts'); END IF; END $d$;"#;
    for (migration, partition, finish) in [
        (
            "0001_detach_after_write_off",
            "high_detach_off",
            "ALTER TABLE parts DETACH PARTITION high_detach_off;",
        ),
        (
            "0001_drop_after_write_off",
            "high_drop_off",
            "DROP TABLE high_drop_off;",
        ),
    ] {
        let block = format!(
            "DO $d$\nBEGIN\n  CREATE TABLE {partition} PARTITION OF parts FOR VALUES FROM (20) TO (30);\n  INSERT INTO parts VALUES (21, 7);\n  {finish}\nEND\n$d$;"
        );
        let qualified = format!("public.{partition}");
        assert_partition_capture_refused(
            &own,
            &db,
            &mut sent,
            &[Migration::new(migration, &[guard, block.as_str()])],
            PartitionRefusal {
                migration,
                line: "line 3",
                partition: &qualified,
                context: migration,
            },
        );
        assert!(
            !db.has_table(partition),
            "{migration}: expected {partition} absent after rollback"
        );
    }
}

#[test]
fn a_multi_level_partition_written_in_its_creating_statement_is_refused() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    let migration = "0001_multi_level_write";
    let block = r#"DO $$ BEGIN
  CREATE TABLE high PARTITION OF parts FOR VALUES FROM (20) TO (40) PARTITION BY RANGE (id);
  CREATE TABLE high_low PARTITION OF high FOR VALUES FROM (20) TO (30);
  INSERT INTO parts VALUES (21, 7);
END $$;"#;
    assert_partition_capture_refused(
        &own,
        &db,
        &mut sent,
        &[Migration::new(migration, &[block])],
        PartitionRefusal {
            migration,
            line: "line 1",
            partition: "public.high",
            context: "a multi-level partition written in its creating statement",
        },
    );
    assert!(
        !db.has_table("high") && !db.has_table("high_low"),
        "expected both new partitions rolled back"
    );
}

#[test]
fn multi_level_empty_partitions_created_by_do_take_capture_before_later_writes() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    let last = last_history_id(&db);
    let migration = "0001_multi_level_empty";
    let statements = [
        r#"DO $$ BEGIN
  CREATE TABLE high PARTITION OF parts FOR VALUES FROM (20) TO (40) PARTITION BY RANGE (id);
  CREATE TABLE high_low PARTITION OF high FOR VALUES FROM (20) TO (30);
END $$;"#,
        "INSERT INTO parts VALUES (21, 9);",
        "UPDATE high_low SET v = 10 WHERE id = 21;",
    ];
    send_later_ok(&own, &mut sent, &[Migration::new(migration, &statements)]);
    let rows: Vec<Value> = history_after(&db, last)
        .into_iter()
        .filter(|r| r["kind"] != "structure")
        .collect();
    assert_eq!(rows.len(), 2, "{rows:#?}");
    let change = || Change::by_migration(INSTALLER, migration).on("public", "parts");
    assert_change(
        &rows[0],
        &change().insert(json!({"id":21}), json!({"id":21,"v":9})),
        "insert after creating the empty multi-level partitions",
    );
    assert_change(
        &rows[1],
        &change().update(
            json!({"id":21}),
            json!({"id":21,"v":9}),
            json!({"id":21,"v":10}),
            json!(["v"]),
        ),
        "update after creating the empty multi-level partitions",
    );
    let residual_touch = db.superuser().value(
        "WITH RECURSIVE tree(oid) AS (
           SELECT 'public.parts'::regclass::oid
           UNION
           SELECT i.inhrelid FROM pg_inherits i JOIN tree ON i.inhparent = tree.oid
         )
         SELECT count(*)::text FROM pg_trigger t JOIN tree ON t.tgrelid = tree.oid
          WHERE NOT t.tgisinternal AND t.tgfoid = 'vm.capture_touch()'::regprocedure",
    );
    assert_eq!(
        residual_touch.as_deref(),
        Some("0"),
        "expected no persistent vm.capture_touch trigger on parts or its partitions after the migration"
    );
}

#[test]
fn dynamic_attach_of_a_table_with_history_is_refused_and_rolled_back() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    send_later_ok(
        &own,
        &mut sent,
        &[Migration::new(
            "0001_incoming",
            &["CREATE TABLE incoming (id int PRIMARY KEY, v int);"],
        )],
    );
    let request = execute(&own, "INSERT INTO incoming VALUES (21, 8)");
    let before = history(&db);
    assert_eq!(before.len(), 1, "{before:#?}");
    assert_eq!(before[0]["table_name"], "incoming");
    assert_eq!(before[0]["request"], json!(request));
    for (migration, statement) in [
        (
            "0002_dynamic_attach_history",
            r#"DO $$ BEGIN
  EXECUTE 'ALTER TABLE parts ATTACH PARTITION incoming FOR VALUES FROM (20) TO (30)';
END $$;"#,
        ),
        (
            "0003_dynamic_attach_write_detach",
            r#"DO $$ BEGIN
  EXECUTE 'ALTER TABLE parts ATTACH PARTITION incoming FOR VALUES FROM (20) TO (30)';
  UPDATE incoming SET v = 9 WHERE id = 21;
  EXECUTE 'ALTER TABLE parts DETACH PARTITION incoming';
END $$;"#,
        ),
    ] {
        assert_partition_capture_refused(
            &own,
            &db,
            &mut sent,
            &[Migration::new(migration, &[statement])],
            PartitionRefusal {
                migration,
                line: "line 1",
                partition: "public.incoming",
                context: migration,
            },
        );
        assert_eq!(
            db.superuser()
                .value(
                    "SELECT relispartition::text FROM pg_class WHERE oid = 'public.incoming'::regclass"
                )
                .as_deref(),
            Some("false"),
            "{migration}: expected incoming still an ordinary table"
        );
        assert_eq!(
            db.column("SELECT count(*)::text FROM incoming"),
            vec!["1".to_owned()],
            "{migration}: expected incoming's row kept"
        );
        assert_eq!(
            db.column("SELECT v::text FROM incoming WHERE id = 21"),
            vec!["8".to_owned()],
            "{migration}: expected incoming's row restored"
        );
    }
    assert_eq!(history(&db), before, "expected original history preserved");
}

#[test]
fn standalone_attach_of_a_table_with_history_is_allowed() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    send_later_ok(
        &own,
        &mut sent,
        &[Migration::new(
            "0001_incoming",
            &["CREATE TABLE incoming (id int PRIMARY KEY, v int);"],
        )],
    );
    execute(&own, "INSERT INTO incoming VALUES (21, 8)");
    let before = history(&db);
    assert_eq!(before.len(), 1, "{before:#?}");
    let migration = "0002_attach_history";
    send_later_ok(
        &own,
        &mut sent,
        &[Migration::new(
            migration,
            &["ALTER TABLE parts ATTACH PARTITION incoming FOR VALUES FROM (20) TO (30);"],
        )],
    );
    assert_eq!(
        db.superuser()
            .value(
                "SELECT relispartition::text FROM pg_class WHERE oid = 'public.incoming'::regclass"
            )
            .as_deref(),
        Some("true"),
        "expected incoming attached as a partition"
    );
    assert_eq!(
        db.column("SELECT count(*)::text FROM incoming"),
        vec!["1".to_owned()],
        "expected incoming's row kept"
    );
    let after = history(&db);
    assert_eq!(
        &after[..before.len()],
        &before[..],
        "expected incoming's earlier history preserved"
    );
    assert_eq!(
        after
            .iter()
            .filter(|r| r["table_name"] == "incoming" && r["kind"] == "insert")
            .count(),
        1,
        "expected incoming's earlier insert recorded once: {after:#?}"
    );
}

#[test]
fn partition_words_in_text_comments_and_identifiers_are_not_refused() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    let last = last_history_id(&db);
    let migration = "0001_benign";
    let block = r#"DO $d$
BEGIN
  PERFORM length('CREATE TABLE high PARTITION OF parts FOR VALUES FROM (20) TO (30); ALTER TABLE parts ATTACH PARTITION high FOR VALUES FROM (20) TO (30); UPDATE parts SET v = 99;');
  -- PARTITION OF high; ATTACH PARTITION high; UPDATE parts SET v = 99;
  UPDATE parts SET v = 8 WHERE id = 1;
END
$d$;"#;
    send_later_ok(
        &own,
        &mut sent,
        &[Migration::new(
            migration,
            &[
                r#"CREATE TABLE "PARTITION OF" ("ATTACH PARTITION" int, "UPDATE" int);"#,
                r#"INSERT INTO "PARTITION OF" VALUES (1, 2);"#,
                block,
            ],
        )],
    );
    let rows: Vec<Value> = history_after(&db, last)
        .into_iter()
        .filter(|r| r["kind"] != "structure")
        .collect();
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_change(
        &rows[0],
        &Change::by_migration(INSTALLER, migration)
            .on("public", "parts")
            .update(
                json!({"id":1}),
                json!({"id":1,"v":7}),
                json!({"id":1,"v":8}),
                json!(["v"]),
            ),
        "a DO block that only PERFORMs text and changes an existing captured table",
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
