//! Own database transaction identity, observed through the Application and
//! its migrations. No observation requests an xid from Postgres.

use blackbox::INSTALLER;
use blackbox::history::{APP, Change, assert_change, history, send_later_ok};
use blackbox::own_database::{Migration, Own, assert_ok, own_execute, own_query};
use blackbox::people::alice;
use blackbox::transactions::{
    Target, Txs, assert_began, assert_ended, begin, commit, execute_in, query_in,
};
use blackbox::vm::VmOptions;
use serde_json::{Value, json};

fn observations() -> Migration {
    Migration::new("0004_observations", &[
        "CREATE TABLE observed (id int PRIMARY KEY);",
        // Check assignment *before* calling transaction_key. In particular,
        // calling pg_current_xact_id() here would hide missing setup.
        "CREATE FUNCTION observed_key() RETURNS text LANGUAGE plpgsql AS $$
        DECLARE
            assigned xid8 := pg_current_xact_id_if_assigned();
            reading boolean := current_setting('transaction_read_only')::boolean;
            observed text;
            vxid text;
            started text := (extract(epoch FROM transaction_timestamp()) * 1000000)::bigint::text;
        BEGIN
            IF NOT reading AND assigned IS NULL THEN
                RAISE EXCEPTION 'no xid8 at entry to a read-write statement';
            END IF;
            observed := vm.transaction_key();
            IF observed IS NULL OR split_part(observed, '/', 1) <> pg_backend_pid()::text
               OR split_part(observed, '/', -1) <> started THEN
                RAISE EXCEPTION 'wrong backend or transaction start';
            END IF;
            IF reading THEN
                SELECT virtualtransaction INTO STRICT vxid FROM pg_locks
                 WHERE pid = pg_backend_pid() AND locktype = 'virtualxid' AND granted;
                IF assigned IS NOT NULL OR pg_current_xact_id_if_assigned() IS NOT NULL
                   OR observed <> pg_backend_pid() || '/' || vxid || '/' || started THEN
                    RAISE EXCEPTION 'expected only a virtual transaction id';
                END IF;
            ELSE
                IF pg_current_xact_id_if_assigned() IS DISTINCT FROM assigned
                   OR (assigned::text = ANY(regexp_split_to_array(
                       substring(observed FROM '^[0-9]+/(.*)/[0-9]+$'), '[^0-9]+'))) IS NOT TRUE THEN
                    RAISE EXCEPTION 'transaction key does not identify the assigned xid8';
                END IF;
            END IF;
            RETURN observed;
        END $$;",
        // PL/pgSQL's exception block runs in a subtransaction. Its insert
        // forces a child xid before we inspect the top-level id again.
        "CREATE FUNCTION nested_observation() RETURNS text LANGUAGE plpgsql AS $$
        DECLARE original text := observed_key();
        BEGIN
            BEGIN
                IF NOT current_setting('transaction_read_only')::boolean THEN
                    INSERT INTO observed VALUES (99);
                END IF;
                IF observed_key() IS DISTINCT FROM original THEN
                    RAISE EXCEPTION 'transaction key changed in subtransaction';
                END IF;
                RAISE SQLSTATE 'Z0001';
            EXCEPTION WHEN SQLSTATE 'Z0001' THEN NULL;
            END;
            IF observed_key() IS DISTINCT FROM original THEN
                RAISE EXCEPTION 'transaction key changed after rollback';
            END IF;
            RETURN original;
        END $$;",
    ])
}

fn observed(answer: &Value, mode: &str) -> String {
    assert_ok(answer, mode);
    let row = &answer["ok"]["rows"][0];
    assert_eq!(row[0], mode, "{answer}");
    row[1].as_str().expect("transaction key").to_owned()
}

const FIRST: &str = "SELECT current_setting('transaction_read_only'), observed_key()";
const NESTED: &str = "SELECT current_setting('transaction_read_only'), nested_observation()";

#[test]
fn read_only_operations_keep_only_a_virtual_id_across_calls_and_rollback() {
    let own = Own::start();
    let db = own.install(APP, &[observations()]);
    let (_, answer) = own.one(&alice(), APP, &own_query("user", NESTED));
    observed(&answer, "on");
    assert!(history(&db).is_empty());

    let txs = Txs::start_with_migrations(&VmOptions::new(), &[observations()]);
    let (_, answers) = txs.run(
        &alice(),
        APP,
        &[
            begin(Target::Own("user"), "read", "r"),
            query_in("r", FIRST),
            query_in("r", NESTED),
            commit("r"),
        ],
    );
    assert_began(&answers[0], "read-only begin");
    assert_eq!(observed(&answers[1], "on"), observed(&answers[2], "on"));
    assert_ended(&answers[3], "read-only commit");
}

#[test]
fn an_execute_that_writes_nothing_already_has_its_xid8() {
    let own = Own::start();
    let db = own.install(APP, &[observations()]);
    let (_, answer) = own.one(&alice(), APP, &own_execute("user", FIRST));
    observed(&answer, "off");
    assert!(history(&db).is_empty());
}

#[test]
fn explicit_write_keeps_the_setup_xid8_through_nested_writes_and_rollback() {
    let txs = Txs::start_with_migrations(&VmOptions::new(), &[observations()]);
    let user = alice();
    let (response, answers) = txs.run(
        &user,
        APP,
        &[
            begin(Target::Own("application"), "write", "w"),
            query_in("w", FIRST),
            execute_in("w", NESTED),
            execute_in("w", "INSERT INTO observed VALUES (7)"),
            query_in("w", FIRST),
            commit("w"),
        ],
    );
    assert_began(&answers[0], "write begin");
    let first = observed(&answers[1], "off");
    assert_eq!(observed(&answers[2], "off"), first);
    assert_ok(&answers[3], "write after rollback");
    assert_eq!(observed(&answers[4], "off"), first);
    assert_ended(&answers[5], "write commit");
    let rows = history(&txs.own);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_change(
        &rows[0],
        &Change::by(&user.id, "application", &response.request_id())
            .on("public", "observed")
            .insert(json!({"id":7}), json!({"id":7})),
        "only the committed insert",
    );
}

#[test]
fn a_migration_keeps_one_xid8_and_its_attribution_across_statements() {
    let own = Own::start();
    let mut sent = vec![observations()];
    let db = own.install(APP, &sent);
    let name = "0005_observe_migration";
    send_later_ok(
        &own,
        &mut sent,
        &[Migration::new(
            name,
            &[
                "SELECT set_config('probe.first_key', observed_key(), true);",
                "INSERT INTO observed VALUES (8);",
                "DO $$ BEGIN
            IF nested_observation() IS DISTINCT FROM current_setting('probe.first_key') THEN
                RAISE EXCEPTION 'migration changed transaction keys';
            END IF;
        END $$;",
            ],
        )],
    );
    let rows = history(&db);
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_change(
        &rows[0],
        &Change::by_migration(INSTALLER, name)
            .on("public", "observed")
            .insert(json!({"id":8}), json!({"id":8})),
        "the migration's committed insert",
    );
}
