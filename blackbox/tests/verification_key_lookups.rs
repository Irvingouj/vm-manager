//! One transaction-key lookup per identity verification (CONTRACT.md,
//! "Identity and Change history in the own database: Identity"): a verified
//! `vm.attached()` call asks `vm.transaction_key()` once, for current keys
//! and for retired keys in read-write and read-only transactions.

use std::time::Duration;

use blackbox::history::{APP, history, platform_sql};
use blackbox::own_database::{Migration, ident, literal};
use blackbox::people::{administrator, alice};
use blackbox::transactions::{Target, Txs, begin, commit, execute_in, query_in, sleep, step};
use blackbox::vm::VmOptions;
use serde_json::json;

const MEASUREMENT_STATEMENTS: [&str; 4] = [
    "CREATE TABLE public.measured (id integer PRIMARY KEY, n integer NOT NULL);",
    "INSERT INTO public.measured VALUES (1, 1);",
    r#"CREATE FUNCTION public.measure_rw()
RETURNS TABLE (attached_calls integer, transaction_key_calls integer)
LANGUAGE plpgsql AS $f$
DECLARE
  before_attached bigint;
  before_key bigint;
  after_attached bigint;
  after_key bigint;
  affected integer;
BEGIN
  IF current_setting('track_functions') <> 'all' THEN
    RAISE EXCEPTION 'track_functions is %, expected all', current_setting('track_functions');
  END IF;
  SELECT coalesce(sum(calls), 0) INTO before_attached
    FROM pg_stat_xact_user_functions
   WHERE schemaname = 'vm' AND funcname = 'attached';
  SELECT coalesce(sum(calls), 0) INTO before_key
    FROM pg_stat_xact_user_functions
   WHERE schemaname = 'vm' AND funcname = 'transaction_key';
  UPDATE public.measured SET n = n + 1 WHERE id = 1;
  GET DIAGNOSTICS affected = ROW_COUNT;
  IF affected <> 1 THEN
    RAISE EXCEPTION 'expected one updated row in measured, got %', affected;
  END IF;
  SELECT coalesce(sum(calls), 0) INTO after_attached
    FROM pg_stat_xact_user_functions
   WHERE schemaname = 'vm' AND funcname = 'attached';
  SELECT coalesce(sum(calls), 0) INTO after_key
    FROM pg_stat_xact_user_functions
   WHERE schemaname = 'vm' AND funcname = 'transaction_key';
  attached_calls := (after_attached - before_attached)::integer;
  transaction_key_calls := (after_key - before_key)::integer;
  RETURN NEXT;
END
$f$;"#,
    r#"CREATE FUNCTION public.measure_ro()
RETURNS TABLE (attached_calls integer, transaction_key_calls integer, identity_rows integer)
LANGUAGE plpgsql AS $f$
DECLARE
  before_attached bigint;
  before_key bigint;
  after_attached bigint;
  after_key bigint;
  rows_seen integer;
BEGIN
  IF current_setting('track_functions') <> 'all' THEN
    RAISE EXCEPTION 'track_functions is %, expected all', current_setting('track_functions');
  END IF;
  SELECT coalesce(sum(calls), 0) INTO before_attached
    FROM pg_stat_xact_user_functions
   WHERE schemaname = 'vm' AND funcname = 'attached';
  SELECT coalesce(sum(calls), 0) INTO before_key
    FROM pg_stat_xact_user_functions
   WHERE schemaname = 'vm' AND funcname = 'transaction_key';
  SELECT count(*)::integer INTO rows_seen FROM vm.identity();
  SELECT coalesce(sum(calls), 0) INTO after_attached
    FROM pg_stat_xact_user_functions
   WHERE schemaname = 'vm' AND funcname = 'attached';
  SELECT coalesce(sum(calls), 0) INTO after_key
    FROM pg_stat_xact_user_functions
   WHERE schemaname = 'vm' AND funcname = 'transaction_key';
  attached_calls := (after_attached - before_attached)::integer;
  transaction_key_calls := (after_key - before_key)::integer;
  identity_rows := rows_seen;
  RETURN NEXT;
END
$f$;"#,
];

#[test]
fn current_identity_verification_calls_transaction_key_once() {
    let migrations = [Migration::new(
        "0004_verification_lookups",
        &MEASUREMENT_STATEMENTS,
    )];
    let t = Txs::start_with_migrations(&VmOptions::new(), &migrations);
    let instance = t.own.instance();
    instance.batch(&format!(
        "ALTER DATABASE {} SET track_functions = 'all'",
        ident(&t.own.name)
    ));
    instance.batch(&format!(
        "ALTER ROLE {} SET track_functions = 'all'",
        ident(&t.own.runtime)
    ));
    let steps = [
        step(
            "execute",
            json!({
                "own": true,
                "as": "user",
                "sql": "SELECT * FROM public.measure_rw()",
            }),
        ),
        step(
            "query",
            json!({
                "own": true,
                "as": "user",
                "sql": "SELECT * FROM public.measure_ro()",
            }),
        ),
    ];
    let (response, answers) = t.run(&alice(), APP, &steps);
    assert_eq!(response.status, 200, "{}", response.describe());
    assert_eq!(answers.len(), 2, "{answers:?}");
    let rw = &answers[0]["ok"]["rows"][0];
    assert_eq!(
        rw,
        &json!([1, 1]),
        "current read-write verification: expected one attached and one transaction_key call, got {rw}"
    );
    let ro = &answers[1]["ok"]["rows"][0];
    assert_eq!(
        ro,
        &json!([1, 1, 1]),
        "current read-only verification: expected one attached, one transaction_key call and one identity row, got {ro}"
    );
}

#[test]
fn a_pre_rotation_write_transaction_verifies_with_one_transaction_key_call() {
    let migrations = [Migration::new(
        "0004_verification_lookups",
        &MEASUREMENT_STATEMENTS,
    )];
    let t = Txs::start_with_migrations(&VmOptions::new(), &migrations);
    let instance = t.own.instance();
    instance.batch(&format!(
        "ALTER DATABASE {} SET track_functions = 'all'",
        ident(&t.own.name)
    ));
    instance.batch(&format!(
        "ALTER ROLE {} SET track_functions = 'all'",
        ident(&t.own.runtime)
    ));
    let steps = [
        begin(Target::Own("user"), "write", "before"),
        sleep(4000),
        execute_in("before", "SELECT * FROM public.measure_rw()"),
        commit("before"),
    ];
    let (response, answers) = std::thread::scope(|scope| {
        let handle = scope.spawn(|| t.run(&alice(), APP, &steps));
        let platform = platform_sql(&t.own);
        let own_sql = t.own.superuser();
        let idle = format!(
            "SELECT count(*)::text FROM pg_stat_activity
              WHERE datname = {} AND usename = {} AND state = 'idle in transaction'",
            literal(&t.own.name),
            literal(&t.own.runtime)
        );
        let (logged, open) = blackbox::wait::poll_until(
            Duration::from_secs(10),
            Duration::from_millis(50),
            || {
                (
                    platform
                        .value(
                            "SELECT count(*)::text FROM operation_log
                              WHERE application = 'board' AND operation = 'begin'
                                AND outcome = 'allowed'",
                        )
                        .unwrap_or_default(),
                    own_sql.value(&idle).unwrap_or_default(),
                )
            },
            |(logged, open)| logged == "1" && open == "1",
        );
        assert_eq!(
            (logged.as_str(), open.as_str()),
            ("1", "1"),
            "expected the write transaction idle and open before rotating"
        );
        let rotated = t
            .vm()
            .api_as(&administrator())
            .request(&format!("/v1/applications/{APP}/history-keys/rotate"))
            .method("POST")
            .send();
        assert_eq!(rotated.status, 200, "{}", rotated.describe());
        assert_eq!(rotated.json(), json!({"application": APP, "generation": 2}));
        assert_eq!(
            own_sql
                .value("SELECT count(*)::text FROM vm.key_history")
                .as_deref(),
            Some("1"),
            "expected one retired key pair recorded by the rotation"
        );
        handle
            .join()
            .unwrap_or_else(|_| panic!("the pre-rotation write transaction thread failed"))
    });
    assert_eq!(response.status, 200, "{}", response.describe());
    assert_eq!(answers.len(), 4, "{answers:?}");
    let got = &answers[2]["ok"]["rows"][0];
    assert_eq!(
        got,
        &json!([1, 1]),
        "retired read-write verification: expected one attached and one transaction_key call, got {got}"
    );
    assert_eq!(answers[3]["ok"], json!({}), "{}", answers[3]);
    assert_eq!(
        t.own
            .superuser()
            .value("SELECT n::text FROM public.measured WHERE id = 1"),
        Some("2".to_owned()),
        "expected measure_rw() to update exactly one row in the open transaction"
    );
    let changes = history(&t.own);
    let measured: Vec<_> = changes
        .iter()
        .filter(|row| row["table_name"] == "measured" && row["kind"] == "update")
        .collect();
    assert_eq!(
        measured.len(),
        1,
        "expected the captured update to leave one history row: {changes:?}"
    );
    assert_eq!(measured[0]["new"]["n"], json!(2), "{}", measured[0]);
    assert_eq!(measured[0]["user_id"], "alice", "{}", measured[0]);
    assert_eq!(measured[0]["actor"], "user", "{}", measured[0]);
}

#[test]
fn a_pre_rotation_read_only_transaction_verifies_with_one_transaction_key_call() {
    let migrations = [Migration::new(
        "0004_verification_lookups",
        &MEASUREMENT_STATEMENTS,
    )];
    let t = Txs::start_with_migrations(&VmOptions::new(), &migrations);
    let instance = t.own.instance();
    instance.batch(&format!(
        "ALTER DATABASE {} SET track_functions = 'all'",
        ident(&t.own.name)
    ));
    instance.batch(&format!(
        "ALTER ROLE {} SET track_functions = 'all'",
        ident(&t.own.runtime)
    ));
    let steps = [
        begin(Target::Own("user"), "read", "before"),
        sleep(4000),
        query_in("before", "SELECT * FROM public.measure_ro()"),
        commit("before"),
    ];
    let (response, answers) = std::thread::scope(|scope| {
        let handle = scope.spawn(|| t.run(&alice(), APP, &steps));
        let platform = platform_sql(&t.own);
        let own_sql = t.own.superuser();
        let idle = format!(
            "SELECT count(*)::text FROM pg_stat_activity
              WHERE datname = {} AND usename = {} AND state = 'idle in transaction'",
            literal(&t.own.name),
            literal(&t.own.runtime)
        );
        let (logged, open) = blackbox::wait::poll_until(
            Duration::from_secs(10),
            Duration::from_millis(50),
            || {
                (
                    platform
                        .value(
                            "SELECT count(*)::text FROM operation_log
                              WHERE application = 'board' AND operation = 'begin'
                                AND outcome = 'allowed'",
                        )
                        .unwrap_or_default(),
                    own_sql.value(&idle).unwrap_or_default(),
                )
            },
            |(logged, open)| logged == "1" && open == "1",
        );
        assert_eq!(
            (logged.as_str(), open.as_str()),
            ("1", "1"),
            "expected the read-only transaction idle and open before rotating"
        );
        let rotated = t
            .vm()
            .api_as(&administrator())
            .request(&format!("/v1/applications/{APP}/history-keys/rotate"))
            .method("POST")
            .send();
        assert_eq!(rotated.status, 200, "{}", rotated.describe());
        assert_eq!(rotated.json(), json!({"application": APP, "generation": 2}));
        assert_eq!(
            own_sql
                .value("SELECT count(*)::text FROM vm.key_history")
                .as_deref(),
            Some("1"),
            "expected one retired key pair recorded by the rotation"
        );
        handle
            .join()
            .unwrap_or_else(|_| panic!("the pre-rotation read-only transaction thread failed"))
    });
    assert_eq!(response.status, 200, "{}", response.describe());
    assert_eq!(answers.len(), 4, "{answers:?}");
    let got = &answers[2]["ok"]["rows"][0];
    assert_eq!(
        got,
        &json!([1, 1, 1]),
        "retired read-only verification: expected one attached, one transaction_key call and one identity row, got {got}"
    );
    assert_eq!(answers[3]["ok"], json!({}), "{}", answers[3]);
    assert_eq!(
        t.own
            .superuser()
            .value("SELECT count(*)::text FROM public.measured WHERE id = 1"),
        Some("1".to_owned()),
        "the read-only transaction must not change measured"
    );
}
