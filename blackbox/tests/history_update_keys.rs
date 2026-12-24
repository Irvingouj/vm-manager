//! Which table supplies an update's key and which columns belong to it.

use blackbox::INSTALLER;
use blackbox::history::{APP, Change, assert_change, history, row_json, send_later, send_later_ok};
use blackbox::history_reading::write;
use blackbox::out_of_reach::{ON_UPDATE, assert_answer, failed, refused};
use blackbox::own_database::{Migration, Own, OwnDatabase, ident};
use blackbox::people::alice;
use serde_json::json;

const CREATE_CHILD: &str = "CREATE TABLE child (local_id int PRIMARY KEY) INHERITS (parent);";
const INSERT_CHILD: &str = "INSERT INTO child (id,v,local_id) VALUES (1,10,42);";
const CHILD: &str = "0001_child";

fn parent(own: &Own) -> (OwnDatabase, Vec<Migration>) {
    let sent = vec![Migration::new(
        "0000_parent",
        &["CREATE TABLE parent (id int PRIMARY KEY, v int);"],
    )];
    let db = own.install(APP, &sent);
    (db, sent)
}

fn assert_no_pending_pairs(db: &OwnDatabase) {
    let sql = db.superuser();
    let tables = db.column(
        "SELECT relname FROM pg_class WHERE relnamespace='vm'::regnamespace
        AND relkind='r' AND relname LIKE '%pair%'",
    );
    assert!(!tables.is_empty(), "expected the update pair storage in vm");
    for table in tables {
        assert_eq!(
            sql.value(&format!("SELECT count(*) FROM vm.{}", ident(&table)))
                .as_deref(),
            Some("0"),
            "unconsumed pairs in vm.{table}"
        );
    }
}

#[test]
fn a_parent_update_reaches_a_child_made_in_this_migration() {
    let own = Own::start();
    let (db, mut sent) = parent(&own);
    let child = Migration::new(
        CHILD,
        &[
            CREATE_CHILD,
            INSERT_CHILD,
            "UPDATE child SET v=11 WHERE local_id=42;",
            "UPDATE parent SET id=2, v=v+9 WHERE id=1;",
            "UPDATE child SET v=v+5 WHERE local_id=42;",
        ],
    );
    send_later_ok(&own, &mut sent, &[child]);
    assert_no_pending_pairs(&db);
    assert_eq!(
        row_json(&db, "child", "local_id=42"),
        json!({"id":2,"v":25,"local_id":42})
    );
    let changes = || {
        history(&db)
            .into_iter()
            .filter(|r| r["kind"] != "structure")
            .collect::<Vec<_>>()
    };
    let rows = changes();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_change(
        &rows[0],
        &Change::by_migration(INSTALLER, CHILD)
            .on("public", "parent")
            .update(
                json!({"id":1}),
                json!({"id":1,"v":11}),
                json!({"id":2,"v":20}),
                json!(["id", "v"]),
            ),
        "the parent update alone, projected onto the parent",
    );
    // The next direct update must capture only its own pair, with the
    // child's key and no pending image from the migration.
    let request = write(
        &own,
        APP,
        &alice(),
        "user",
        "UPDATE child SET v=26 WHERE local_id=42",
    );
    assert_no_pending_pairs(&db);
    let after = changes();
    assert_eq!(after.len(), 2);
    assert_eq!(after[0], rows[0]);
    assert_change(
        &after[1],
        &Change::by(&alice().id, "user", &request)
            .on("public", "child")
            .update(
                json!({"local_id":42}),
                json!({"id":2,"v":25,"local_id":42}),
                json!({"id":2,"v":26,"local_id":42}),
                json!(["v"]),
            ),
        "first direct update after migration",
    );
}

fn changing_new_child_capture_is_refused(event: i64) {
    let own = Own::start();
    let (db, mut sent) = parent(&own);
    let before = history(&db);
    // Resolve the real platform trigger after CREATE, without guessing its
    // name. STRICT makes absence (P0002) distinct from a capture refusal.
    let alter = |action: &str| {
        format!(
            "DO $$
        DECLARE target name;
        BEGIN
          SELECT t.tgname INTO STRICT target FROM pg_catalog.pg_trigger t
          JOIN pg_catalog.pg_proc p ON p.oid=t.tgfoid
          WHERE t.tgrelid='public.child'::regclass AND t.tgtype={event}
            AND p.pronamespace='vm'::regnamespace AND NOT t.tgisinternal;
          EXECUTE format('ALTER TABLE public.child {action} TRIGGER %I', target);
        END $$;"
        )
    };
    let attempt = Migration::new(
        CHILD,
        &[
            CREATE_CHILD,
            INSERT_CHILD,
            &alter("DISABLE"),
            &alter("ENABLE"),
        ],
    );
    let response = send_later(&own, &mut sent, &[attempt]);
    assert_answer(
        &response,
        const { &[failed("VM004"), refused("capture-changed")] },
        CHILD,
        None,
    );
    assert_eq!(
        db.superuser()
            .value("SELECT to_regclass('public.child') IS NULL")
            .as_deref(),
        Some("t")
    );
    assert_eq!(history(&db), before);
    let clean = Migration::new(
        CHILD,
        &[
            CREATE_CHILD,
            INSERT_CHILD,
            "UPDATE parent SET v=12 WHERE id=1;",
        ],
    );
    send_later_ok(&own, &mut sent, &[clean]);
    assert_eq!(
        row_json(&db, "child", "local_id=42"),
        json!({"id":1,"v":12,"local_id":42})
    );
    let rows: Vec<_> = history(&db)
        .into_iter()
        .filter(|r| r["kind"] != "structure")
        .collect();
    assert_eq!(rows.len(), 1);
    assert_change(
        &rows[0],
        &Change::by_migration(INSTALLER, CHILD)
            .on("public", "parent")
            .update(
                json!({"id":1}),
                json!({"id":1,"v":10}),
                json!({"id":1,"v":12}),
                json!(["v"]),
            ),
        "only the clean retry committed",
    );
    assert_no_pending_pairs(&db);
}

#[test]
fn a_new_childs_row_capture_cannot_be_disabled_then_restored() {
    changing_new_child_capture_is_refused(ON_UPDATE | 1);
}

#[test]
fn a_new_childs_statement_capture_cannot_be_disabled_then_restored() {
    changing_new_child_capture_is_refused(ON_UPDATE);
}
