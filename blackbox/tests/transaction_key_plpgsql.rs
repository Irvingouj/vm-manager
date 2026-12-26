//! The installed `vm.transaction_key()` function and the transaction keys it
//! produces (CONTRACT.md, "Identity and Change history in the own database:
//! Identity", "The transaction key function").

use std::time::Duration;

use blackbox::history::APP;
use blackbox::out_of_reach::platform_role;
use blackbox::own_database::{Migration, Own, assert_ok, literal, own_execute, own_query};
use blackbox::people::{administrator, alice};
use blackbox::sql::DbError;
use blackbox::transactions::{Target, Txs, begin, commit, execute_in, query_in};
use serde_json::{Value, json};

/// The read-only transaction facts row: no xid8, the backend's virtual
/// transaction id and the transaction timestamp in microseconds.
const READ_ONLY_TRANSACTION_FACTS: &str = "SELECT (pg_catalog.pg_current_xact_id_if_assigned() IS NULL)::text, pg_catalog.pg_backend_pid()::text, (SELECT l.virtualtransaction FROM pg_catalog.pg_locks l WHERE l.locktype = 'virtualxid' AND l.pid = pg_catalog.pg_backend_pid() AND l.virtualxid = l.virtualtransaction AND l.granted LIMIT 1), ((EXTRACT(epoch FROM pg_catalog.transaction_timestamp()) * 1000000)::bigint)::text";

/// The read-write transaction facts row: the assigned top-level xid8, the
/// backend pid and the transaction timestamp in microseconds.
const READ_WRITE_TRANSACTION_FACTS: &str = "SELECT pg_catalog.pg_current_xact_id_if_assigned()::text, pg_catalog.pg_backend_pid()::text, ((EXTRACT(epoch FROM pg_catalog.transaction_timestamp()) * 1000000)::bigint)::text";

/// The statements as the harness's SQL runner takes them.
fn owned_statements(statements: &[&str]) -> Vec<String> {
    statements
        .iter()
        .map(|statement| (*statement).to_owned())
        .collect()
}

/// One text cell of rows from the harness's own SQL client: a missing row,
/// a missing column and SQL NULL each fail with their own context, while
/// empty text (`Some("")`) is returned as it is.
fn cell_text<'a>(
    context: &str,
    rows: &'a [Vec<Option<String>>],
    row: usize,
    column: usize,
) -> &'a str {
    let found = rows.get(row).unwrap_or_else(|| {
        panic!(
            "{context}: missing row {row} (the result has {} rows)",
            rows.len()
        )
    });
    let value = found.get(column).unwrap_or_else(|| {
        panic!(
            "{context}: row {row} has no column {column} (the row has {} columns)",
            found.len()
        )
    });
    match value {
        Some(text) => text.as_str(),
        None => panic!("{context}: row {row} column {column} is SQL NULL, expected text"),
    }
}

/// One text cell of a statement result: a missing result, a failed
/// statement, a missing row, a missing column and SQL NULL are each named
/// apart, and empty text is allowed.
fn statement_cell_text<'a>(
    context: &str,
    results: &'a [Result<Vec<Vec<Option<String>>>, DbError>],
    statement: usize,
    row: usize,
    column: usize,
) -> &'a str {
    let result = results.get(statement).unwrap_or_else(|| {
        panic!(
            "{context}: missing result for statement {statement} (the run has {} results)",
            results.len()
        )
    });
    let rows = result
        .as_ref()
        .unwrap_or_else(|error| panic!("{context}: statement {statement} failed: {error}"));
    cell_text(
        &format!("{context}: statement {statement}"),
        rows,
        row,
        column,
    )
}

/// Fails unless `answer` holds exactly one identity row for `user_id` and
/// `request_id`, keeping the whole context on every field assertion.
fn assert_identity_row(answer: &Value, user_id: &str, request_id: &str, context: &str) {
    let rows = answer["ok"]["rows"].as_array().unwrap_or_else(|| {
        panic!("{context}: expected `ok.rows` to be an array of one identity row, got {answer}")
    });
    let [row] = rows.as_slice() else {
        panic!(
            "{context}: expected exactly one identity row in `ok.rows`, got {} in {answer}",
            rows.len()
        );
    };
    assert_eq!(row[0], json!(user_id), "{context}");
    assert_eq!(row[1], json!(APP), "{context}");
    assert_eq!(row[2], json!("user"), "{context}");
    assert_eq!(row[3], json!(request_id), "{context}");
}

#[test]
fn installed_transaction_key_is_plpgsql_volatile_parallel_unsafe_with_fixed_search_path_and_grants()
{
    let own = Own::start();
    let db = own.install(APP, &[]);
    let platform = platform_role(&db);
    let sql = db.superuser();

    let rows = db.rows(
        "SELECT pg_get_function_identity_arguments(p.oid),
                p.pronargs::text,
                p.prorettype::regtype::text,
                l.lanname,
                p.provolatile::text,
                p.proparallel::text,
                p.prosecdef::text,
                coalesce(array_to_string(p.proconfig, ';'), ''),
                pg_get_userbyid(p.proowner),
                (p.proacl IS NULL)::text
           FROM pg_proc p
           JOIN pg_language l ON l.oid = p.prolang
           JOIN pg_namespace n ON n.oid = p.pronamespace
          WHERE n.nspname = 'vm' AND p.proname = 'transaction_key'",
    );
    assert_eq!(rows.len(), 1, "expected one catalog row: {rows:?}");
    const CATALOG: &str = "transaction_key catalog function";
    assert_eq!(
        cell_text(CATALOG, &rows, 0, 0),
        "",
        "expected no identity arguments"
    );
    assert_eq!(
        cell_text(CATALOG, &rows, 0, 1),
        "0",
        "expected zero arguments"
    );
    assert_eq!(
        cell_text(CATALOG, &rows, 0, 2),
        "text",
        "expected return type text"
    );
    assert_eq!(
        cell_text(CATALOG, &rows, 0, 3),
        "plpgsql",
        "expected vm.transaction_key() to be a PL/pgSQL function (prolang = plpgsql)"
    );
    assert_eq!(cell_text(CATALOG, &rows, 0, 4), "v", "expected VOLATILE");
    assert_eq!(
        cell_text(CATALOG, &rows, 0, 5),
        "u",
        "expected PARALLEL UNSAFE"
    );
    assert_eq!(
        cell_text(CATALOG, &rows, 0, 6),
        "false",
        "expected security invoker (prosecdef = false)"
    );
    assert_eq!(
        cell_text(CATALOG, &rows, 0, 7),
        "search_path=pg_catalog, pg_temp",
        "expected the fixed search_path"
    );
    assert_eq!(
        cell_text(CATALOG, &rows, 0, 8),
        platform,
        "expected the own database's platform role to own the function"
    );
    assert_eq!(
        cell_text(CATALOG, &rows, 0, 9),
        "false",
        "expected an explicit ACL rather than the default PUBLIC grant"
    );

    let acl_rows = db.rows(
        "SELECT coalesce(r.rolname, 'PUBLIC') || ':' || a.privilege_type
                || ':' || pg_get_userbyid(a.grantor) || ':' || a.is_grantable::text
           FROM pg_proc p,
                LATERAL aclexplode(p.proacl) a
           LEFT JOIN pg_roles r ON r.oid = a.grantee
          WHERE p.oid = 'vm.transaction_key()'::regprocedure",
    );
    let mut acl: Vec<&str> = (0..acl_rows.len())
        .map(|index| cell_text("transaction_key ACL", &acl_rows, index, 0))
        .collect();
    acl.sort();
    let mut expected = vec![
        format!("{platform}:EXECUTE:{platform}:false"),
        format!("{}:EXECUTE:{platform}:false", db.runtime),
        format!("{}:EXECUTE:{platform}:false", db.owner),
    ];
    expected.sort();
    assert_eq!(
        acl, expected,
        "expected EXECUTE for platform, runtime and owner, not PUBLIC"
    );

    let privilege = |role: &str| -> String {
        let rows = sql.batch(&format!(
            "SELECT pg_catalog.has_function_privilege({}, 'vm.transaction_key()', 'EXECUTE')::text",
            literal(role)
        ));
        cell_text(&format!("EXECUTE privilege of {role}"), &rows, 0, 0).to_owned()
    };
    assert_eq!(privilege(&db.runtime), "true", "expected runtime EXECUTE");
    assert_eq!(privilege(&db.owner), "true", "expected owner EXECUTE");
    assert_eq!(
        privilege(&platform),
        "true",
        "expected function owner EXECUTE"
    );
    assert_eq!(
        privilege("public"),
        "false",
        "expected PUBLIC to have no EXECUTE"
    );
}

#[test]
fn read_write_and_read_only_keys_are_exact_and_follow_each_transactions_mode() {
    let migrations = [Migration::new(
        "0000_transaction_key_shadow",
        &[
            "CREATE SCHEMA shadow;",
            "CREATE FUNCTION shadow.pg_backend_pid() RETURNS integer LANGUAGE sql AS $$ SELECT -1 $$;",
            "CREATE FUNCTION shadow.transaction_timestamp() RETURNS timestamp with time zone LANGUAGE sql AS $$ SELECT '2000-01-01 00:00:00+00'::timestamp with time zone $$;",
            "CREATE FUNCTION shadow.current_setting(text) RETURNS text LANGUAGE sql AS $$ SELECT 'forged'::text $$;",
        ],
    )];
    let own = Own::start();
    let db = own.install(APP, &migrations);

    let statements = owned_statements(&[
        "BEGIN ISOLATION LEVEL READ COMMITTED READ WRITE",
        "SELECT (pg_catalog.pg_current_xact_id_if_assigned() IS NULL)::text",
        "SELECT vm.transaction_key()",
        READ_WRITE_TRANSACTION_FACTS,
        "ROLLBACK",
    ]);
    let results = db.as_runtime(&statements);
    assert_eq!(
        statement_cell_text("read-write", &results, 1, 0, 0),
        "true",
        "expected no xid8 immediately after the begin"
    );
    let rw_key = statement_cell_text("read-write", &results, 2, 0, 0);
    let xid = statement_cell_text("read-write", &results, 3, 0, 0);
    let pid = statement_cell_text("read-write", &results, 3, 0, 1);
    let stamp = statement_cell_text("read-write", &results, 3, 0, 2);
    assert!(
        !xid.is_empty(),
        "expected vm.transaction_key() to assign the top-level xid8"
    );
    assert_eq!(
        rw_key,
        format!("{pid}/{xid}/{stamp}"),
        "read-write key must be pid/top-level xid8/transaction timestamp in microseconds"
    );

    let statements = owned_statements(&[
        "BEGIN ISOLATION LEVEL READ COMMITTED READ ONLY",
        "SELECT (pg_catalog.pg_current_xact_id_if_assigned() IS NULL)::text",
        "SELECT vm.transaction_key()",
        READ_ONLY_TRANSACTION_FACTS,
        "ROLLBACK",
    ]);
    let results = db.as_runtime(&statements);
    assert_eq!(
        statement_cell_text("read-only", &results, 1, 0, 0),
        "true",
        "expected no xid8 after the read-only begin"
    );
    let ro_key = statement_cell_text("read-only", &results, 2, 0, 0);
    let still_no_xid = statement_cell_text("read-only", &results, 3, 0, 0);
    let pid = statement_cell_text("read-only", &results, 3, 0, 1);
    let vxid = statement_cell_text("read-only", &results, 3, 0, 2);
    let stamp = statement_cell_text("read-only", &results, 3, 0, 3);
    assert_eq!(still_no_xid, "true", "read-only call must assign no xid");
    assert!(
        !vxid.is_empty(),
        "expected the backend's virtual transaction id"
    );
    assert_eq!(
        ro_key,
        format!("{pid}/{vxid}/{stamp}"),
        "read-only key must be pid/virtual transaction id/transaction timestamp in microseconds"
    );

    let statements = owned_statements(&[
        "BEGIN ISOLATION LEVEL READ COMMITTED READ ONLY",
        "SELECT vm.transaction_key()",
        READ_ONLY_TRANSACTION_FACTS,
        "COMMIT",
        "BEGIN ISOLATION LEVEL READ COMMITTED READ WRITE",
        "SELECT vm.transaction_key()",
        READ_WRITE_TRANSACTION_FACTS,
        "COMMIT",
        "BEGIN ISOLATION LEVEL READ COMMITTED READ ONLY",
        "SELECT vm.transaction_key()",
        READ_ONLY_TRANSACTION_FACTS,
        "COMMIT",
    ]);
    let results = db.as_runtime(&statements);
    let first_ro = statement_cell_text("mixed-mode", &results, 1, 0, 0);
    let first_pid = statement_cell_text("mixed-mode", &results, 2, 0, 1);
    let first_vxid = statement_cell_text("mixed-mode", &results, 2, 0, 2);
    let first_stamp = statement_cell_text("mixed-mode", &results, 2, 0, 3);
    assert_eq!(
        statement_cell_text("mixed-mode", &results, 2, 0, 0),
        "true",
        "first read-only transaction must assign no xid"
    );
    assert_eq!(
        first_ro,
        format!("{first_pid}/{first_vxid}/{first_stamp}"),
        "first read-only key must use its virtual transaction id"
    );
    let rw_key = statement_cell_text("mixed-mode", &results, 5, 0, 0);
    let xid = statement_cell_text("mixed-mode", &results, 6, 0, 0);
    let rw_pid = statement_cell_text("mixed-mode", &results, 6, 0, 1);
    let rw_stamp = statement_cell_text("mixed-mode", &results, 6, 0, 2);
    assert!(
        !xid.is_empty(),
        "middle read-write transaction must assign an xid8"
    );
    assert_eq!(
        rw_pid, first_pid,
        "the same backend ran all three transactions"
    );
    assert_eq!(
        rw_key,
        format!("{rw_pid}/{xid}/{rw_stamp}"),
        "middle read-write key must use the assigned top-level xid8"
    );
    let last_ro = statement_cell_text("mixed-mode", &results, 9, 0, 0);
    let last_no_xid = statement_cell_text("mixed-mode", &results, 10, 0, 0);
    let last_pid = statement_cell_text("mixed-mode", &results, 10, 0, 1);
    let last_vxid = statement_cell_text("mixed-mode", &results, 10, 0, 2);
    let last_stamp = statement_cell_text("mixed-mode", &results, 10, 0, 3);
    assert_eq!(
        last_no_xid, "true",
        "last read-only transaction must assign no xid"
    );
    assert_eq!(
        last_pid, first_pid,
        "the same backend ran all three transactions"
    );
    assert_eq!(
        last_ro,
        format!("{last_pid}/{last_vxid}/{last_stamp}"),
        "last read-only key must use its virtual transaction id"
    );

    let statements = owned_statements(&[
        "SET search_path = shadow, pg_catalog, public",
        "SELECT current_user::text, pg_catalog.current_setting('search_path')",
        "BEGIN ISOLATION LEVEL READ COMMITTED READ ONLY",
        "SELECT vm.transaction_key()",
        READ_ONLY_TRANSACTION_FACTS,
        "ROLLBACK",
        "BEGIN ISOLATION LEVEL READ COMMITTED READ WRITE",
        "SELECT vm.transaction_key()",
        READ_WRITE_TRANSACTION_FACTS,
        "ROLLBACK",
    ]);
    let results = db.as_runtime(&statements);
    assert_eq!(
        statement_cell_text("search-path", &results, 1, 0, 0),
        db.runtime,
        "expected the runtime role"
    );
    let ro_key = statement_cell_text("search-path", &results, 3, 0, 0);
    let ro_no_xid = statement_cell_text("search-path", &results, 4, 0, 0);
    let ro_pid = statement_cell_text("search-path", &results, 4, 0, 1);
    let ro_vxid = statement_cell_text("search-path", &results, 4, 0, 2);
    let ro_stamp = statement_cell_text("search-path", &results, 4, 0, 3);
    assert_eq!(
        ro_no_xid, "true",
        "changed search_path must not assign an xid in read-only mode"
    );
    assert_eq!(
        ro_key,
        format!("{ro_pid}/{ro_vxid}/{ro_stamp}"),
        "read-only key under changed session search_path must remain exact"
    );
    let rw_key = statement_cell_text("search-path", &results, 7, 0, 0);
    let rw_xid = statement_cell_text("search-path", &results, 8, 0, 0);
    let rw_pid = statement_cell_text("search-path", &results, 8, 0, 1);
    let rw_stamp = statement_cell_text("search-path", &results, 8, 0, 2);
    assert!(
        !rw_xid.is_empty(),
        "read-write key under changed search_path must assign an xid8"
    );
    assert_eq!(
        rw_key,
        format!("{rw_pid}/{rw_xid}/{rw_stamp}"),
        "read-write key under changed session search_path must remain exact"
    );
}

#[test]
fn transaction_key_is_stable_across_calls_savepoints_and_nested_exception_subtransactions() {
    let migration = Migration::new(
        "0000_transaction_key_probe",
        &[
            r#"CREATE FUNCTION public.transaction_key_probe() RETURNS text LANGUAGE plpgsql AS $f$
DECLARE
  first text := vm.transaction_key();
  inside text;
  afterward text;
  leftover text;
BEGIN
  BEGIN
    PERFORM pg_catalog.set_config('txkey.nested', 'set', true);
    IF NOT pg_catalog.current_setting('transaction_read_only')::boolean THEN
      PERFORM pg_catalog.pg_current_xact_id();
    END IF;
    inside := vm.transaction_key();
    IF inside IS DISTINCT FROM first THEN
      RAISE EXCEPTION 'transaction key changed inside a nested subtransaction';
    END IF;
    RAISE SQLSTATE 'Z59A1';
  EXCEPTION WHEN SQLSTATE 'Z59A1' THEN
    NULL;
  END;
  leftover := pg_catalog.current_setting('txkey.nested', true);
  IF leftover = 'set' THEN
    RAISE EXCEPTION 'nested subtransaction left its setting behind: %', leftover;
  END IF;
  afterward := vm.transaction_key();
  IF afterward IS DISTINCT FROM first THEN
    RAISE EXCEPTION 'transaction key changed after nested rollback';
  END IF;
  RETURN first || '|' || inside || '|' || afterward;
END
$f$;"#,
        ],
    );
    let own = Own::start();
    let db = own.install(APP, &[migration]);

    let statements = owned_statements(&[
        "BEGIN ISOLATION LEVEL READ COMMITTED READ WRITE",
        "SELECT vm.transaction_key()",
        "SAVEPOINT txkey_save",
        "SELECT pg_catalog.set_config('txkey.savepoint', 'set', true)",
        "SELECT vm.transaction_key()",
        "ROLLBACK TO SAVEPOINT txkey_save",
        "SELECT (coalesce(pg_catalog.current_setting('txkey.savepoint', true), '') <> 'set')::text",
        "SELECT vm.transaction_key()",
        "SELECT public.transaction_key_probe()",
        "COMMIT",
    ]);
    let results = db.as_runtime(&statements);
    let first = statement_cell_text("read-write stability", &results, 1, 0, 0);
    let second = statement_cell_text("read-write stability", &results, 4, 0, 0);
    let after_rollback = statement_cell_text("read-write stability", &results, 7, 0, 0);
    let triple = statement_cell_text("read-write stability", &results, 8, 0, 0);
    assert_eq!(
        statement_cell_text("read-write stability", &results, 6, 0, 0),
        "true",
        "savepoint rollback must undo its setting"
    );
    assert_eq!(
        first, second,
        "repeated calls must return the same read-write key"
    );
    assert_eq!(
        first, after_rollback,
        "savepoint rollback must keep the same read-write key"
    );
    let parts: Vec<&str> = triple.split('|').collect();
    assert_eq!(
        parts.len(),
        3,
        "expected three keys from the nested probe: {triple:?}"
    );
    assert!(
        parts.iter().all(|part| *part == first),
        "nested exception subtransaction and its rollback must keep the read-write key: {triple:?}"
    );

    let statements = owned_statements(&[
        "BEGIN ISOLATION LEVEL READ COMMITTED READ ONLY",
        "SELECT vm.transaction_key()",
        "SAVEPOINT txkey_save",
        "SELECT pg_catalog.set_config('txkey.savepoint', 'set', true)",
        "SELECT vm.transaction_key()",
        "ROLLBACK TO SAVEPOINT txkey_save",
        "SELECT (coalesce(pg_catalog.current_setting('txkey.savepoint', true), '') <> 'set')::text",
        "SELECT vm.transaction_key()",
        "SELECT public.transaction_key_probe()",
        "SELECT (pg_catalog.pg_current_xact_id_if_assigned() IS NULL)::text",
        "COMMIT",
    ]);
    let results = db.as_runtime(&statements);
    let first = statement_cell_text("read-only stability", &results, 1, 0, 0);
    let second = statement_cell_text("read-only stability", &results, 4, 0, 0);
    let after_rollback = statement_cell_text("read-only stability", &results, 7, 0, 0);
    let triple = statement_cell_text("read-only stability", &results, 8, 0, 0);
    assert_eq!(
        statement_cell_text("read-only stability", &results, 6, 0, 0),
        "true",
        "savepoint rollback must undo its setting"
    );
    assert_eq!(
        statement_cell_text("read-only stability", &results, 9, 0, 0),
        "true",
        "stability must not assign an xid in read-only mode"
    );
    assert_eq!(
        first, second,
        "repeated calls must return the same read-only key"
    );
    assert_eq!(
        first, after_rollback,
        "savepoint rollback must keep the same read-only key"
    );
    let parts: Vec<&str> = triple.split('|').collect();
    assert_eq!(
        parts.len(),
        3,
        "expected three keys from the nested probe: {triple:?}"
    );
    assert!(
        parts.iter().all(|part| *part == first),
        "nested exception subtransaction and its rollback must keep the read-only key: {triple:?}"
    );

    for (call, label) in [
        (
            own_execute("user", "SELECT public.transaction_key_probe()"),
            "read-write",
        ),
        (
            own_query("user", "SELECT public.transaction_key_probe()"),
            "read-only",
        ),
    ] {
        let (response, answer) = own.one(&alice(), APP, &call);
        assert_eq!(response.status, 200, "{label}: {}", response.describe());
        assert_ok(&answer, label);
        let triple = answer["ok"]["rows"][0][0]
            .as_str()
            .unwrap_or_else(|| panic!("{label}: expected a key triple, got {answer}"));
        let parts: Vec<&str> = triple.split('|').collect();
        assert_eq!(
            parts.len(),
            3,
            "{label}: expected three keys, got {triple:?}"
        );
        assert!(
            parts.iter().all(|part| *part == parts[0]),
            "{label}: the host transaction must keep one key across the nested probe: {triple:?}"
        );
    }
}

#[test]
fn rotation_keeps_current_and_retired_identity_verification_working_in_both_modes() {
    let t = Txs::start();
    let user = alice();
    let steps = [
        begin(Target::Own("user"), "write", "w"),
        query_in(
            "w",
            "SELECT user_id, application, actor, request FROM vm.identity()",
        ),
        commit("w"),
        begin(Target::Own("user"), "read", "r"),
        query_in(
            "r",
            "SELECT user_id, application, actor, request FROM vm.identity()",
        ),
        commit("r"),
    ];
    let (response, answers) = t.run(&user, APP, &steps);
    assert_eq!(response.status, 200, "{}", response.describe());
    for (index, access) in [(1, "write"), (4, "read")] {
        let answer = &answers[index];
        assert!(
            answer["ok"].is_object(),
            "current {access} identity failed: {answer}"
        );
        assert_identity_row(
            answer,
            &user.id,
            &response.request_id(),
            &format!("{access} current identity: {answer}"),
        );
    }

    const LOCK_KEY: i64 = 4_610_000_594;
    let sql = t.own.superuser();
    let mut generation = 1_i64;
    for access in ["write", "read"] {
        generation += 1;
        let mut steps = vec![
            begin(Target::Own("user"), access, "t"),
            query_in(
                "t",
                &format!("SELECT pg_catalog.pg_advisory_xact_lock({LOCK_KEY})"),
            ),
            query_in(
                "t",
                "SELECT user_id, application, actor, request FROM vm.identity()",
            ),
        ];
        if access == "write" {
            steps.push(execute_in(
                "t",
                "INSERT INTO things (title) VALUES ('retired write')",
            ));
        }
        steps.push(commit("t"));

        sql.batch(&format!("SELECT pg_catalog.pg_advisory_lock({LOCK_KEY})"));
        let waiting_sql = format!(
            "SELECT count(*)::text FROM pg_catalog.pg_stat_activity
              WHERE datname = {} AND usename = {} AND state = 'active'
                AND wait_event_type = 'Lock'
                AND query LIKE '%pg_advisory_xact_lock({LOCK_KEY})%'",
            literal(&t.own.name),
            literal(&t.own.runtime)
        );
        let (seen, rotation, still_waiting, joined) = std::thread::scope(|scope| {
            let handle = scope.spawn(|| t.run(&user, APP, &steps));
            let seen = blackbox::wait::poll_until(
                Duration::from_secs(10),
                Duration::from_millis(20),
                || sql.value(&waiting_sql),
                |value| value.as_deref() == Some("1"),
            );
            let mut rotation = None;
            let mut still_waiting = None;
            if seen.as_deref() == Some("1") {
                rotation = Some(
                    t.vm()
                        .api_as(&administrator())
                        .request(&format!("/v1/applications/{APP}/history-keys/rotate"))
                        .method("POST")
                        .try_send(),
                );
                still_waiting = sql.value(&waiting_sql);
            }
            sql.batch(&format!("SELECT pg_catalog.pg_advisory_unlock({LOCK_KEY})"));
            let joined = handle.join();
            (seen, rotation, still_waiting, joined)
        });
        assert_eq!(
            seen.as_deref(),
            Some("1"),
            "expected the pre-rotation {access} transaction to wait on the advisory lock"
        );
        let rotation = rotation
            .expect("the rotation was not sent because the transaction did not wait")
            .unwrap_or_else(|error| {
                panic!("the rotation request for the {access} transaction got no answer: {error}")
            });
        assert_eq!(rotation.status, 200, "{}", rotation.describe());
        assert_eq!(
            rotation.json(),
            json!({"application": APP, "generation": generation})
        );
        assert_eq!(
            still_waiting.as_deref(),
            Some("1"),
            "expected the {access} transaction to still wait after rotation"
        );
        let (response, answers) = joined
            .unwrap_or_else(|_| panic!("the pre-rotation {access} transaction thread failed"));
        assert_eq!(response.status, 200, "{}", response.describe());
        assert!(
            answers.iter().all(|answer| answer["ok"].is_object()),
            "every {access} transaction step must succeed: {answers:?}"
        );
        assert_identity_row(
            &answers[2],
            &user.id,
            &response.request_id(),
            &format!("{access} retired identity: {answers:?}"),
        );
        if access == "write" {
            assert_eq!(answers.len(), 5, "{answers:?}");
            assert!(answers[3]["ok"].is_object(), "{answers:?}");
            assert!(answers[4]["ok"].is_object(), "{answers:?}");
        } else {
            assert_eq!(answers.len(), 4, "{answers:?}");
            assert!(answers[3]["ok"].is_object(), "{answers:?}");
        }

        let expected_generation = generation.to_string();
        assert_eq!(
            sql.value("SELECT generation::text FROM vm.keys").as_deref(),
            Some(expected_generation.as_str()),
            "expected rotation to leave generation {generation}"
        );
        let retired: i64 = sql
            .value("SELECT count(*)::text FROM vm.key_history")
            .unwrap_or_else(|| panic!("expected a retired-key count"))
            .parse()
            .unwrap_or_else(|error| panic!("expected an integer retired-key count: {error}"));
        assert!(
            (1..=8).contains(&retired),
            "expected retired keys retained and bounded after rotation, got {retired}"
        );
        let audits: i64 = sql
            .value("SELECT count(*)::text FROM vm.key_rotations")
            .unwrap_or_else(|| panic!("expected a rotation audit count"))
            .parse()
            .unwrap_or_else(|error| panic!("expected an integer rotation audit count: {error}"));
        assert_eq!(
            audits,
            generation - 1,
            "expected one rotation audit record per rotation"
        );
    }
    assert_eq!(
        t.own
            .column("SELECT count(*)::text FROM things WHERE title = 'retired write'"),
        vec!["1".to_owned()],
        "the pre-rotation write transaction must commit its row"
    );
}
