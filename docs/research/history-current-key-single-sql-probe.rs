//! Bounded block probe for docs/research/history-current-key-single-sql.md.
//!
//! One block creates a disposable own database through the real program.
//! With PAIR_ARM=BASE it measures the installed production `vm.attached()`.
//! With PAIR_ARM=SQL it first replaces `vm.attached()` in that disposable
//! database only with the single-SQL current-key experiment (same tag
//! expression, roles, privileges, search path, authorization, exceptions,
//! branches and cleanup), then measures it. No production source or schema
//! file is changed.
//!
//! Environment: PAIR_ARM, PAIR_HOLDERS, PAIR_POSITION, PAIR_RAW_OUT,
//! PAIR_CONTROLS_OUT. No secret or captured value is written.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use blackbox::history::{APP, NO_IDENTITY, attempt, history};
use blackbox::own_database::{Migration, OwnDatabase, ident, literal};
use blackbox::people::alice;
use blackbox::postgres::shared;
use blackbox::sql::{DbError, Sql};
use blackbox::transactions::{Txs, step};
use blackbox::vm::VmOptions;
use blackbox::wait;
use serde_json::{Value, json};

const LOCK_HOLDERS: usize = 24;
const LOCKS_PER_HOLDER: i64 = 16;
const WARMUP: usize = 2;
const TRANSACTIONS: usize = 8;
const INITIAL_VALUE: i64 = 0;

const NO_IDENTITY_MESSAGE: &str = "no verifiable identity is attached to this transaction";
const CURRENT_KEY_SOURCE: &str = "SELECT k1, k2 FROM vm.keys";
const RETIRED_KEY_SOURCE: &str =
    "SELECT k1, k2 FROM vm.key_history ORDER BY generation DESC LIMIT 1";

const CURRENT_RW_REQUEST: &str = "control-current-rw";
const CURRENT_RO_REQUEST: &str = "control-current-ro";
const RETIRED_RW_REQUEST: &str = "control-retired-rw";
const RETIRED_RO_REQUEST: &str = "control-retired-ro";

const BASE_CURRENT_TAG: &str = concat!(
    "pg_catalog.encode(pg_catalog.sha256(v_k2||pg_catalog.sha256(",
    "v_k1||pg_catalog.convert_to('vm.ctxv1'||pg_catalog.chr(10)||v_key",
    "||pg_catalog.chr(10)||v_identity,'UTF8'))),'hex')=pg_catalog.substr(v_ctx,1,64)"
);
const SQL_CURRENT_TAG: &str = concat!(
    "pg_catalog.encode(pg_catalog.sha256(k.k2||pg_catalog.sha256(",
    "k.k1||pg_catalog.convert_to('vm.ctxv1'||pg_catalog.chr(10)||v_key",
    "||pg_catalog.chr(10)||v_identity,'UTF8'))),'hex')=pg_catalog.substr(v_ctx,1,64)"
);
const HISTORY_TAG: &str = concat!(
    "pg_catalog.encode(pg_catalog.sha256(h.k2||pg_catalog.sha256(",
    "h.k1||pg_catalog.convert_to('vm.ctxv1'||pg_catalog.chr(10)||v_key",
    "||pg_catalog.chr(10)||v_identity,'UTF8'))),'hex')=pg_catalog.substr(v_ctx,1,64)"
);

const EXPERIMENTAL_ATTACHED: &str = r#"CREATE OR REPLACE FUNCTION vm.attached() RETURNS jsonb
LANGUAGE plpgsql VOLATILE SECURITY DEFINER PARALLEL UNSAFE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
    v_ctx text := pg_catalog.current_setting('vm.ctx', true);
    v_identity text;
    v_matches boolean;
    v_key text;
BEGIN
    IF v_ctx IS NULL OR pg_catalog.length(v_ctx) <= 64 THEN
        RAISE EXCEPTION USING ERRCODE = 'VM001',
            MESSAGE = 'no verifiable identity is attached to this transaction';
    END IF;
    v_identity := pg_catalog.substr(v_ctx, 65);
    -- Look the transaction key up once for this verification call.
    v_key := vm.transaction_key();
    SELECT EXISTS (
        SELECT 1
          FROM vm.keys k
         WHERE k.k1 IS NOT NULL AND k.k2 IS NOT NULL
           AND pg_catalog.encode(pg_catalog.sha256(k.k2 || pg_catalog.sha256(
                   k.k1 || pg_catalog.convert_to(
                       'vm.ctx v1' || pg_catalog.chr(10) || v_key
                       || pg_catalog.chr(10) || v_identity,
                       'UTF8'))), 'hex')
               = pg_catalog.substr(v_ctx, 1, 64)
    ) INTO v_matches;
    IF coalesce(v_matches, false) THEN
        RETURN v_identity::jsonb;
    END IF;
    IF pg_catalog.current_setting('transaction_read_only')::boolean THEN
        SELECT EXISTS (
            SELECT 1
              FROM vm.key_history h
             WHERE v_key = ANY(h.read_only_transactions)
               AND pg_catalog.encode(pg_catalog.sha256(h.k2 || pg_catalog.sha256(
                       h.k1 || pg_catalog.convert_to(
                           'vm.ctx v1' || pg_catalog.chr(10) || v_key
                           || pg_catalog.chr(10) || v_identity,
                           'UTF8'))), 'hex')
                   = pg_catalog.substr(v_ctx, 1, 64)
        ) INTO v_matches;
    ELSE
        SELECT EXISTS (
            SELECT 1
              FROM vm.key_history h
             WHERE h.retired_before_xid > pg_catalog.pg_current_xact_id()
               AND pg_catalog.encode(pg_catalog.sha256(h.k2 || pg_catalog.sha256(
                       h.k1 || pg_catalog.convert_to(
                           'vm.ctx v1' || pg_catalog.chr(10) || v_key
                           || pg_catalog.chr(10) || v_identity,
                           'UTF8'))), 'hex')
                   = pg_catalog.substr(v_ctx, 1, 64)
        ) INTO v_matches;
    END IF;
    IF NOT coalesce(v_matches, false) THEN
        RAISE EXCEPTION USING ERRCODE = 'VM001',
            MESSAGE = 'no verifiable identity is attached to this transaction';
    END IF;
    RETURN v_identity::jsonb;
END
$f$;"#;

const MEASUREMENT_SQL: [&str; 4] = [
    "CREATE TABLE public.pair_items (id integer PRIMARY KEY, value integer NOT NULL);",
    "INSERT INTO public.pair_items VALUES (1, 0);",
    r#"CREATE FUNCTION public.pair_snapshot() RETURNS numeric[]
LANGUAGE sql VOLATILE
SET search_path = pg_catalog, pg_temp
AS $s$
SELECT ARRAY[
  coalesce(sum(calls) FILTER (WHERE funcname = 'attached'), 0),
  coalesce(sum(calls) FILTER (WHERE funcname = 'transaction_key'), 0),
  coalesce(sum(calls) FILTER (WHERE funcname = 'capture'), 0),
  coalesce(sum(calls) FILTER (WHERE funcname = 'capture_pair'), 0),
  coalesce(sum(calls) FILTER (WHERE funcname = 'capture_guard'), 0),
  coalesce(sum(total_time) FILTER (WHERE funcname = 'attached'), 0)::numeric * 1000,
  coalesce(sum(total_time) FILTER (WHERE funcname = 'transaction_key'), 0)::numeric * 1000
]::numeric[]
FROM pg_catalog.pg_stat_xact_user_functions
WHERE schemaname = 'vm'
$s$;"#,
    r#"CREATE FUNCTION public.pair_measure() RETURNS text
LANGUAGE plpgsql VOLATILE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
  v_prior numeric[];
  v_cur numeric[];
  v_repeat numeric[];
  v_baseline_us numeric;
  v_repeat_us numeric;
  v_call_us numeric[] := ARRAY[]::numeric[];
  v_read_us numeric[] := ARRAY[]::numeric[];
  v_attached numeric[] := ARRAY[]::numeric[];
  v_key numeric[] := ARRAY[]::numeric[];
  v_attached_calls integer[] := ARRAY[]::integer[];
  v_key_calls integer[] := ARRAY[]::integer[];
  v_capture_calls integer[] := ARRAY[]::integer[];
  v_pair_calls integer[] := ARRAY[]::integer[];
  v_guard_calls integer[] := ARRAY[]::integer[];
  v_t timestamptz;
  v_before integer;
  v_after integer;
  v_affected integer;
  v_pid integer := pg_catalog.pg_backend_pid();
  v_xid text := pg_catalog.pg_current_xact_id()::text;
  v_now_xid text;
  v_rows bigint;
  v_actor text;
  v_app text;
  v_uid text;
BEGIN
  IF pg_catalog.current_setting('track_functions') <> 'all' THEN
    RAISE EXCEPTION 'track_functions is %, expected all',
      pg_catalog.current_setting('track_functions');
  END IF;
  v_t := pg_catalog.clock_timestamp();
  v_prior := public.pair_snapshot();
  v_baseline_us := extract(epoch FROM pg_catalog.clock_timestamp() - v_t) * 1000000;
  v_t := pg_catalog.clock_timestamp();
  v_repeat := public.pair_snapshot();
  v_repeat_us := extract(epoch FROM pg_catalog.clock_timestamp() - v_t) * 1000000;
  IF v_repeat IS DISTINCT FROM v_prior THEN
    RAISE EXCEPTION 'statistics snapshot changed on repeat';
  END IF;
  IF v_baseline_us < 0 OR v_repeat_us < 0 THEN
    RAISE EXCEPTION 'negative snapshot timing';
  END IF;
  FOR i IN 1..3 LOOP
    SELECT value INTO v_before FROM public.pair_items WHERE id = 1;
    v_t := pg_catalog.clock_timestamp();
    UPDATE public.pair_items SET value = value + 1 WHERE id = 1 RETURNING value INTO v_after;
    GET DIAGNOSTICS v_affected = ROW_COUNT;
    v_call_us[i] := round(extract(epoch FROM pg_catalog.clock_timestamp() - v_t) * 1000000, 3);
    IF v_affected <> 1 OR v_after <> v_before + 1 THEN
      RAISE EXCEPTION 'expected one row changed by one value at %: affected %, before %, after %',
        i, v_affected, v_before, v_after;
    END IF;
    v_t := pg_catalog.clock_timestamp();
    v_cur := public.pair_snapshot();
    v_read_us[i] := round(extract(epoch FROM pg_catalog.clock_timestamp() - v_t) * 1000000, 3);
    IF v_call_us[i] < 0 OR v_read_us[i] < 0 THEN
      RAISE EXCEPTION 'negative call timing at %', i;
    END IF;
    v_now_xid := coalesce(pg_catalog.pg_current_xact_id_if_assigned()::text, '');
    IF pg_catalog.pg_backend_pid() <> v_pid OR v_now_xid <> v_xid THEN
      RAISE EXCEPTION 'backend or transaction changed at %', i;
    END IF;
    IF (v_cur[1] - v_prior[1]) <> 1 THEN
      RAISE EXCEPTION 'unexpected attached calls at %: %', i, v_cur[1] - v_prior[1];
    END IF;
    IF (v_cur[2] - v_prior[2]) <> 1 THEN
      RAISE EXCEPTION 'unexpected transaction_key calls at %: %', i, v_cur[2] - v_prior[2];
    END IF;
    IF (v_cur[3] - v_prior[3]) <> 1 OR (v_cur[4] - v_prior[4]) <> 1
       OR (v_cur[5] - v_prior[5]) < 1 THEN
      RAISE EXCEPTION 'unexpected capture calls at %: %/%/%', i,
        v_cur[3] - v_prior[3], v_cur[4] - v_prior[4], v_cur[5] - v_prior[5];
    END IF;
    IF (v_cur[6] - v_prior[6]) < 0 OR (v_cur[7] - v_prior[7]) < 0 THEN
      RAISE EXCEPTION 'negative function time at %', i;
    END IF;
    v_attached[i] := round(v_cur[6] - v_prior[6], 3);
    v_key[i] := round(v_cur[7] - v_prior[7], 3);
    v_attached_calls[i] := (v_cur[1] - v_prior[1])::integer;
    v_key_calls[i] := (v_cur[2] - v_prior[2])::integer;
    v_capture_calls[i] := (v_cur[3] - v_prior[3])::integer;
    v_pair_calls[i] := (v_cur[4] - v_prior[4])::integer;
    v_guard_calls[i] := (v_cur[5] - v_prior[5])::integer;
    v_prior := v_cur;
  END LOOP;
  SELECT count(*), min(actor), min(application), min(user_id)
    INTO v_rows, v_actor, v_app, v_uid
    FROM vm.identity();
  IF v_rows <> 1 OR v_actor <> 'user' OR v_app <> 'board'
     OR v_uid IS NULL OR v_uid = '' THEN
    RAISE EXCEPTION 'successful attribution control failed';
  END IF;
  RETURN concat_ws('|',
    v_pid::text, v_xid, v_baseline_us::text, v_repeat_us::text,
    array_to_string(v_call_us, ','), array_to_string(v_read_us, ','),
    array_to_string(v_attached, ','), array_to_string(v_key, ','),
    array_to_string(v_attached_calls, ','), array_to_string(v_key_calls, ','),
    array_to_string(v_capture_calls, ','), array_to_string(v_pair_calls, ','),
    array_to_string(v_guard_calls, ','));
END
$f$;"#,
];

fn env_required(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| panic!("{name} must be set"))
}

fn csv_field(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}

fn cell(row: &[Option<String>], index: usize) -> String {
    row.get(index).cloned().flatten().unwrap_or_default()
}

fn squash(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

fn parse_nonnegative(text: &str, what: &str) -> f64 {
    let value: f64 = text
        .parse()
        .unwrap_or_else(|e| panic!("bad {what} value {text:?}: {e}"));
    assert!(
        value.is_finite() && value >= 0.0,
        "{what} must be finite and non-negative, got {text:?}"
    );
    value
}

fn parse_floats(text: &str, what: &str) -> [f64; 3] {
    let values: Vec<f64> = text
        .split(',')
        .map(|value| parse_nonnegative(value, what))
        .collect();
    assert_eq!(values.len(), 3, "expected three {what} values in {text:?}");
    [values[0], values[1], values[2]]
}

fn parse_ints(text: &str, what: &str) -> [i64; 3] {
    let values: Vec<i64> = text
        .split(',')
        .map(|value| {
            let parsed: i64 = value
                .parse()
                .unwrap_or_else(|e| panic!("bad {what} value {value:?}: {e}"));
            assert!(parsed >= 0, "{what} must be non-negative, got {parsed}");
            parsed
        })
        .collect();
    assert_eq!(values.len(), 3, "expected three {what} values in {text:?}");
    [values[0], values[1], values[2]]
}

#[derive(Debug)]
struct Sample {
    pid: i64,
    xid: String,
    baseline_us: f64,
    repeat_us: f64,
    call_us: [f64; 3],
    read_us: [f64; 3],
    attached_us: [f64; 3],
    key_us: [f64; 3],
    attached_calls: [i64; 3],
    key_calls: [i64; 3],
    capture_calls: [i64; 3],
    pair_calls: [i64; 3],
    guard_calls: [i64; 3],
}

fn parse_sample(text: &str) -> Sample {
    let parts: Vec<&str> = text.split('|').collect();
    assert_eq!(parts.len(), 13, "unexpected sample {text:?}");
    let pid = parts[0]
        .parse::<i64>()
        .unwrap_or_else(|e| panic!("bad pid {:?}: {e}", parts[0]));
    assert!(parts[1].parse::<u128>().is_ok(), "bad xid {:?}", parts[1]);
    let sample = Sample {
        pid,
        xid: parts[1].to_owned(),
        baseline_us: parse_nonnegative(parts[2], "baseline_us"),
        repeat_us: parse_nonnegative(parts[3], "repeat_us"),
        call_us: parse_floats(parts[4], "call_us"),
        read_us: parse_floats(parts[5], "read_us"),
        attached_us: parse_floats(parts[6], "attached_us"),
        key_us: parse_floats(parts[7], "key_us"),
        attached_calls: parse_ints(parts[8], "attached_calls"),
        key_calls: parse_ints(parts[9], "key_calls"),
        capture_calls: parse_ints(parts[10], "capture_calls"),
        pair_calls: parse_ints(parts[11], "pair_calls"),
        guard_calls: parse_ints(parts[12], "guard_calls"),
    };
    assert_eq!(sample.attached_calls, [1, 1, 1], "{sample:?}");
    assert_eq!(sample.key_calls, [1, 1, 1], "{sample:?}");
    assert_eq!(sample.capture_calls, [1, 1, 1], "{sample:?}");
    assert_eq!(sample.pair_calls, [1, 1, 1], "{sample:?}");
    assert!(
        sample.guard_calls.iter().all(|count| *count >= 1),
        "{sample:?}"
    );
    sample
}

fn sample_from_answer(answer: &Value) -> Sample {
    let text = answer["ok"]["rows"][0][0]
        .as_str()
        .unwrap_or_else(|| panic!("expected sample text, got {answer}"));
    parse_sample(text)
}

fn advisory_by_pid(admin: &Sql) -> std::collections::BTreeMap<i64, i64> {
    admin
        .batch(
            "SELECT pid::text, count(*)::text FROM pg_catalog.pg_locks
              WHERE locktype = 'advisory' GROUP BY pid ORDER BY pid",
        )
        .into_iter()
        .map(|row| {
            let pid = cell(&row, 0)
                .parse::<i64>()
                .unwrap_or_else(|e| panic!("advisory pid: {e}"));
            let count = cell(&row, 1)
                .parse::<i64>()
                .unwrap_or_else(|e| panic!("advisory count: {e}"));
            (pid, count)
        })
        .collect()
}

struct Holders {
    sessions: Vec<(Sql, i64)>,
}

impl Holders {
    fn open(count: usize) -> Self {
        let url = shared().url("postgres");
        let mut sessions = Vec::new();
        for index in 0..count {
            let sql = Sql::connect(&url).unwrap_or_else(|e| panic!("holder connect: {e}"));
            let pid = sql
                .value("SELECT pg_catalog.pg_backend_pid()::text")
                .expect("holder pid")
                .parse::<i64>()
                .expect("holder pid integer");
            sql.batch(&format!(
                "BEGIN; SELECT pg_catalog.pg_try_advisory_xact_lock({index}, g)
                   FROM pg_catalog.generate_series(1, {LOCKS_PER_HOLDER}) g"
            ));
            sessions.push((sql, pid));
        }
        Self { sessions }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "test probe: holder control writes the block metadata columns"
    )]
    fn verify(
        &self,
        admin: &Sql,
        count: usize,
        controls: &mut BufWriter<File>,
        arm: &str,
        holders: usize,
        position: usize,
        context: &str,
    ) {
        let locks = advisory_by_pid(admin);
        let expected_pids: BTreeSet<i64> = self.sessions.iter().map(|(_, pid)| *pid).collect();
        let actual_pids: BTreeSet<i64> = locks.keys().copied().collect();
        let each = self
            .sessions
            .iter()
            .all(|(_, pid)| locks.get(pid).copied() == Some(LOCKS_PER_HOLDER));
        let expected_total = i64::try_from(count).expect("count") * LOCKS_PER_HOLDER;
        let total: i64 = locks.values().sum();
        let pass = actual_pids == expected_pids && each && total == expected_total;
        let expected = format!("pids={}; each_16=true; total={expected_total}", count);
        let observed = format!("pids={}; each_16={each}; total={total}", actual_pids.len());
        writeln!(
            controls,
            "{}",
            [
                arm,
                holders.to_string().as_str(),
                position.to_string().as_str(),
                "holders",
                format!("{context}/locked_sessions").as_str(),
                expected.as_str(),
                observed.as_str(),
                if pass { "true" } else { "false" }
            ]
            .iter()
            .map(|value| csv_field(value))
            .collect::<Vec<_>>()
            .join(",")
        )
        .unwrap();
        controls.flush().unwrap();
        assert!(
            pass,
            "holders control failed at {context}: expected {expected}, observed {observed}"
        );
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "test probe: holder control writes the block metadata columns"
    )]
    fn finish(
        self,
        admin: &Sql,
        controls: &mut BufWriter<File>,
        arm: &str,
        holders: usize,
        position: usize,
        context: &str,
    ) {
        let pids: Vec<i64> = self.sessions.iter().map(|(_, pid)| *pid).collect();
        for (sql, _) in &self.sessions {
            sql.batch("ROLLBACK");
        }
        drop(self);
        let clean = wait::poll_until(
            Duration::from_secs(10),
            Duration::from_millis(20),
            || {
                let locks = advisory_by_pid(admin);
                let sessions = admin
                    .value(&format!(
                        "SELECT count(*)::text FROM pg_catalog.pg_stat_activity
                          WHERE pid = ANY (ARRAY[{}]::integer[])",
                        pids.iter()
                            .map(i64::to_string)
                            .collect::<Vec<_>>()
                            .join(",")
                    ))
                    .unwrap_or_default();
                (locks.is_empty(), sessions)
            },
            |(empty, sessions)| *empty && sessions == "0",
        );
        let pass = clean.0 && clean.1 == "0";
        let observed = format!(
            "advisory_locks={}; holder_sessions={}",
            if clean.0 { "none" } else { "present" },
            clean.1
        );
        writeln!(
            controls,
            "{}",
            [
                arm,
                holders.to_string().as_str(),
                position.to_string().as_str(),
                "holders",
                format!("{context}/cleanup").as_str(),
                "advisory_locks=none; holder_sessions=0",
                observed.as_str(),
                if pass { "true" } else { "false" }
            ]
            .iter()
            .map(|value| csv_field(value))
            .collect::<Vec<_>>()
            .join(",")
        )
        .unwrap();
        controls.flush().unwrap();
        assert!(pass, "holder cleanup failed at {context}: {observed}");
    }
}

fn control(
    controls: &mut BufWriter<File>,
    arm: &str,
    holders: usize,
    position: usize,
    scope: &str,
    check: &str,
    expected: &str,
    observed: &str,
    pass: bool,
) {
    writeln!(
        controls,
        "{}",
        [
            arm.to_owned(),
            holders.to_string(),
            position.to_string(),
            scope.to_owned(),
            check.to_owned(),
            expected.to_owned(),
            observed.to_owned(),
            if pass { "true" } else { "false" }.to_owned(),
        ]
        .iter()
        .map(|value| csv_field(value))
        .collect::<Vec<_>>()
        .join(",")
    )
    .unwrap();
    controls.flush().unwrap();
    assert!(
        pass,
        "control failed for arm {arm} holders {holders} position {position} {scope}/{check}: expected {expected}, observed {observed}"
    );
}

#[derive(Debug)]
struct FunctionCatalog {
    definition: String,
    arguments: String,
    result: String,
    security_definer: String,
    volatility: String,
    parallel: String,
    language: String,
    config: String,
    owner: String,
    acl: String,
    public_acl: String,
}

fn function_catalog(admin: &Sql) -> FunctionCatalog {
    let rows = admin.batch(
        "SELECT pg_catalog.pg_get_functiondef(p.oid),
                pg_catalog.pg_get_function_identity_arguments(p.oid),
                pg_catalog.format_type(p.prorettype, NULL),
                p.prosecdef::text, p.provolatile::text, p.proparallel::text,
                l.lanname,
                coalesce(pg_catalog.array_to_string(p.proconfig, '|'), ''),
                pg_catalog.pg_get_userbyid(p.proowner),
                coalesce(pg_catalog.array_to_string(p.proacl, ';'), ''),
                CASE WHEN p.proacl IS NULL THEN true
                     ELSE EXISTS (SELECT 1 FROM pg_catalog.aclexplode(p.proacl) a
                                   WHERE a.grantee = 0) END::text
           FROM pg_catalog.pg_proc p
           JOIN pg_catalog.pg_language l ON l.oid = p.prolang
          WHERE p.oid = 'vm.attached()'::pg_catalog.regprocedure",
    );
    assert_eq!(rows.len(), 1, "expected one vm.attached() row: {rows:?}");
    let row = &rows[0];
    FunctionCatalog {
        definition: cell(row, 0),
        arguments: cell(row, 1),
        result: cell(row, 2),
        security_definer: cell(row, 3),
        volatility: cell(row, 4),
        parallel: cell(row, 5),
        language: cell(row, 6),
        config: cell(row, 7),
        owner: cell(row, 8),
        acl: cell(row, 9),
        public_acl: cell(row, 10),
    }
}

fn function_privileges(admin: &Sql, db: &OwnDatabase) -> [String; 9] {
    let platform = format!("{}_platform", db.name);
    let row = admin
        .batch(&format!(
            "SELECT
               pg_catalog.has_function_privilege({runtime}, 'vm.attached()', 'EXECUTE')::text,
               pg_catalog.has_function_privilege({owner}, 'vm.attached()', 'EXECUTE')::text,
               pg_catalog.has_function_privilege({platform}, 'vm.attached()', 'EXECUTE')::text,
               pg_catalog.has_function_privilege({runtime}, 'vm.identity()', 'EXECUTE')::text,
               pg_catalog.has_function_privilege({owner}, 'vm.identity()', 'EXECUTE')::text,
               pg_catalog.has_schema_privilege({runtime}, 'vm', 'USAGE')::text,
               pg_catalog.has_schema_privilege({owner}, 'vm', 'USAGE')::text,
               pg_catalog.has_table_privilege({runtime}, 'vm.keys', 'SELECT')::text,
               pg_catalog.has_table_privilege({runtime}, 'vm.key_history', 'SELECT')::text",
            runtime = literal(&db.runtime),
            owner = literal(&db.owner),
            platform = literal(&platform)
        ))
        .into_iter()
        .next()
        .unwrap_or_default();
    [
        cell(&row, 0),
        cell(&row, 1),
        cell(&row, 2),
        cell(&row, 3),
        cell(&row, 4),
        cell(&row, 5),
        cell(&row, 6),
        cell(&row, 7),
        cell(&row, 8),
    ]
}

fn formula_checks(catalog: &FunctionCatalog, arm: &str) -> (bool, String) {
    let definition = squash(&catalog.definition);
    let key_calls = definition.matches("vm.transaction_key()").count();
    let sha_calls = definition.matches("pg_catalog.sha256(").count();
    let (current_ok, expected_current) = if arm == "BASE" {
        (
            definition.matches(BASE_CURRENT_TAG).count() == 1
                && !definition.contains(SQL_CURRENT_TAG),
            "base current tag exact once",
        )
    } else {
        (
            definition.matches(SQL_CURRENT_TAG).count() == 1
                && !definition.contains(BASE_CURRENT_TAG),
            "single-SQL current tag exact once",
        )
    };
    let history_ok = definition.matches(HISTORY_TAG).count() == 2;
    let single_key = key_calls == 1;
    let same_hashes = sha_calls == 6;
    let pass = current_ok && history_ok && single_key && same_hashes;
    let observed = format!(
        "{expected_current}={current_ok}; history_tag_twice={history_ok}; key_calls={key_calls}; sha_calls={sha_calls}"
    );
    (pass, observed)
}

fn apply_control_ctx(sql: &Sql, identity: &str, source: &str) {
    let statement = format!(
        "WITH i AS (SELECT {}::text AS id),
              s AS ({}),
              set_ctx AS (
                SELECT pg_catalog.set_config('vm.ctx',
                  pg_catalog.encode(pg_catalog.sha256(s.k2 || pg_catalog.sha256(
                    s.k1 || pg_catalog.convert_to(
                      'vm.ctx v1' || pg_catalog.chr(10) || vm.transaction_key()
                      || pg_catalog.chr(10) || i.id, 'UTF8'))), 'hex') || i.id,
                  true) AS ctx
                  FROM s, i
              )
         SELECT length(ctx)::text FROM set_ctx",
        literal(identity),
        source
    );
    let length = sql.value(&statement).unwrap_or_default();
    let parsed: usize = length.parse().unwrap_or(0);
    assert!(
        parsed > 64,
        "control context was not attached (length {parsed})"
    );
}

fn control_identity(request: &str) -> String {
    json!({
        "user_id": alice().id,
        "application": APP,
        "actor": "user",
        "request": request,
    })
    .to_string()
}

fn refusal(sql: &Sql, statement: &str) -> (String, String) {
    match attempt(sql, statement) {
        Ok(_) => ("none".to_owned(), "succeeded".to_owned()),
        Err(DbError { code, message }) => (code, message),
    }
}

fn is_no_identity(refusal: &(String, String)) -> bool {
    refusal.0 == NO_IDENTITY && refusal.1 == NO_IDENTITY_MESSAGE
}

fn identity_values(sql: &Sql, statement: &str) -> Result<Vec<String>, DbError> {
    attempt(sql, statement).map(|rows| {
        rows.first()
            .map(|row| (0..row.len()).map(|i| cell(row, i)).collect())
            .unwrap_or_default()
    })
}

fn identity_matches(sql: &Sql, statement: &str, request: &str) -> (bool, String) {
    match identity_values(sql, statement) {
        Ok(values) => {
            let expected = vec![
                alice().id,
                APP.to_owned(),
                "user".to_owned(),
                request.to_owned(),
            ];
            let pass = values == expected;
            (
                pass,
                if pass {
                    "alice/board/user/control".to_owned()
                } else {
                    values.join("/")
                },
            )
        }
        Err(error) => (false, format!("{}:{}", error.code, error.message)),
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "test probe writes a control row with the block metadata columns"
)]
fn record_result(
    controls: &mut BufWriter<File>,
    arm: &str,
    holders: usize,
    position: usize,
    scope: &str,
    check: &str,
    expected: &str,
    pass: bool,
    observed: String,
) {
    control(
        controls, arm, holders, position, scope, check, expected, &observed, pass,
    );
}

fn behavior_controls(
    db: &OwnDatabase,
    arm: &str,
    holders: usize,
    position: usize,
    controls: &mut BufWriter<File>,
) {
    // Direct calls under runtime and owner roles are refused exactly as before.
    for (role, check) in [
        (&db.runtime, "runtime_direct_attached_refused"),
        (&db.owner, "owner_direct_attached_refused"),
    ] {
        let sql = db.superuser();
        sql.batch(&format!("SET ROLE {}", ident(role)));
        sql.batch("BEGIN");
        let got = refusal(&sql, "SELECT * FROM vm.attached()");
        sql.batch("ROLLBACK");
        let pass = got.0 == "42501" && got.1.contains("permission denied");
        record_result(
            controls,
            arm,
            holders,
            position,
            "authorization",
            check,
            "42501:permission denied for function attached",
            pass,
            format!("{}:{}", got.0, got.1),
        );
    }

    // Missing, short and forged contexts raise the same VM001 error and message.
    let sql = db.superuser();
    sql.batch(&format!("SET ROLE {}", ident(&db.runtime)));
    let cases = [
        ("no_ctx_refused", None),
        ("short_ctx_refused", Some("short".to_owned())),
        (
            "forged_ctx_refused",
            Some(format!(
                "{}{}",
                "0".repeat(64),
                r#"{"user_id":"alice","application":"board","actor":"user","request":"forged"}"#
            )),
        ),
    ];
    for (check, context) in cases {
        sql.batch("BEGIN");
        if let Some(context) = context {
            sql.batch(&format!(
                "SELECT pg_catalog.set_config('vm.ctx', {}, true)",
                literal(&context)
            ));
        }
        let got = refusal(&sql, "SELECT * FROM vm.identity()");
        sql.batch("ROLLBACK");
        record_result(
            controls,
            arm,
            holders,
            position,
            "exceptions",
            check,
            "VM001:no verifiable identity is attached to this transaction",
            is_no_identity(&got),
            format!("{}:{}", got.0, got.1),
        );
    }

    // Current read-write verification under runtime and owner roles, with a
    // hostile session search_path to show the function's own search_path holds.
    for (role, check) in [
        (&db.runtime, "current_rw_identity_runtime"),
        (&db.owner, "current_rw_identity_owner"),
    ] {
        let sql = db.superuser();
        sql.batch("BEGIN");
        apply_control_ctx(
            &sql,
            &control_identity(CURRENT_RW_REQUEST),
            CURRENT_KEY_SOURCE,
        );
        sql.batch("SET LOCAL search_path = pg_catalog");
        sql.batch(&format!("SET LOCAL ROLE {}", ident(role)));
        let (pass, observed) =
            identity_matches(&sql, "SELECT * FROM vm.identity()", CURRENT_RW_REQUEST);
        sql.batch("ROLLBACK");
        record_result(
            controls,
            arm,
            holders,
            position,
            "branches",
            check,
            "alice/board/user/control",
            pass,
            observed,
        );
    }

    // Current read-only verification.
    let sql = db.superuser();
    sql.batch("BEGIN TRANSACTION READ ONLY");
    apply_control_ctx(
        &sql,
        &control_identity(CURRENT_RO_REQUEST),
        CURRENT_KEY_SOURCE,
    );
    sql.batch(&format!("SET LOCAL ROLE {}", ident(&db.runtime)));
    let (pass, observed) =
        identity_matches(&sql, "SELECT * FROM vm.identity()", CURRENT_RO_REQUEST);
    sql.batch("ROLLBACK");
    record_result(
        controls,
        arm,
        holders,
        position,
        "branches",
        "current_ro_identity",
        "alice/board/user/control",
        pass,
        observed,
    );

    // Retired read-write and read-only branches: open both transactions before
    // rotation under the old key, rotate through vm.rotate_keys recording the
    // read-only key, then verify both old transactions through retired rows.
    let rw = db.superuser();
    let ro = db.superuser();
    let admin = db.superuser();

    rw.batch("BEGIN");
    apply_control_ctx(
        &rw,
        &control_identity(RETIRED_RW_REQUEST),
        CURRENT_KEY_SOURCE,
    );
    let rw_xid = rw
        .value("SELECT pg_catalog.pg_current_xact_id()::text")
        .unwrap_or_default();
    rw.batch(&format!("SET LOCAL ROLE {}", ident(&db.runtime)));
    let (pre_rw_pass, pre_rw_observed) =
        identity_matches(&rw, "SELECT * FROM vm.identity()", RETIRED_RW_REQUEST);

    ro.batch("BEGIN TRANSACTION READ ONLY");
    apply_control_ctx(
        &ro,
        &control_identity(RETIRED_RO_REQUEST),
        CURRENT_KEY_SOURCE,
    );
    let ro_key = ro.value("SELECT vm.transaction_key()").unwrap_or_default();
    ro.batch(&format!("SET LOCAL ROLE {}", ident(&db.runtime)));
    let (pre_ro_pass, pre_ro_observed) =
        identity_matches(&ro, "SELECT * FROM vm.identity()", RETIRED_RO_REQUEST);

    let generation = admin
        .value(&format!(
            "SELECT generation::text FROM vm.rotate_keys({}, ARRAY[{}]::text[])",
            literal("single-sql-control"),
            literal(&ro_key)
        ))
        .unwrap_or_default();
    let rotation_rows = admin.batch(&format!(
        "SELECT count(*)::text,
                coalesce(bool_or(retired_before_xid > {}::xid8), false)::text,
                coalesce(bool_or({} = ANY(read_only_transactions)), false)::text
           FROM vm.key_history",
        literal(&rw_xid),
        literal(&ro_key)
    ));
    let rotation_row = rotation_rows.first().cloned().unwrap_or_default();
    let history_count = cell(&rotation_row, 0);
    let order_ok = cell(&rotation_row, 1);
    let reader_ok = cell(&rotation_row, 2);
    let rotation_pass =
        generation == "2" && history_count == "1" && order_ok == "true" && reader_ok == "true";
    let rotation_observed = format!(
        "generation={generation}; history={history_count}; retired_after_rw_xid={order_ok}; reader_recorded={reader_ok}"
    );

    let (post_rw_pass, post_rw_observed) =
        identity_matches(&rw, "SELECT * FROM vm.identity()", RETIRED_RW_REQUEST);
    let (post_ro_pass, post_ro_observed) =
        identity_matches(&ro, "SELECT * FROM vm.identity()", RETIRED_RO_REQUEST);

    rw.batch("ROLLBACK");
    ro.batch("ROLLBACK");
    drop(rw);
    drop(ro);

    record_result(
        controls,
        arm,
        holders,
        position,
        "retired",
        "pre_rotation_rw_identity",
        "alice/board/user/control",
        pre_rw_pass,
        pre_rw_observed,
    );
    record_result(
        controls,
        arm,
        holders,
        position,
        "retired",
        "pre_rotation_ro_identity",
        "alice/board/user/control",
        pre_ro_pass,
        pre_ro_observed,
    );
    record_result(
        controls,
        arm,
        holders,
        position,
        "retired",
        "rotation_retired_row",
        "generation=2; history=1; retired_after_rw_xid=true; reader_recorded=true",
        rotation_pass,
        rotation_observed,
    );
    record_result(
        controls,
        arm,
        holders,
        position,
        "retired",
        "retired_rw_identity",
        "alice/board/user/control",
        post_rw_pass,
        post_rw_observed,
    );
    record_result(
        controls,
        arm,
        holders,
        position,
        "retired",
        "retired_ro_identity",
        "alice/board/user/control",
        post_ro_pass,
        post_ro_observed,
    );

    // A new read-write transaction cannot use the retired key; a new read-only
    // transaction also cannot use it because it was not recorded as a reader.
    let old_rw = db.superuser();
    old_rw.batch("BEGIN");
    apply_control_ctx(
        &old_rw,
        &control_identity(RETIRED_RW_REQUEST),
        RETIRED_KEY_SOURCE,
    );
    old_rw.batch(&format!("SET LOCAL ROLE {}", ident(&db.runtime)));
    let old_rw_refusal = refusal(&old_rw, "SELECT * FROM vm.identity()");
    old_rw.batch("ROLLBACK");

    let old_ro = db.superuser();
    old_ro.batch("BEGIN TRANSACTION READ ONLY");
    apply_control_ctx(
        &old_ro,
        &control_identity(RETIRED_RO_REQUEST),
        RETIRED_KEY_SOURCE,
    );
    old_ro.batch(&format!("SET LOCAL ROLE {}", ident(&db.runtime)));
    let old_ro_refusal = refusal(&old_ro, "SELECT * FROM vm.identity()");
    old_ro.batch("ROLLBACK");

    record_result(
        controls,
        arm,
        holders,
        position,
        "retired",
        "new_rw_old_key_refused",
        "VM001:no verifiable identity is attached to this transaction",
        is_no_identity(&old_rw_refusal),
        format!("{}:{}", old_rw_refusal.0, old_rw_refusal.1),
    );
    record_result(
        controls,
        arm,
        holders,
        position,
        "retired",
        "new_ro_old_key_refused",
        "VM001:no verifiable identity is attached to this transaction",
        is_no_identity(&old_ro_refusal),
        format!("{}:{}", old_ro_refusal.0, old_ro_refusal.1),
    );

    // New transactions verify with the current key.
    let new_rw = db.superuser();
    new_rw.batch("BEGIN");
    apply_control_ctx(
        &new_rw,
        &control_identity(CURRENT_RW_REQUEST),
        CURRENT_KEY_SOURCE,
    );
    new_rw.batch(&format!("SET LOCAL ROLE {}", ident(&db.runtime)));
    let (new_rw_pass, new_rw_observed) =
        identity_matches(&new_rw, "SELECT * FROM vm.identity()", CURRENT_RW_REQUEST);
    new_rw.batch("ROLLBACK");

    let new_ro = db.superuser();
    new_ro.batch("BEGIN TRANSACTION READ ONLY");
    apply_control_ctx(
        &new_ro,
        &control_identity(CURRENT_RO_REQUEST),
        CURRENT_KEY_SOURCE,
    );
    new_ro.batch(&format!("SET LOCAL ROLE {}", ident(&db.runtime)));
    let (new_ro_pass, new_ro_observed) =
        identity_matches(&new_ro, "SELECT * FROM vm.identity()", CURRENT_RO_REQUEST);
    new_ro.batch("ROLLBACK");

    record_result(
        controls,
        arm,
        holders,
        position,
        "retired",
        "new_rw_current_identity",
        "alice/board/user/control",
        new_rw_pass,
        new_rw_observed,
    );
    record_result(
        controls,
        arm,
        holders,
        position,
        "retired",
        "new_ro_current_identity",
        "alice/board/user/control",
        new_ro_pass,
        new_ro_observed,
    );

    // Cleanup: both pre-rotation transactions have ended, so prune removes the
    // retired row and current-key verification keeps working.
    let pruned = admin
        .value("SELECT vm.prune_key_history()::text")
        .unwrap_or_default();
    let remaining = admin
        .value("SELECT count(*)::text FROM vm.key_history")
        .unwrap_or_default();
    let generation_after = admin
        .value("SELECT generation::text FROM vm.keys")
        .unwrap_or_default();
    let cleanup_pass = pruned == "1" && remaining == "0" && generation_after == "2";
    record_result(
        controls,
        arm,
        holders,
        position,
        "cleanup",
        "prune_retired_after_transactions",
        "removed=1; remaining=0; generation=2",
        cleanup_pass,
        format!("removed={pruned}; remaining={remaining}; generation={generation_after}"),
    );

    let after = db.superuser();
    after.batch("BEGIN");
    apply_control_ctx(
        &after,
        &control_identity(CURRENT_RW_REQUEST),
        CURRENT_KEY_SOURCE,
    );
    after.batch(&format!("SET LOCAL ROLE {}", ident(&db.runtime)));
    let (after_pass, after_observed) =
        identity_matches(&after, "SELECT * FROM vm.identity()", CURRENT_RW_REQUEST);
    after.batch("ROLLBACK");
    record_result(
        controls,
        arm,
        holders,
        position,
        "cleanup",
        "after_prune_current_rw_identity",
        "alice/board/user/control",
        after_pass,
        after_observed,
    );
}

#[test]
fn measure_current_key_block() {
    let arm = env_required("PAIR_ARM");
    assert!(
        arm == "BASE" || arm == "SQL",
        "PAIR_ARM must be BASE or SQL, got {arm:?}"
    );
    let holders: usize = env_required("PAIR_HOLDERS")
        .parse()
        .expect("PAIR_HOLDERS integer");
    let position: usize = env_required("PAIR_POSITION")
        .parse()
        .expect("PAIR_POSITION integer");
    let raw_path = PathBuf::from(env_required("PAIR_RAW_OUT"));
    let controls_path = PathBuf::from(env_required("PAIR_CONTROLS_OUT"));
    let raw_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&raw_path)
        .expect("create raw output");
    let controls_file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&controls_path)
        .expect("create controls output");
    let mut raw = BufWriter::new(raw_file);
    let mut controls = BufWriter::new(controls_file);
    writeln!(
        raw,
        "arm,holders,position,transaction,turn,pid,xid,request_us,baseline_us,repeat_us,call_us,read_us,attached_us,key_us,attached_calls,key_calls,capture_calls,capture_pair_calls,capture_guard_calls"
    )
    .unwrap();
    writeln!(
        controls,
        "arm,holders,position,scope,check,expected,observed,pass"
    )
    .unwrap();

    let migrations = [Migration::new(
        "0004_current_key_single_sql",
        &MEASUREMENT_SQL,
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
    let admin = t.own.superuser();
    let cluster_admin = Sql::connect(&shared().url("postgres")).expect("cluster admin connect");
    let holder_sessions = if holders == 0 {
        Holders {
            sessions: Vec::new(),
        }
    } else {
        assert_eq!(holders, LOCK_HOLDERS);
        Holders::open(holders)
    };
    holder_sessions.verify(
        &cluster_admin,
        holders,
        &mut controls,
        &arm,
        holders,
        position,
        "setup",
    );

    // Validate and, only for SQL, replace the function in this disposable own
    // database. Production files and the BASE arm are untouched.
    let before = function_catalog(&admin);
    let (base_formula_pass, base_formula_observed) = formula_checks(&before, "BASE");
    record_result(
        &mut controls,
        &arm,
        holders,
        position,
        "function",
        "base_function_formula",
        "base current tag exact once; history_tag_twice=true; key_calls=1; sha_calls=6",
        base_formula_pass,
        base_formula_observed,
    );
    if arm == "SQL" {
        admin.batch(EXPERIMENTAL_ATTACHED);
    }
    let after = function_catalog(&admin);
    let (formula_pass, formula_observed) = formula_checks(&after, &arm);
    record_result(
        &mut controls,
        &arm,
        holders,
        position,
        "function",
        "arm_function_formula",
        if arm == "BASE" {
            "base current tag exact once; history_tag_twice=true; key_calls=1; sha_calls=6"
        } else {
            "single-SQL current tag exact once; history_tag_twice=true; key_calls=1; sha_calls=6"
        },
        formula_pass,
        formula_observed,
    );

    let platform_role = format!("{}_platform", t.own.name);
    let metadata_pass = before.arguments == after.arguments
        && before.result == after.result
        && before.security_definer == after.security_definer
        && before.volatility == after.volatility
        && before.parallel == after.parallel
        && before.language == after.language
        && before.config == after.config
        && before.owner == after.owner
        && before.acl == after.acl
        && before.public_acl == after.public_acl
        && after.arguments.is_empty()
        && after.result == "jsonb"
        && after.security_definer == "true"
        && after.volatility == "v"
        && after.parallel == "u"
        && after.language == "plpgsql"
        && after.config == "search_path=pg_catalog, pg_temp"
        && after.owner == platform_role
        && after.public_acl == "false";
    record_result(
        &mut controls,
        &arm,
        holders,
        position,
        "function",
        "function_catalog_metadata",
        "same arguments/result/definer/volatility/parallel/language/search_path/owner/acl; owner=platform; public=false",
        metadata_pass,
        format!(
            "same_before_after={}; args={:?}; result={}; definer={}; volatility={}; parallel={}; language={}; config={}; owner={}; public_acl={}",
            before.arguments == after.arguments
                && before.result == after.result
                && before.security_definer == after.security_definer
                && before.volatility == after.volatility
                && before.parallel == after.parallel
                && before.language == after.language
                && before.config == after.config
                && before.owner == after.owner
                && before.acl == after.acl
                && before.public_acl == after.public_acl,
            after.arguments,
            after.result,
            after.security_definer,
            after.volatility,
            after.parallel,
            after.language,
            after.config,
            after.owner,
            after.public_acl
        ),
    );

    let privileges = function_privileges(&admin, &t.own);
    let expected_privileges = [
        "false", "false", "true", "true", "true", "true", "true", "false", "false",
    ];
    record_result(
        &mut controls,
        &arm,
        holders,
        position,
        "function",
        "function_privileges",
        "attached runtime/owner/platform=false/false/true; identity runtime/owner=true/true; schema usage runtime/owner=true/true; vm tables runtime=false/false",
        privileges
            .iter()
            .map(String::as_str)
            .eq(expected_privileges),
        privileges.join("|"),
    );

    let step = step(
        "execute",
        json!({
            "own": true,
            "as": "user",
            "sql": "SELECT public.pair_measure() AS sample",
        }),
    );
    let mut expected_pid: Option<i64> = None;
    let mut seen_xids = BTreeSet::new();
    for transaction in 0..(WARMUP + TRANSACTIONS) {
        let began = Instant::now();
        let (response, answers) = t.run(&alice(), APP, &[step.clone()]);
        let request_us = began.elapsed().as_micros();
        assert_eq!(response.status, 200, "{}", response.describe());
        assert_eq!(answers.len(), 1, "{answers:?}");
        let sample = sample_from_answer(&answers[0]);
        if let Some(pid) = expected_pid {
            assert_eq!(pid, sample.pid, "backend changed across transactions");
        } else {
            expected_pid = Some(sample.pid);
        }
        if transaction >= WARMUP {
            assert!(
                seen_xids.insert(sample.xid.clone()),
                "measured transaction repeated xid {}",
                sample.xid
            );
            for turn in 0..3 {
                writeln!(
                    raw,
                    "{}",
                    [
                        arm.clone(),
                        holders.to_string(),
                        position.to_string(),
                        (transaction - WARMUP + 1).to_string(),
                        (turn + 1).to_string(),
                        sample.pid.to_string(),
                        sample.xid.clone(),
                        request_us.to_string(),
                        format!("{:.3}", sample.baseline_us),
                        format!("{:.3}", sample.repeat_us),
                        format!("{:.3}", sample.call_us[turn]),
                        format!("{:.3}", sample.read_us[turn]),
                        format!("{:.3}", sample.attached_us[turn]),
                        format!("{:.3}", sample.key_us[turn]),
                        sample.attached_calls[turn].to_string(),
                        sample.key_calls[turn].to_string(),
                        sample.capture_calls[turn].to_string(),
                        sample.pair_calls[turn].to_string(),
                        sample.guard_calls[turn].to_string(),
                    ]
                    .iter()
                    .map(|value| csv_field(value))
                    .collect::<Vec<_>>()
                    .join(",")
                )
                .unwrap();
            }
        }
    }
    raw.flush().unwrap();
    let expected_pid = expected_pid.expect("at least one transaction");
    control(
        &mut controls,
        &arm,
        holders,
        position,
        "probe",
        "same_backend",
        "one pid across 10 transactions",
        &format!("pid={expected_pid}"),
        true,
    );
    control(
        &mut controls,
        &arm,
        holders,
        position,
        "probe",
        "distinct_xids",
        &TRANSACTIONS.to_string(),
        &seen_xids.len().to_string(),
        seen_xids.len() == TRANSACTIONS,
    );
    control(
        &mut controls,
        &arm,
        holders,
        position,
        "probe",
        "attribution_and_call_controls",
        "10 transactions x 3 updates, attached=1/key=1/capture=1/pair=1/guard>=1",
        "all samples passed",
        true,
    );

    let expected_updates =
        INITIAL_VALUE + i64::try_from((WARMUP + TRANSACTIONS) * 3).expect("updates count");
    let final_value = admin
        .value("SELECT value::text FROM public.pair_items WHERE id = 1")
        .unwrap_or_default();
    control(
        &mut controls,
        &arm,
        holders,
        position,
        "history",
        "final_value",
        &expected_updates.to_string(),
        &final_value,
        final_value == expected_updates.to_string(),
    );

    let rows = history(&t.own);
    control(
        &mut controls,
        &arm,
        holders,
        position,
        "history",
        "row_count",
        &format!("{}", (WARMUP + TRANSACTIONS) * 3),
        &format!("{}", rows.len()),
        rows.len() == (WARMUP + TRANSACTIONS) * 3,
    );
    let mut previous = INITIAL_VALUE;
    let mut attribution_ok = true;
    let mut changes_ok = true;
    let mut sequence_ok = true;
    for row in &rows {
        attribution_ok &= row["table_name"] == "pair_items"
            && row["kind"] == "update"
            && row["user_id"] == alice().id
            && row["actor"] == "user"
            && row["application"] == APP
            && row["request"].as_str().is_some();
        changes_ok &= row["key"] == json!({"id": 1})
            && row["changed"] == json!(["value"])
            && row["old"]["id"] == 1
            && row["new"]["id"] == 1
            && row["old"]["value"].as_i64() == Some(previous)
            && row["new"]["value"].as_i64() == Some(previous + 1);
        let next = row["new"]["value"].as_i64().unwrap_or(-1);
        sequence_ok &= next == previous + 1;
        previous = next;
    }
    control(
        &mut controls,
        &arm,
        holders,
        position,
        "history",
        "attribution",
        "every row board/alice/user with request",
        if attribution_ok {
            "all match"
        } else {
            "mismatch"
        },
        attribution_ok,
    );
    control(
        &mut controls,
        &arm,
        holders,
        position,
        "history",
        "one_value_changed",
        "key id=1, changed [value], old+1=new",
        if changes_ok { "all match" } else { "mismatch" },
        changes_ok,
    );
    control(
        &mut controls,
        &arm,
        holders,
        position,
        "history",
        "sequence",
        &format!("values 1..{}", (WARMUP + TRANSACTIONS) * 3),
        &format!("last={previous}"),
        sequence_ok && previous == expected_updates,
    );

    holder_sessions.verify(
        &cluster_admin,
        holders,
        &mut controls,
        &arm,
        holders,
        position,
        "measurement_end",
    );
    holder_sessions.finish(
        &cluster_admin,
        &mut controls,
        &arm,
        holders,
        position,
        "cleanup",
    );

    // Semantic, retired-branch and cleanup controls run after the timed
    // current-key measurements: the rotation changes the disposable database's
    // current key and the program is not used for these direct SQL checks.
    behavior_controls(&t.own, &arm, holders, position, &mut controls);
    raw.flush().unwrap();
    controls.flush().unwrap();
    println!(
        "block arm={arm} holders={holders} position={position} samples={}",
        TRANSACTIONS * 3
    );
}
