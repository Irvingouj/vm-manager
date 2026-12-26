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
use blackbox::transactions::{Target, Txs, begin, execute_in, rollback, step};
use blackbox::vm::VmOptions;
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

fn parts_and_other() -> Migration {
    Migration::new(
        "0000_parts_and_other",
        &[
            "CREATE TABLE parts (id int PRIMARY KEY, v int) PARTITION BY RANGE (id);",
            "CREATE TABLE low PARTITION OF parts FOR VALUES FROM (0) TO (10);",
            "CREATE TABLE mid PARTITION OF parts FOR VALUES FROM (10) TO (20);",
            "INSERT INTO parts VALUES (1, 7);",
            "CREATE TABLE other (id int PRIMARY KEY, v int) PARTITION BY RANGE (id);",
            "CREATE TABLE other_low PARTITION OF other FOR VALUES FROM (0) TO (10);",
            "CREATE TABLE other_mid PARTITION OF other FOR VALUES FROM (10) TO (20);",
            "INSERT INTO other VALUES (1, 7);",
        ],
    )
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

fn assert_vm007(own: &Own, db: &OwnDatabase, actor: &str, sql: &str, table: &str, context: &str) {
    let before_database = db.fingerprint();
    let before_history = history(db);
    let (response, answer) = own.one(&alice(), APP, &own_execute(actor, sql));
    assert_eq!(
        answer["error"]["kind"], "database",
        "{context}: expected a database error, got {answer}"
    );
    assert_eq!(
        answer["error"]["code"], "VM007",
        "{context}: expected SQLSTATE VM007, got {answer}"
    );
    let message = answer["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase();
    let named = format!("public.{table}");
    assert!(
        message.contains(&named),
        "{context}: expected the message to name {named:?}, got {message:?}"
    );
    assert!(
        message.contains("partition"),
        "{context}: expected the message to mention the partition key, got {message:?}"
    );
    assert!(
        message.contains("delete") && message.contains("insert"),
        "{context}: expected the message to say to use separate DELETE and INSERT statements, got {message:?}"
    );
    let entry = own.entry_of(&response);
    assert_eq!(
        entry["operation"], "execute",
        "{context}: expected an execute Operation log entry, got {entry}"
    );
    assert_eq!(
        entry["outcome"], "failed",
        "{context}: expected a failed Operation log entry, got {entry}"
    );
    assert_eq!(
        entry["error"], "VM007",
        "{context}: expected the Operation log entry's error to be VM007, got {entry}"
    );
    assert_eq!(
        entry["application"], APP,
        "{context}: expected the Operation log entry's application, got {entry}"
    );
    assert_eq!(
        entry["actor"], actor,
        "{context}: expected the Operation log entry's actor, got {entry}"
    );
    assert_eq!(
        db.fingerprint(),
        before_database,
        "{context}: expected the refused move to roll back completely"
    );
    assert_eq!(
        history(db),
        before_history,
        "{context}: expected no Change history from the refused move"
    );
}

fn assert_migration_vm007_refused(
    own: &Own,
    db: &OwnDatabase,
    sent: &mut Vec<Migration>,
    more: &[Migration],
    migration: &str,
    table: &str,
    context: &str,
) {
    let before_database = db.fingerprint();
    let before_history = history(db);
    let before_versions = own.version_numbers(APP);
    let before_serving = own.serving(&alice(), APP);
    let response = send_later(own, sent, more);
    blackbox::assert_api_error(&response, 422, "migration-failed");
    let body = response.json();
    let error = &body["error"];
    assert_eq!(
        error["migration"].as_str(),
        Some(migration),
        "{context}: {error}"
    );
    assert_eq!(error["code"].as_str(), Some("VM007"), "{context}: {error}");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| !message.trim().is_empty()),
        "{context}: expected a message, got {error}"
    );
    let message = error["database_message"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase();
    let named = format!("public.{table}");
    assert!(
        message.contains(&named),
        "{context}: expected database_message to name {named:?}, got {message:?}"
    );
    assert!(
        message.contains("partition"),
        "{context}: expected database_message to mention the partition key, got {message:?}"
    );
    assert!(
        message.contains("delete") && message.contains("insert"),
        "{context}: expected database_message to say to use separate DELETE and INSERT statements, got {message:?}"
    );
    assert_eq!(
        db.fingerprint(),
        before_database,
        "{context}: expected nothing kept"
    );
    assert_eq!(
        history(db),
        before_history,
        "{context}: expected no Change history"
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
fn partitioned_writes_pair_in_place_updates_and_separate_delete_insert_for_a_move() {
    let own = Own::start();
    let db = own.install(APP, &partitions());
    let insert = execute(&own, "INSERT INTO parts VALUES (2, 3)");
    let update = execute(&own, "UPDATE parts SET v = 4 WHERE id = 2");
    assert_vm007(
        &own,
        &db,
        "user",
        "UPDATE parts SET id = 12, v = 5 WHERE id = 2",
        "parts",
        "a single-row partition move",
    );
    let delete = execute(&own, "DELETE FROM parts WHERE id = 2");
    let moved_insert = execute(&own, "INSERT INTO parts VALUES (12, 5)");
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
        "in-place update",
    );
    assert_change(
        &rows[2],
        &change(&delete).delete(key, second),
        "delete with the old key",
    );
    assert_change(
        &rows[3],
        &change(&moved_insert).insert(json!({"id":12}), third),
        "insert with the new key",
    );
}

#[test]
fn runtime_statement_naming_a_partition_records_under_that_partition() {
    let own = Own::start();
    let db = own.install(APP, &partitions());
    let request = execute(&own, "UPDATE low SET v = 8 WHERE id = 1");
    let rows = history(&db);
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_change(
        &rows[0],
        &Change::by(&alice().id, "user", &request)
            .on("public", "low")
            .update(
                json!({"id": 1}),
                json!({"id": 1, "v": 7}),
                json!({"id": 1, "v": 8}),
                json!(["v"]),
            ),
        "runtime statement naming a partition",
    );
}

#[test]
fn one_update_changing_every_key_within_its_partition_pairs_each_old_key_with_its_new_row() {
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
            new_id: 99,
            new_payload: 110,
        },
        MovedRow {
            old_id: 2,
            marker: 22,
            old_payload: 20,
            new_id: 98,
            new_payload: 120,
        },
        MovedRow {
            old_id: 101,
            marker: 33,
            old_payload: 30,
            new_id: 199,
            new_payload: 130,
        },
        MovedRow {
            old_id: 102,
            marker: 44,
            old_payload: 40,
            new_id: 198,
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
        "UPDATE moved SET id = CASE WHEN id < 100 THEN 100 ELSE 300 END - id, payload = payload + 100",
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
            "in-place partition update",
        );
    }
}

#[test]
fn a_partition_made_during_migration_captures_direct_changes_immediately() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    let migration = "0001_direct";
    send_later_ok(
        &own,
        &mut sent,
        &[Migration::new(
            migration,
            &[
                "CREATE TABLE high PARTITION OF parts FOR VALUES FROM (20) TO (30);",
                "INSERT INTO high VALUES (21, 7);",
                "UPDATE parts SET v = 8 WHERE id = 21;",
                "UPDATE high SET v = 9 WHERE id = 21;",
                "DELETE FROM parts WHERE id = 21;",
            ],
        )],
    );
    let rows = history(&db);
    assert_eq!(rows.len(), 4, "{rows:#?}");
    let change = || Change::by_migration(INSTALLER, migration).on("public", "parts");
    let first = json!({"id":21,"v":7});
    let second = json!({"id":21,"v":8});
    let third = json!({"id":21,"v":9});
    assert_change(
        &rows[0],
        &change().insert(json!({"id":21}), first.clone()),
        "direct leaf insert",
    );
    assert_change(
        &rows[1],
        &change().update(json!({"id":21}), first, second.clone(), json!(["v"])),
        "in-place update through the parent",
    );
    assert_change(
        &rows[2],
        &change().update(json!({"id":21}), second, third.clone(), json!(["v"])),
        "direct leaf update",
    );
    assert_change(
        &rows[3],
        &change().delete(json!({"id":21}), third),
        "delete through the parent",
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
            "direct update of the new partition",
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
        "direct update of the new leaf partition",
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
fn runtime_partition_moves_are_refused_with_vm007() {
    let own = Own::start();
    let db = own.install(
        APP,
        &[Migration::new(
            "0000_moves",
            &[
                "CREATE TABLE parts (id int PRIMARY KEY, v int) PARTITION BY RANGE (id);",
                "CREATE TABLE low PARTITION OF parts FOR VALUES FROM (0) TO (10);",
                "CREATE TABLE mid PARTITION OF parts FOR VALUES FROM (10) TO (20);",
                "INSERT INTO parts VALUES (1, 7);",
                "CREATE TABLE moved (id int PRIMARY KEY, marker int, payload int) PARTITION BY RANGE (id);",
                "CREATE TABLE moved_0 PARTITION OF moved FOR VALUES FROM (0) TO (100);",
                "CREATE TABLE moved_1 PARTITION OF moved FOR VALUES FROM (100) TO (200);",
                "CREATE TABLE moved_2 PARTITION OF moved FOR VALUES FROM (200) TO (300);",
                "CREATE TABLE moved_3 PARTITION OF moved FOR VALUES FROM (300) TO (400);",
                "INSERT INTO moved VALUES (1, 11, 10), (2, 22, 20), (101, 33, 30), (102, 44, 40);",
                "CREATE TABLE mixed (id int PRIMARY KEY, v int) PARTITION BY RANGE (id);",
                "CREATE TABLE mixed_low PARTITION OF mixed FOR VALUES FROM (0) TO (100);",
                "CREATE TABLE mixed_high PARTITION OF mixed FOR VALUES FROM (100) TO (200);",
                "INSERT INTO mixed VALUES (1, 10), (2, 20);",
            ],
        )],
    );
    execute(&own, "INSERT INTO parts VALUES (3, 9)");
    assert_vm007(
        &own,
        &db,
        "user",
        "UPDATE parts SET id = 12, v = 9 WHERE id = 1",
        "parts",
        "a single-row move",
    );
    execute(&own, "INSERT INTO moved VALUES (3, 55, 50)");
    assert_vm007(
        &own,
        &db,
        "application",
        "UPDATE moved SET id = CASE WHEN id < 100 THEN 200 ELSE 300 END + id % 100, payload = payload + 100 WHERE id IN (1, 2, 101, 102)",
        "moved",
        "a multi-row move that changes every key",
    );
    execute(&own, "INSERT INTO mixed VALUES (3, 30)");
    assert_vm007(
        &own,
        &db,
        "user",
        "UPDATE mixed SET id = CASE WHEN id = 2 THEN 150 ELSE id END, v = v + 1 WHERE id IN (1, 2)",
        "mixed",
        "a mixed in-place and moving update",
    );
}

#[test]
fn multi_level_partitioned_moves_are_refused_with_vm007() {
    let own = Own::start();
    let db = own.install(
        APP,
        &[Migration::new(
            "0000_deep",
            &[
                "CREATE TABLE deep (id int PRIMARY KEY, v int) PARTITION BY RANGE (id);",
                "CREATE TABLE deep_low PARTITION OF deep FOR VALUES FROM (0) TO (100);",
                "CREATE TABLE deep_high PARTITION OF deep FOR VALUES FROM (100) TO (200) PARTITION BY RANGE (id);",
                "CREATE TABLE deep_high_low PARTITION OF deep_high FOR VALUES FROM (100) TO (150);",
                "CREATE TABLE deep_high_high PARTITION OF deep_high FOR VALUES FROM (150) TO (200);",
                "INSERT INTO deep VALUES (10, 1), (110, 2), (160, 3);",
            ],
        )],
    );
    execute(&own, "UPDATE deep SET v = 9 WHERE id = 10");
    assert_vm007(
        &own,
        &db,
        "user",
        "UPDATE deep SET id = 120 WHERE id = 10",
        "deep",
        "a move through multiple partition levels",
    );
    assert_vm007(
        &own,
        &db,
        "application",
        "UPDATE deep SET id = 170 WHERE id = 110",
        "deep",
        "a move between subpartitions of one partitioned partition",
    );
}

#[test]
fn a_moving_update_refused_by_the_target_constraint_keeps_the_postgres_error() {
    let own = Own::start();
    let db = own.install(
        APP,
        &[Migration::new(
            "0000_parts",
            &[
                "CREATE TABLE parts (id int PRIMARY KEY, v int) PARTITION BY RANGE (id);",
                "CREATE TABLE low PARTITION OF parts FOR VALUES FROM (0) TO (10);",
                "CREATE TABLE high PARTITION OF parts FOR VALUES FROM (10) TO (20);",
            ],
        )],
    );
    execute(&own, "INSERT INTO parts VALUES (1, 10)");
    execute(&own, "INSERT INTO parts VALUES (12, 20)");
    let before_database = db.fingerprint();
    let before_history = history(&db);
    assert_eq!(before_history.len(), 2, "{before_history:#?}");
    let (response, answer) = own.one(
        &alice(),
        APP,
        &own_execute("user", "UPDATE parts SET id = 12 WHERE id = 1"),
    );
    assert_eq!(
        answer["error"]["kind"], "database",
        "expected a database error, got {answer}"
    );
    assert_eq!(
        answer["error"]["code"], "23505",
        "expected Postgres's unique violation, not VM007, got {answer}"
    );
    let entry = own.entry_of(&response);
    assert_eq!(entry["operation"], "execute", "{entry}");
    assert_eq!(entry["outcome"], "failed", "{entry}");
    assert_eq!(entry["error"], "23505", "{entry}");
    assert_eq!(entry["actor"], "user", "{entry}");
    assert_eq!(entry["application"], APP, "{entry}");
    assert_eq!(db.fingerprint(), before_database, "expected rows unchanged");
    assert_eq!(history(&db), before_history, "expected history unchanged");
    assert_eq!(
        db.column("SELECT v::text FROM parts WHERE id = 1"),
        vec!["10".to_owned()],
        "expected the moving row still at its old key"
    );
    assert_eq!(
        db.column("SELECT v::text FROM parts WHERE id = 12"),
        vec!["20".to_owned()],
        "expected the conflicting row still unchanged"
    );
}

#[test]
fn in_place_update_of_a_keyless_partitioned_table_pairs_old_and_new_images() {
    let own = Own::start();
    let db = own.install(
        APP,
        &[Migration::new(
            "0000_keyless_parts",
            &[
                "CREATE TABLE keyless_parts (k int, v text) PARTITION BY RANGE (k);",
                "CREATE TABLE kp_low PARTITION OF keyless_parts FOR VALUES FROM (0) TO (10);",
                "CREATE TABLE kp_high PARTITION OF keyless_parts FOR VALUES FROM (10) TO (20);",
                "INSERT INTO keyless_parts VALUES (1, 'a'), (2, 'b'), (11, 'c');",
            ],
        )],
    );
    let request = execute(&own, "UPDATE keyless_parts SET v = v || '!'");
    let mut rows = history(&db);
    assert_eq!(rows.len(), 3, "{rows:#?}");
    rows.sort_by_key(|r| r["old"]["k"].as_i64());
    let user = alice();
    for (k, old_v, new_v) in [(1, "a", "a!"), (2, "b", "b!"), (11, "c", "c!")] {
        let row = rows
            .iter()
            .find(|r| r["old"]["k"] == json!(k))
            .unwrap_or_else(|| panic!("expected a change for old k {k}: {rows:#?}"));
        assert_change(
            row,
            &Change::by(&user.id, "user", &request)
                .on("public", "keyless_parts")
                .update(
                    Value::Null,
                    json!({"k": k, "v": old_v}),
                    json!({"k": k, "v": new_v}),
                    json!(["v"]),
                ),
            "keyless partitioned in-place update",
        );
    }
}

#[test]
fn a_partition_key_change_that_stays_in_the_same_partition_is_an_ordinary_update() {
    let own = Own::start();
    let db = own.install(APP, &partitions());
    let request = execute(&own, "UPDATE parts SET id = 5, v = 8 WHERE id = 1");
    let rows = history(&db);
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert_change(
        &rows[0],
        &Change::by(&alice().id, "user", &request)
            .on("public", "parts")
            .update(
                json!({"id": 1}),
                json!({"id": 1, "v": 7}),
                json!({"id": 5, "v": 8}),
                json!(["id", "v"]),
            ),
        "partition-key change within one partition",
    );
}

#[test]
fn a_migration_partition_move_fails_with_vm007_and_rolls_back_the_version() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    execute(&own, "INSERT INTO parts VALUES (2, 8)");
    let safe = "CREATE TABLE earlier_schema (id int PRIMARY KEY);";
    let write = "INSERT INTO parts VALUES (3, 9);";
    let migration = "0002_move_in_migration";
    let database_before = db.fingerprint();
    let history_before = history(&db);
    let versions_before = own.version_numbers(APP);
    let serving_before = own.serving(&alice(), APP);
    let response = send_later(
        &own,
        &mut sent,
        &[
            Migration::new("0001_safe", &[safe, write]),
            Migration::new(
                migration,
                &["SELECT 1;", "UPDATE parts SET id = 12 WHERE id = 1;"],
            ),
        ],
    );
    blackbox::assert_api_error(&response, 422, "migration-failed");
    let body = response.json();
    let error = &body["error"];
    assert_eq!(error["migration"].as_str(), Some(migration), "{error}");
    assert_eq!(error["code"].as_str(), Some("VM007"), "{error}");
    assert!(
        error["message"]
            .as_str()
            .is_some_and(|message| !message.trim().is_empty()),
        "expected a message, got {error}"
    );
    let database_message = error["database_message"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase();
    assert!(
        database_message.contains("public.parts"),
        "expected database_message to name public.parts, got {database_message:?}"
    );
    assert!(
        database_message.contains("partition"),
        "expected database_message to mention the partition key, got {database_message:?}"
    );
    assert!(
        database_message.contains("delete") && database_message.contains("insert"),
        "expected database_message to say to use separate DELETE and INSERT statements, got {database_message:?}"
    );
    assert!(
        !db.has_table("earlier_schema"),
        "expected the earlier migration's table rolled back"
    );
    assert_eq!(db.fingerprint(), database_before, "expected nothing kept");
    assert_eq!(history(&db), history_before, "expected no Change history");
    assert_eq!(own.version_numbers(APP), versions_before);
    assert_eq!(
        own.api().application(APP)["serving_version"],
        json!(serving_before)
    );
    assert_eq!(own.serving(&alice(), APP), serving_before);
}

#[test]
fn a_partitioned_move_in_a_transaction_aborts_it_and_rolls_back_with_vm007() {
    let t = Txs::start_with_migrations(
        &VmOptions::new(),
        &[Migration::new(
            "0009_parts",
            &[
                "CREATE TABLE parts (id int PRIMARY KEY, v int) PARTITION BY RANGE (id);",
                "CREATE TABLE low PARTITION OF parts FOR VALUES FROM (0) TO (10);",
                "CREATE TABLE mid PARTITION OF parts FOR VALUES FROM (10) TO (20);",
                "INSERT INTO parts VALUES (1, 7), (2, 8);",
            ],
        )],
    );
    let seed = step(
        "execute",
        json!({ "own": true, "as": "user", "sql": "INSERT INTO parts VALUES (3, 9)" }),
    );
    let (_, seeded) = t.run(&alice(), APP, &[seed]);
    assert!(
        seeded[0]["ok"].is_object(),
        "expected the seed write to run, got {}",
        seeded[0]
    );
    let before = history(&t.own);
    assert_eq!(before.len(), 1, "{before:#?}");
    let (response, answers) = t.run(
        &alice(),
        APP,
        &[
            begin(Target::Own("user"), "write", "t"),
            execute_in("t", "UPDATE parts SET v = 10 WHERE id = 1"),
            execute_in("t", "UPDATE parts SET id = 12 WHERE id = 3"),
            execute_in("t", "SELECT 1"),
            rollback("t"),
        ],
    );
    assert!(
        answers[0]["ok"].is_object(),
        "expected the transaction to begin, got {}",
        answers[0]
    );
    assert!(
        answers[1]["ok"].is_object(),
        "expected the in-place update to run, got {}",
        answers[1]
    );
    assert_eq!(
        answers[2]["error"]["kind"], "database",
        "expected a database error for the move, got {}",
        answers[2]
    );
    assert_eq!(
        answers[2]["error"]["code"], "VM007",
        "expected VM007 for the move, got {}",
        answers[2]
    );
    let message = answers[2]["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase();
    assert!(message.contains("public.parts"), "{message:?}");
    assert!(message.contains("partition"), "{message:?}");
    assert!(
        message.contains("delete") && message.contains("insert"),
        "{message:?}"
    );
    assert_eq!(
        answers[3]["error"]["code"], "25P02",
        "expected the transaction aborted after VM007, got {}",
        answers[3]
    );
    assert!(
        answers[4]["ok"].is_object(),
        "expected the aborted transaction to roll back, got {}",
        answers[4]
    );
    let entries = t.entries_of(&response);
    let failed: Vec<&Value> = entries
        .iter()
        .filter(|entry| entry["error"] == "VM007")
        .collect();
    assert_eq!(
        failed.len(),
        1,
        "expected one VM007 entry, got {entries:#?}"
    );
    assert_eq!(failed[0]["operation"], "execute", "{}", failed[0]);
    assert_eq!(failed[0]["outcome"], "failed", "{}", failed[0]);
    assert_eq!(failed[0]["actor"], "user", "{}", failed[0]);
    assert_eq!(failed[0]["application"], APP, "{}", failed[0]);
    assert_eq!(
        t.own.column("SELECT v::text FROM parts WHERE id = 1"),
        vec!["7".to_owned()]
    );
    assert_eq!(
        t.own.column("SELECT id::text FROM parts WHERE id = 3"),
        vec!["3".to_owned()]
    );
    assert_eq!(
        history(&t.own),
        before,
        "expected only the seed history preserved"
    );
}

#[test]
fn an_empty_new_partition_does_not_hide_vm007_from_a_move_in_the_same_statement() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    let migration = "0001_empty_high_move";
    let block = r#"DO $$ BEGIN
  CREATE TABLE high PARTITION OF parts FOR VALUES FROM (20) TO (30);
  UPDATE parts SET id = 11 WHERE id = 1;
END $$;"#;
    assert_migration_vm007_refused(
        &own,
        &db,
        &mut sent,
        &[Migration::new(migration, &[block])],
        migration,
        "parts",
        "an empty new partition with a move between existing partitions",
    );
    assert!(!db.has_table("high"), "expected high rolled back");
    assert_eq!(
        db.column("SELECT v::text FROM parts WHERE id = 1"),
        vec!["7".to_owned()]
    );
}

#[test]
fn an_empty_new_partition_does_not_prevent_an_in_place_update_in_the_same_statement() {
    let own = Own::start();
    let mut sent = partitions();
    let db = own.install(APP, &sent);
    let last = last_history_id(&db);
    let migration = "0001_empty_high_in_place";
    let block = r#"DO $$ BEGIN
  CREATE TABLE high PARTITION OF parts FOR VALUES FROM (20) TO (30);
  UPDATE parts SET v = 9 WHERE id = 1;
END $$;"#;
    send_later_ok(&own, &mut sent, &[Migration::new(migration, &[block])]);
    assert!(
        db.has_table("high"),
        "expected the new empty partition kept"
    );
    assert_eq!(
        db.column("SELECT v::text FROM parts WHERE id = 1"),
        vec!["9".to_owned()]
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
                json!({"id": 1}),
                json!({"id": 1, "v": 7}),
                json!({"id": 1, "v": 9}),
                json!(["v"]),
            ),
        "in-place update with an unrelated empty new partition",
    );
}

#[test]
fn a_touched_new_partition_takes_precedence_over_a_move_in_the_same_statement() {
    let own = Own::start();
    let mut sent = vec![parts_and_other()];
    let db = own.install(APP, &sent);
    let migration = "0001_other_touched_and_move";
    let block = r#"DO $$ BEGIN
  CREATE TABLE other_high PARTITION OF other FOR VALUES FROM (20) TO (30);
  INSERT INTO other VALUES (21, 5);
  UPDATE parts SET id = 11 WHERE id = 1;
END $$;"#;
    assert_partition_capture_refused(
        &own,
        &db,
        &mut sent,
        &[Migration::new(migration, &[block])],
        PartitionRefusal {
            migration,
            line: "line 1",
            partition: "public.other_high",
            context: "touched new partition with a move in the same statement",
        },
    );
    assert!(
        !db.has_table("other_high"),
        "expected other_high rolled back"
    );
    assert_eq!(
        db.column("SELECT v::text FROM parts WHERE id = 1"),
        vec!["7".to_owned()]
    );
    assert_eq!(
        db.column("SELECT v::text FROM other WHERE id = 1"),
        vec!["7".to_owned()]
    );
}

#[test]
fn an_unrelated_untouched_new_partition_does_not_hide_vm007() {
    let own = Own::start();
    let mut sent = vec![parts_and_other()];
    let db = own.install(APP, &sent);
    let migration = "0001_other_empty_and_move";
    let block = r#"DO $$ BEGIN
  CREATE TABLE other_high PARTITION OF other FOR VALUES FROM (20) TO (30);
  UPDATE parts SET id = 11 WHERE id = 1;
END $$;"#;
    assert_migration_vm007_refused(
        &own,
        &db,
        &mut sent,
        &[Migration::new(migration, &[block])],
        migration,
        "parts",
        "an unrelated empty new partition with a move between existing partitions",
    );
    assert!(
        !db.has_table("other_high"),
        "expected other_high rolled back"
    );
    assert_eq!(
        db.column("SELECT v::text FROM parts WHERE id = 1"),
        vec!["7".to_owned()]
    );
}

#[test]
fn an_unrelated_existing_in_place_update_does_not_hide_vm007() {
    let own = Own::start();
    let mut sent = vec![parts_and_other()];
    let db = own.install(APP, &sent);
    let migration = "0001_other_update_and_move";
    let block = r#"DO $$ BEGIN
  UPDATE other SET v = v + 1 WHERE id = 1;
  UPDATE parts SET id = 11 WHERE id = 1;
END $$;"#;
    assert_migration_vm007_refused(
        &own,
        &db,
        &mut sent,
        &[Migration::new(migration, &[block])],
        migration,
        "parts",
        "an unrelated existing in-place update with a move between existing partitions",
    );
    assert_eq!(
        db.column("SELECT v::text FROM other WHERE id = 1"),
        vec!["7".to_owned()]
    );
    assert_eq!(
        db.column("SELECT v::text FROM parts WHERE id = 1"),
        vec!["7".to_owned()]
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
