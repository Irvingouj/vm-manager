//! Bounded low-overhead F/P1/P2 probe for
//! docs/research/history-current-key-low-overhead.md.
//!
//! One block creates a disposable own database through the real program and
//! measures wrapper-inclusive timings with `track_functions=none` for validation
//! (`vm.identity()`), a changed single-row captured UPDATE and a neutral
//! statement. Exact VM function call counts are calibrated separately after
//! the timed rounds with `track_functions=all` and rollback.
//!
//! Environment: LO_HOLDERS, LO_POSITION, LO_RAW_OUT, LO_CONTROLS_OUT.
//! No secret or captured value is written.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use blackbox::history::{APP, history};
use blackbox::own_database::{Migration, OwnDatabase, ident, literal};
use blackbox::people::alice;
use blackbox::postgres::shared;
use blackbox::sql::{DbError, Sql};
use blackbox::transactions::{Target, Txs, begin, commit, query_in};
use blackbox::vm::VmOptions;
use blackbox::wait;
use serde_json::Value;

const LOCK_HOLDERS: usize = 24;
const LOCKS_PER_HOLDER: i64 = 16;
const ROUNDS: usize = 9;
const CAPTURED_UPDATES_PER_ROUND: usize = 4;

const CURRENT_KEY_SOURCE: &str = "SELECT k1, k2 FROM vm.keys";

const MEASUREMENT_SQL: [&str; 4] = [
    "CREATE TABLE public.pair_items (id integer PRIMARY KEY, value integer NOT NULL);",
    "INSERT INTO public.pair_items VALUES (1, 0);",
    r#"CREATE FUNCTION public.low_overhead_measure_identity()
RETURNS TABLE (elapsed_us text, pid text, xid text, tracking text)
LANGUAGE plpgsql VOLATILE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
  v_start timestamptz;
  v_end timestamptz;
  v_user text;
  v_app text;
  v_actor text;
  v_request text;
BEGIN
  v_start := pg_catalog.clock_timestamp();
  SELECT i.user_id, i.application, i.actor, i.request
    INTO v_user, v_app, v_actor, v_request
    FROM vm.identity() i;
  v_end := pg_catalog.clock_timestamp();
  IF NOT FOUND OR v_user <> 'alice' OR v_app <> 'board'
     OR v_actor <> 'user' OR v_request IS NULL OR v_request = '' THEN
    RAISE EXCEPTION 'identity wrapper validation failed';
  END IF;
  RETURN QUERY SELECT
    pg_catalog.round(extract(epoch FROM v_end - v_start) * 1000000, 3)::text,
    pg_catalog.pg_backend_pid()::text,
    pg_catalog.pg_current_xact_id()::text,
    pg_catalog.current_setting('track_functions');
END
$f$;"#,
    r#"CREATE FUNCTION public.low_overhead_measure_captured()
RETURNS TABLE (elapsed_us text, pid text, xid text, tracking text)
LANGUAGE plpgsql VOLATILE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
  v_start timestamptz;
  v_end timestamptz;
  v_after integer;
  v_affected integer;
BEGIN
  v_start := pg_catalog.clock_timestamp();
  UPDATE public.pair_items SET value = value + 1 WHERE id = 1
    RETURNING value INTO v_after;
  v_end := pg_catalog.clock_timestamp();
  GET DIAGNOSTICS v_affected = ROW_COUNT;
  IF v_affected <> 1 OR v_after IS NULL THEN
    RAISE EXCEPTION 'captured update wrapper changed %, expected 1 row', v_affected;
  END IF;
  RETURN QUERY SELECT
    pg_catalog.round(extract(epoch FROM v_end - v_start) * 1000000, 3)::text,
    pg_catalog.pg_backend_pid()::text,
    pg_catalog.pg_current_xact_id()::text,
    pg_catalog.current_setting('track_functions');
END
$f$;"#,
];

const NEUTRAL_SQL: &str = r#"CREATE FUNCTION public.low_overhead_measure_neutral()
RETURNS TABLE (elapsed_us text, pid text, xid text, tracking text)
LANGUAGE plpgsql VOLATILE
SET search_path = pg_catalog, pg_temp
AS $f$
DECLARE
  v_start timestamptz;
  v_end timestamptz;
  v_value integer;
BEGIN
  v_start := pg_catalog.clock_timestamp();
  SELECT 1 INTO v_value;
  v_end := pg_catalog.clock_timestamp();
  RETURN QUERY SELECT
    pg_catalog.round(extract(epoch FROM v_end - v_start) * 1000000, 3)::text,
    pg_catalog.pg_backend_pid()::text,
    pg_catalog.pg_current_xact_id()::text,
    pg_catalog.current_setting('track_functions');
END
$f$;"#;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Arm {
    First,
    P1,
    P2,
}

impl Arm {
    fn name(self) -> &'static str {
        match self {
            Self::First => "F",
            Self::P1 => "P1",
            Self::P2 => "P2",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MeasureKind {
    Identity,
    Captured,
    Neutral,
}

impl MeasureKind {
    fn name(self) -> &'static str {
        match self {
            Self::Identity => "identity",
            Self::Captured => "captured",
            Self::Neutral => "neutral",
        }
    }

    fn sql(self) -> &'static str {
        match self {
            Self::Identity => "SELECT * FROM public.low_overhead_measure_identity()",
            Self::Captured => "SELECT * FROM public.low_overhead_measure_captured()",
            Self::Neutral => "SELECT * FROM public.low_overhead_measure_neutral()",
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct Cell {
    arm: Arm,
    kind: MeasureKind,
}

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

#[derive(Debug, Clone)]
struct Observation {
    elapsed_us: f64,
    pid: String,
    xid: String,
    tracking: String,
}

fn parse_observation(answer: &Value, context: &str) -> Observation {
    let row = answer["ok"]["rows"]
        .get(0)
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("{context}: expected one row, got {answer}"));
    let text = |index: usize| -> String {
        row.get(index)
            .and_then(Value::as_str)
            .unwrap_or_else(|| panic!("{context}: field {index} missing in {answer}"))
            .to_owned()
    };
    let elapsed_text = text(0);
    let elapsed_us = parse_nonnegative(&elapsed_text, "elapsed_us");
    let pid = text(1);
    let xid = text(2);
    let tracking = text(3);
    assert!(pid.parse::<i64>().is_ok(), "{context}: bad pid {pid:?}");
    assert!(xid.parse::<u128>().is_ok(), "{context}: bad xid {xid:?}");
    Observation {
        elapsed_us,
        pid,
        xid,
        tracking,
    }
}

fn assertion_answer(answer: &Value, context: &str) {
    assert!(
        answer.get("error").is_none(),
        "{context}: operation returned an error: {answer}"
    );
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

    fn verify(
        &self,
        admin: &Sql,
        count: usize,
        controls: &mut BufWriter<File>,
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
        record(
            controls,
            holders,
            position,
            "holders",
            &format!("{context}/locked_sessions"),
            &expected,
            &observed,
            pass,
        );
        assert!(
            pass,
            "holders control failed at {context}: expected {expected}, observed {observed}"
        );
    }

    fn finish(
        self,
        admin: &Sql,
        controls: &mut BufWriter<File>,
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
        record(
            controls,
            holders,
            position,
            "holders",
            &format!("{context}/cleanup"),
            "advisory_locks=none; holder_sessions=0",
            &observed,
            pass,
        );
        assert!(pass, "holder cleanup failed at {context}: {observed}");
    }
}

fn record(
    controls: &mut BufWriter<File>,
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
        "control failed holders {holders} position {position} {scope}/{check}: expected {expected}, observed {observed}"
    );
}

fn base_cells(position: usize) -> Vec<Cell> {
    let mut cells = Vec::new();
    for arm in [Arm::First, Arm::P1, Arm::P2] {
        for kind in [
            MeasureKind::Identity,
            MeasureKind::Captured,
            MeasureKind::Neutral,
        ] {
            cells.push(Cell { arm, kind });
        }
    }
    if position % 2 == 0 {
        cells.reverse();
    }
    cells
}

fn transaction_steps(arm: Arm, kind: MeasureKind) -> (Vec<Value>, usize) {
    let mut steps = vec![begin(Target::Own("user"), "write", "lo")];
    if arm != Arm::First {
        steps.push(query_in("lo", "SELECT 1"));
    }
    if arm == Arm::P2 {
        steps.push(query_in("lo", kind.sql()));
    }
    let timed_index = steps.len();
    steps.push(query_in("lo", kind.sql()));
    steps.push(commit("lo"));
    (steps, timed_index)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct VmCalls {
    attached: i64,
    transaction_key: i64,
    capture: i64,
    capture_pair: i64,
    capture_guard: i64,
}

impl VmCalls {
    fn label(self) -> String {
        format!(
            "attached={}; transaction_key={}; capture={}; capture_pair={}; capture_guard={}",
            self.attached,
            self.transaction_key,
            self.capture,
            self.capture_pair,
            self.capture_guard
        )
    }

    fn sub(self, before: Self) -> Self {
        Self {
            attached: self.attached - before.attached,
            transaction_key: self.transaction_key - before.transaction_key,
            capture: self.capture - before.capture,
            capture_pair: self.capture_pair - before.capture_pair,
            capture_guard: self.capture_guard - before.capture_guard,
        }
    }
}

fn vm_calls(sql: &Sql) -> VmCalls {
    let rows = sql.batch(
        "SELECT
           coalesce(sum(calls) FILTER (WHERE funcname = 'attached'), 0)::text,
           coalesce(sum(calls) FILTER (WHERE funcname = 'transaction_key'), 0)::text,
           coalesce(sum(calls) FILTER (WHERE funcname = 'capture'), 0)::text,
           coalesce(sum(calls) FILTER (WHERE funcname = 'capture_pair'), 0)::text,
           coalesce(sum(calls) FILTER (WHERE funcname = 'capture_guard'), 0)::text
         FROM pg_catalog.pg_stat_xact_user_functions
         WHERE schemaname = 'vm'",
    );
    let row = rows.first().expect("vm_calls aggregate row");
    let parse = |index: usize| -> i64 {
        cell(row, index)
            .parse()
            .unwrap_or_else(|e| panic!("bad vm call count at {index}: {e}"))
    };
    VmCalls {
        attached: parse(0),
        transaction_key: parse(1),
        capture: parse(2),
        capture_pair: parse(3),
        capture_guard: parse(4),
    }
}

fn control_identity(request: &str) -> String {
    serde_json::json!({
        "user_id": alice().id,
        "application": APP,
        "actor": "user",
        "request": request,
    })
    .to_string()
}

fn apply_control_ctx(sql: &Sql, identity: &str) {
    let statement = format!(
        "WITH i AS (SELECT {}::text AS id),
              s AS ({CURRENT_KEY_SOURCE}),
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
    );
    let length = sql.value(&statement).unwrap_or_default();
    let parsed: usize = length.parse().unwrap_or(0);
    assert!(
        parsed > 64,
        "calibration context was not attached (length {parsed})"
    );
}

fn calibrate_target(
    db: &OwnDatabase,
    kind: MeasureKind,
    request: &str,
) -> (Observation, VmCalls, Result<(), DbError>) {
    let sql = db.superuser();
    sql.batch("SET track_functions = 'all'");
    sql.batch("BEGIN");
    if kind != MeasureKind::Neutral {
        apply_control_ctx(&sql, &control_identity(request));
    }
    sql.batch(&format!("SET LOCAL ROLE {}", ident(&db.runtime)));
    let before = vm_calls(&sql);
    let observation = match sql.try_coded(kind.sql()) {
        Ok(rows) => {
            let row = rows.first().expect("calibration wrapper row");
            let elapsed_text = cell(row, 0);
            let elapsed_us = parse_nonnegative(&elapsed_text, "calibration elapsed_us");
            let pid = cell(row, 1);
            let xid = cell(row, 2);
            let tracking = cell(row, 3);
            assert!(pid.parse::<i64>().is_ok(), "calibration bad pid {pid:?}");
            assert!(xid.parse::<u128>().is_ok(), "calibration bad xid {xid:?}");
            let observation = Observation {
                elapsed_us,
                pid,
                xid,
                tracking,
            };
            let after = vm_calls(&sql);
            sql.batch("ROLLBACK");
            return (observation.clone(), after.sub(before), Ok(()));
        }
        Err(error) => Err(error),
    };
    sql.batch("ROLLBACK");
    let after = vm_calls(&sql);
    (
        Observation {
            elapsed_us: -1.0,
            pid: String::new(),
            xid: String::new(),
            tracking: String::new(),
        },
        after.sub(before),
        observation,
    )
}

#[test]
fn measure_low_overhead_block() {
    let holders: usize = env_required("LO_HOLDERS")
        .parse()
        .expect("LO_HOLDERS integer");
    let position: usize = env_required("LO_POSITION")
        .parse()
        .expect("LO_POSITION integer");
    let raw_path = PathBuf::from(env_required("LO_RAW_OUT"));
    let controls_path = PathBuf::from(env_required("LO_CONTROLS_OUT"));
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
        "holders,position,round,cell_position,arm,target,pid,xid,tracking,request_us,wrapper_us"
    )
    .unwrap();
    writeln!(
        controls,
        "holders,position,scope,check,expected,observed,pass"
    )
    .unwrap();

    let mut migrations = vec![Migration::new(
        "0004_low_overhead_functions",
        &MEASUREMENT_SQL,
    )];
    migrations.push(Migration::new("0005_low_overhead_neutral", &[NEUTRAL_SQL]));
    let t = Txs::start_with_migrations(&VmOptions::new(), &migrations);
    let instance = t.own.instance();
    instance.batch(&format!(
        "ALTER DATABASE {} SET track_functions = 'none'",
        ident(&t.own.name)
    ));
    instance.batch(&format!(
        "ALTER ROLE {} SET track_functions = 'none'",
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
        holders,
        position,
        "setup",
    );

    let mut expected_pid: Option<String> = None;
    let mut seen_xids = BTreeSet::new();
    let mut measured_xids = BTreeSet::new();
    let mut expected_xids = BTreeSet::new();
    let mut wrapper_calls = 0usize;
    let mut timed_rows = 0usize;
    let mut tracking_none_calls = 0usize;
    let mut valid_elapsed_calls = 0usize;
    let mut p2_xid_matches = 0usize;
    let mut p2_transactions = 0usize;

    let cells = base_cells(position);
    for round in 0..=ROUNDS {
        let start = round % cells.len();
        for offset in 0..cells.len() {
            let cell = cells[(start + offset) % cells.len()];
            let (steps, timed_index) = transaction_steps(cell.arm, cell.kind);
            let began = Instant::now();
            let (response, answers) = t.run(&alice(), APP, &steps);
            let request_us = began.elapsed().as_micros();
            assert_eq!(response.status, 200, "{}", response.describe());
            assert_eq!(answers.len(), steps.len(), "{answers:?}");
            for (index, answer) in answers.iter().enumerate() {
                assertion_answer(answer, &format!("round {round} cell {index}"));
            }

            let timed_context = format!(
                "holders={holders} position={position} round={round} cell={} {}",
                cell.arm.name(),
                cell.kind.name()
            );
            let timed = parse_observation(&answers[timed_index], &timed_context);
            wrapper_calls += 1;
            valid_elapsed_calls += 1;
            tracking_none_calls += usize::from(timed.tracking == "none");
            if let Some(pid) = &expected_pid {
                assert_eq!(
                    pid, &timed.pid,
                    "{timed_context}: backend changed across transactions"
                );
            } else {
                expected_pid = Some(timed.pid.clone());
            }
            assert!(
                seen_xids.insert(timed.xid.clone()),
                "{timed_context}: measured transaction repeated xid {}",
                timed.xid
            );
            expected_xids.insert(timed.xid.clone());
            if round > 0 {
                measured_xids.insert(timed.xid.clone());
            }

            let mut cell_xids = vec![timed.xid.clone()];
            if cell.arm == Arm::P2 {
                let untimed_index = timed_index - 1;
                let untimed =
                    parse_observation(&answers[untimed_index], &format!("{timed_context} untimed"));
                wrapper_calls += 1;
                valid_elapsed_calls += 1;
                tracking_none_calls += usize::from(untimed.tracking == "none");
                assert_eq!(
                    untimed.pid, timed.pid,
                    "{timed_context}: P2 changed backend inside transaction"
                );
                assert_eq!(
                    untimed.xid, timed.xid,
                    "{timed_context}: P2 changed transaction id inside transaction"
                );
                cell_xids.push(untimed.xid);
                if round > 0 {
                    p2_transactions += 1;
                    p2_xid_matches += 1;
                }
            }
            assert!(
                cell_xids.iter().all(|xid| xid == &timed.xid),
                "{timed_context}: calls in one transaction disagree on xid"
            );
            assert_eq!(
                timed.tracking, "none",
                "{timed_context}: expected track_functions=none"
            );
            if let Some(pid) = &expected_pid {
                assert_eq!(pid, &timed.pid);
            }

            if round > 0 {
                timed_rows += 1;
                writeln!(
                    raw,
                    "{}",
                    [
                        holders.to_string(),
                        position.to_string(),
                        round.to_string(),
                        (offset + 1).to_string(),
                        cell.arm.name().to_owned(),
                        cell.kind.name().to_owned(),
                        timed.pid.clone(),
                        timed.xid.clone(),
                        timed.tracking.clone(),
                        request_us.to_string(),
                        format!("{:.3}", timed.elapsed_us),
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

    let expected_pid = expected_pid.expect("at least one measured transaction");
    let expected_transactions = (1 + ROUNDS) * 9;
    record(
        &mut controls,
        holders,
        position,
        "probe",
        "tracking_none_all_calls",
        &wrapper_calls.to_string(),
        &tracking_none_calls.to_string(),
        tracking_none_calls == wrapper_calls && wrapper_calls == 120,
    );
    record(
        &mut controls,
        holders,
        position,
        "probe",
        "same_backend",
        "one pid across 90 transactions",
        &format!("pid={expected_pid}"),
        true,
    );
    record(
        &mut controls,
        holders,
        position,
        "probe",
        "distinct_xids",
        &expected_transactions.to_string(),
        &expected_xids.len().to_string(),
        expected_xids.len() == expected_transactions,
    );
    record(
        &mut controls,
        holders,
        position,
        "probe",
        "p2_same_xid_per_transaction",
        "27 measured P2 transactions match",
        &format!("{p2_xid_matches}"),
        p2_xid_matches == p2_transactions && p2_transactions == 27,
    );
    record(
        &mut controls,
        holders,
        position,
        "probe",
        "wrapper_calls",
        "120",
        &wrapper_calls.to_string(),
        wrapper_calls == 120,
    );
    record(
        &mut controls,
        holders,
        position,
        "probe",
        "timed_rows",
        &(ROUNDS * 9).to_string(),
        &timed_rows.to_string(),
        timed_rows == ROUNDS * 9,
    );
    record(
        &mut controls,
        holders,
        position,
        "probe",
        "elapsed_valid",
        &wrapper_calls.to_string(),
        &valid_elapsed_calls.to_string(),
        valid_elapsed_calls == wrapper_calls,
    );
    record(
        &mut controls,
        holders,
        position,
        "probe",
        "seen_measured_xids",
        &(ROUNDS * 9).to_string(),
        &measured_xids.len().to_string(),
        measured_xids.len() == ROUNDS * 9,
    );

    holder_sessions.verify(
        &cluster_admin,
        holders,
        &mut controls,
        holders,
        position,
        "measurement_end",
    );
    holder_sessions.finish(&cluster_admin, &mut controls, holders, position, "cleanup");

    let expected_updates =
        i64::try_from((1 + ROUNDS) * CAPTURED_UPDATES_PER_ROUND).expect("captured update count");
    let final_value = admin
        .value("SELECT value::text FROM public.pair_items WHERE id = 1")
        .unwrap_or_default();
    record(
        &mut controls,
        holders,
        position,
        "history",
        "final_value",
        &expected_updates.to_string(),
        &final_value,
        final_value == expected_updates.to_string(),
    );
    let rows = history(&t.own);
    record(
        &mut controls,
        holders,
        position,
        "history",
        "row_count",
        &expected_updates.to_string(),
        &rows.len().to_string(),
        i64::try_from(rows.len()).ok() == Some(expected_updates),
    );
    let mut attribution_ok = true;
    let mut changes_ok = true;
    let mut sequence_ok = true;
    let mut previous = 0i64;
    for row in &rows {
        attribution_ok &= row["table_name"] == "pair_items"
            && row["kind"] == "update"
            && row["user_id"] == alice().id
            && row["actor"] == "user"
            && row["application"] == APP
            && row["request"].as_str().is_some();
        changes_ok &= row["key"] == serde_json::json!({"id": 1})
            && row["changed"] == serde_json::json!(["value"])
            && row["old"]["id"] == 1
            && row["new"]["id"] == 1
            && row["old"]["value"].as_i64() == Some(previous)
            && row["new"]["value"].as_i64() == Some(previous + 1);
        let next = row["new"]["value"].as_i64().unwrap_or(-1);
        sequence_ok &= next == previous + 1;
        previous = next;
    }
    record(
        &mut controls,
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
    record(
        &mut controls,
        holders,
        position,
        "history",
        "one_value_changed",
        "key id=1, changed [value], old+1=new",
        if changes_ok { "all match" } else { "mismatch" },
        changes_ok,
    );
    record(
        &mut controls,
        holders,
        position,
        "history",
        "sequence",
        &format!("values 1..{expected_updates}"),
        &format!("last={previous}"),
        sequence_ok && previous == expected_updates,
    );

    let expected_calls = [
        (
            MeasureKind::Identity,
            "calibration/identity_calls",
            VmCalls {
                attached: 1,
                transaction_key: 1,
                capture: 0,
                capture_pair: 0,
                capture_guard: 0,
            },
        ),
        (
            MeasureKind::Captured,
            "calibration/captured_calls",
            VmCalls {
                attached: 1,
                transaction_key: 1,
                capture: 1,
                capture_pair: 1,
                capture_guard: 2,
            },
        ),
        (
            MeasureKind::Neutral,
            "calibration/neutral_calls",
            VmCalls {
                attached: 0,
                transaction_key: 0,
                capture: 0,
                capture_pair: 0,
                capture_guard: 0,
            },
        ),
    ];
    for (index, (kind, check, want)) in expected_calls.iter().enumerate() {
        let (observation, calls, result) = calibrate_target(
            &t.own,
            *kind,
            &format!("calibration-{}-{index}", kind.name()),
        );
        let call_pass = calls == *want;
        record(
            &mut controls,
            holders,
            position,
            "calibration",
            check,
            &want.label(),
            &calls.label(),
            call_pass,
        );
        let result_pass = result.is_ok()
            && observation.elapsed_us.is_finite()
            && observation.elapsed_us >= 0.0
            && observation.tracking == "all";
        record(
            &mut controls,
            holders,
            position,
            "calibration",
            &format!("{}/wrapper_result", kind.name()),
            "wrapper succeeds; elapsed>=0; tracking=all",
            &match result {
                Ok(()) => format!(
                    "elapsed={:.3}; tracking={}",
                    observation.elapsed_us, observation.tracking
                ),
                Err(error) => format!("{}: {}", error.code, error.message),
            },
            result_pass,
        );
    }
    let value_after_calibration = admin
        .value("SELECT value::text FROM public.pair_items WHERE id = 1")
        .unwrap_or_default();
    record(
        &mut controls,
        holders,
        position,
        "calibration",
        "row_unchanged",
        &expected_updates.to_string(),
        &value_after_calibration,
        value_after_calibration == expected_updates.to_string(),
    );

    raw.flush().unwrap();
    controls.flush().unwrap();
    println!("low-overhead block holders={holders} position={position} timed_rows={timed_rows}");
}
