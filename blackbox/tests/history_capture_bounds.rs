//! Change history before the first request, during a migration, and within
//! the statement time allowed for a single own database operation.

use std::time::{Duration, Instant};

use blackbox::history::{APP, NO_IDENTITY, history, platform_sql, send_later};
use blackbox::history_earlier::{CURRENT_FORM, Earlier, assert_form, with_programs};
use blackbox::limits;
use blackbox::out_of_reach::{assert_answer, failed, start};
use blackbox::own_database::{Migration, Own, assert_ok, own_query};
use blackbox::people::alice;
use blackbox::scenario::assert_limit;
use blackbox::vm::VmOptions;

#[test]
fn startup_installs_capture_on_a_real_pre_capture_database_without_migrations() {
    const BEFORE_CAPTURE: Earlier = Earlier {
        commit: "68c44ae63ee6d9558ae88dda0cc59df9edde0092",
        package: "vm",
    };
    with_programs(
        "startup_installs_capture_on_a_real_pre_capture_database_without_migrations",
        &BEFORE_CAPTURE,
        |programs| {
            programs.use_earlier();
            let earlier = start();
            let db = earlier.install(APP, &[]);
            let admin = platform_sql(&db);
            assert_eq!(
                admin.batch(
                    "SELECT a.name FROM applications a JOIN own_databases d
                     ON d.application_id=a.id WHERE d.ready",
                ),
                [vec![Some(APP.to_owned())]]
            );
            let sql = db.superuser();
            let schema_count = || sql.value("SELECT count(*) FROM pg_namespace WHERE nspname='vm'");
            assert_eq!(schema_count().as_deref(), Some("0"));
            let platform = earlier.vm.platform().clone();
            drop(earlier);

            // Check the same database through the existing observer before
            // any request can initialize capture on first use.
            programs.use_current();
            let _current = Own::start_with(&VmOptions::new().platform(&platform));
            assert_eq!(schema_count().as_deref(), Some("1"));
            assert_eq!(
                sql.value(
                    "SELECT count(*) FROM pg_proc WHERE oid=to_regprocedure('vm.capture()')
                     AND prorettype='trigger'::regtype",
                )
                .as_deref(),
                Some("1")
            );
            assert_form(&db, CURRENT_FORM);
        },
    );
}

#[test]
fn a_ready_database_without_vm_has_capture_as_soon_as_the_program_listens() {
    let own = Own::start();
    // No migration ledger to lose when recreating the pre-capture database.
    let db = own.install(APP, &[]);
    assert_form(&db, CURRENT_FORM);
    let platform = own.vm.platform().clone();
    drop(own);

    // Reproduce the earlier form while stopped. Keep this connection open
    // so the first check on restart needs no connection setup or API call.
    let sql = db.superuser();
    sql.batch(&format!(
        "DROP SCHEMA vm CASCADE;
         SET ROLE \"{}\";
         CREATE TABLE items (id int PRIMARY KEY);
         INSERT INTO items VALUES (7);
         RESET ROLE;",
        db.owner
    ));
    let admin = platform_sql(&db);
    assert_eq!(
        admin.value("UPDATE own_databases SET form = DEFAULT WHERE ready RETURNING form"),
        Some("1".to_owned())
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM pg_namespace WHERE nspname = 'vm'"),
        Some("0".to_owned())
    );
    let _restarted = Own::start_with(&VmOptions::new().platform(&platform));
    assert_eq!(
        sql.value("SELECT count(*) FROM pg_namespace WHERE nspname = 'vm'"),
        Some("1".to_owned())
    );
    assert_form(&db, CURRENT_FORM);
    let refused = sql
        .try_coded("UPDATE items SET id = 8 WHERE id = 7")
        .expect_err("capture must already refuse a write without identity");
    assert_eq!(refused.code, NO_IDENTITY);
    assert_eq!(sql.value("SELECT id FROM items"), Some("7".to_owned()));
}

#[test]
fn the_transaction_key_and_the_query_share_one_statement_budget() {
    let own = Own::start();
    let db = own.install(
        APP,
        &[Migration::new(
            "0000_items",
            &["CREATE TABLE items (id int);"],
        )],
    );
    limits::set(&own.vm, "statement-time", 2);
    let slow = own_query("user", "SELECT pg_sleep(1.4)");
    let (_, alone) = own.one(&alice(), APP, &slow);
    assert_ok(&alone, "the query alone fits in two seconds");

    // Interpose a delay in this disposable database only. Preserve the
    // real result (including its type) without reading any function body.
    db.rows(
        "DO $$ BEGIN
        ALTER FUNCTION vm.transaction_key() RENAME TO original_transaction_key;
        EXECUTE format('CREATE FUNCTION vm.transaction_key() RETURNS %s LANGUAGE sql AS
            $body$ SELECT pg_sleep(1.4); SELECT * FROM vm.original_transaction_key(); $body$',
            pg_get_function_result('vm.original_transaction_key()'::regprocedure));
    END $$;",
    );
    let start = Instant::now();
    let (_, quick) = own.one(&alice(), APP, &own_query("user", "SELECT 1"));
    assert_ok(&quick, "the delayed key alone fits in two seconds");
    assert!(
        start.elapsed() >= Duration::from_millis(1400),
        "the test delay was bypassed"
    );
    let (_, combined) = own.one(&alice(), APP, &slow);
    assert_limit(
        &combined,
        "time",
        "1.4 seconds for the key leaves less than 1.4 seconds for SQL",
    );
}

#[test]
fn restoring_new_partition_triggers_in_the_same_migration_still_fails() {
    let own = Own::start();
    let mut sent = vec![Migration::new(
        "0000_parts",
        &["CREATE TABLE parts (id int PRIMARY KEY) PARTITION BY RANGE (id);"],
    )];
    let db = own.install(APP, &sent);
    let migration = "0001_tamper";
    let response = send_later(
        &own,
        &mut sent,
        &[Migration::new(
            migration,
            &[
                "CREATE TABLE high PARTITION OF parts FOR VALUES FROM (20) TO (30);",
                "DO $$ BEGIN
            ALTER TABLE high DISABLE TRIGGER USER;
            INSERT INTO high VALUES (21);
            ALTER TABLE high ENABLE TRIGGER USER;
        END $$;",
            ],
        )],
    );
    assert_answer(&response, const { &[failed("VM004")] }, migration, None);
    assert_eq!(db.column("SELECT to_regclass('public.high')"), ["NULL"]);
    assert!(history(&db).is_empty());
}
