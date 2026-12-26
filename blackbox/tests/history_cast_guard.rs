//! The `VM003` cast guard at the capture points, recovery after dropping a
//! refused cast, and permitted/refused cast coexistence (CONTRACT.md, "The
//! capture itself" and "A rewrite records each row it changed").

use serde_json::{Value, json};

use blackbox::history::{
    APP, changed_columns, history, keyed_by, outbox_count, send_later, table_rows,
};
use blackbox::history_reading::write;
use blackbox::out_of_reach::{assert_answer, failed, refused, start};
use blackbox::own_database::{Migration, Own, OwnDatabase, assert_did_not_run, ident, own_execute};
use blackbox::people::alice;

// VM003 guard correctness, recovery, and allowed/refused cast coexistence.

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

fn create_refused_jsonb_cast(db: &OwnDatabase) {
    as_owner(
        db,
        r#"CREATE OR REPLACE FUNCTION public."mood_bad_jsonb"(m public."mood_bad") RETURNS jsonb LANGUAGE sql AS $f$
               SELECT pg_catalog.to_jsonb(m::text)
           $f$;
           CREATE CAST (public."mood_bad" AS jsonb) WITH FUNCTION public."mood_bad_jsonb"(public."mood_bad");"#,
    );
}

fn drop_refused_jsonb_cast(db: &OwnDatabase) {
    db.superuser()
        .batch(r#"DROP CAST (public."mood_bad" AS jsonb)"#);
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
fn refused_json_cast_refuses_capture_points_and_recovers() {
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
    let part_update = write(
        &own,
        APP,
        &alice(),
        "user",
        "UPDATE parts SET v = 51 WHERE id = 5",
    );
    let after = history(&db);
    assert_eq!(after.len(), history_before.len() + 4);
    assert_eq!(&after[..history_before.len()], &history_before[..]);
    assert_eq!(keyed_by(&after, &insert)["kind"], "insert");
    assert_eq!(changed_columns(keyed_by(&after, &update)), ["n"]);
    assert_eq!(keyed_by(&after, &delete)["kind"], "delete");
    let updated_part = keyed_by(&after, &part_update);
    assert_eq!(updated_part["kind"], "update");
    assert_eq!(updated_part["key"], json!({"id": 5}));
    assert_eq!(updated_part["old"], json!({"id": 5, "v": 50}));
    assert_eq!(updated_part["new"], json!({"id": 5, "v": 51}));
    assert_eq!(changed_columns(updated_part), ["v"]);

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
fn refused_jsonb_cast_refuses_writes_and_recovers() {
    let (own, db, _sent) = guard_fixture();
    let rows_before = guard_rows(&db);
    let history_before = history(&db);
    assert_eq!(history_before.len(), 4);
    create_refused_jsonb_cast(&db);
    for (actor, sql) in [
        (
            "user",
            "INSERT INTO items (id, label, n) VALUES (3, 'three', 30)",
        ),
        ("application", "UPDATE items SET n = 11 WHERE id = 1"),
        ("user", "DELETE FROM items WHERE id = 2"),
        ("application", "UPDATE parts SET id = 50 WHERE id = 5"),
    ] {
        assert_vm003(&own, actor, sql);
    }
    assert_eq!(
        guard_rows(&db),
        rows_before,
        "refused jsonb writes must leave rows unchanged"
    );
    assert_eq!(
        history(&db),
        history_before,
        "refused jsonb writes must leave no Change history"
    );
    assert_eq!(outbox_count(&db), 0);

    drop_refused_jsonb_cast(&db);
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
    let after = history(&db);
    assert_eq!(after.len(), history_before.len() + 2);
    assert_eq!(&after[..history_before.len()], &history_before[..]);
    assert_eq!(keyed_by(&after, &insert)["kind"], "insert");
    assert_eq!(changed_columns(keyed_by(&after, &update)), ["n"]);
}

#[test]
fn permitted_json_cast_allows_capture_points() {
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
    let part_update = write(
        &own,
        APP,
        &alice(),
        "user",
        "UPDATE parts SET v = 51 WHERE id = 5",
    );
    let rows = history(&db);
    assert_eq!(rows.len(), 8);
    assert_eq!(keyed_by(&rows, &insert)["kind"], "insert");
    assert_eq!(changed_columns(keyed_by(&rows, &update)), ["n"]);
    assert_eq!(keyed_by(&rows, &delete)["kind"], "delete");
    let updated_part = keyed_by(&rows, &part_update);
    assert_eq!(updated_part["kind"], "update");
    assert_eq!(updated_part["key"], json!({"id": 5}));
    assert_eq!(updated_part["old"], json!({"id": 5, "v": 50}));
    assert_eq!(updated_part["new"], json!({"id": 5, "v": 51}));
    assert_eq!(changed_columns(updated_part), ["v"]);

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
            changed_columns(row).contains(&"n"),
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
fn refused_cast_with_permitted_cast_fails_then_recovers() {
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
