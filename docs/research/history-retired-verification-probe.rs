//! Measurement probe for docs/research/history-retired-verification.md.
//!
//! Disposable database only; created under the real `vibe` program through
//! the transaction fixture. It measures `vm.attached` on current keys and
//! on keys retired by 1 or 8 rotations, for read-write and read-only
//! verification, with 0 or 24 idle advisory-lock holders. No key, `vm.ctx`
//! or identity value is written to the output files.
//!
//! Run with `HISTORY_RETIRED_OUT` naming an empty/new directory. The two
//! output files are `raw.csv` and `controls.csv`.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use blackbox::history::APP;
use blackbox::own_database::ident;
use blackbox::people::{administrator, alice};
use blackbox::postgres::shared;
use blackbox::sql::Sql;
use blackbox::transactions::{Target, Txs, begin, commit, execute_in, query_in, step};
use blackbox::wait;
use serde_json::{Value, json};

const ROUNDS: usize = 8;
const HOLDERS: [usize; 2] = [0, 24];
const LOCKS_PER_HOLDER: i64 = 16;
const LOCK_KEY: i64 = 4_610_000_001;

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

fn parse_finite_nonnegative(value: &str, what: &str) -> f64 {
    let v: f64 = value
        .parse()
        .unwrap_or_else(|e| panic!("bad {what} value {value:?}: {e}"));
    assert!(
        v.is_finite() && v >= 0.0,
        "{what} must be finite and non-negative, got {value:?}"
    );
    v
}

fn parse_floats(text: &str, what: &str) -> [f64; 3] {
    let values: Vec<f64> = text
        .split(',')
        .map(|v| parse_finite_nonnegative(v, what))
        .collect();
    assert_eq!(values.len(), 3, "expected 3 {what} values in {text:?}");
    [values[0], values[1], values[2]]
}

fn parse_ints(text: &str, what: &str) -> [i64; 3] {
    let values: Vec<i64> = text
        .split(',')
        .map(|v| {
            let parsed: i64 = v
                .parse()
                .unwrap_or_else(|e| panic!("bad {what} value {v:?}: {e}"));
            assert!(parsed >= 0, "{what} must be non-negative, got {parsed}");
            parsed
        })
        .collect();
    assert_eq!(values.len(), 3, "expected 3 {what} values in {text:?}");
    [values[0], values[1], values[2]]
}

fn parse_sample(text: &str) -> Sample {
    let parts: Vec<&str> = text.split('|').collect();
    assert_eq!(parts.len(), 13, "unexpected probe sample {text:?}");
    let pid = parts[0]
        .parse::<i64>()
        .unwrap_or_else(|e| panic!("bad pid {:?}: {e}", parts[0]));
    assert!(
        parts[1] == "0" || parts[1].parse::<u128>().is_ok(),
        "bad transaction id {:?}",
        parts[1]
    );
    let sample = Sample {
        pid,
        xid: parts[1].to_owned(),
        baseline_us: parse_finite_nonnegative(parts[2], "baseline_us"),
        repeat_us: parse_finite_nonnegative(parts[3], "repeat_us"),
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
    assert!(
        sample.attached_calls == [1, 1, 1],
        "expected exactly one vm.attached per verification, got {:?}",
        sample.attached_calls
    );
    assert!(
        sample.key_calls.iter().all(|calls| *calls >= 1),
        "expected at least one vm.transaction_key per verification, got {:?}",
        sample.key_calls
    );
    sample
}

fn csv_field(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_owned()
    }
}

struct Raw {
    out: BufWriter<File>,
}

impl Raw {
    fn create(dir: &Path) -> Self {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join("raw.csv"))
            .expect("create raw.csv");
        let mut out = BufWriter::new(file);
        writeln!(
            out,
            "state,access,holders,round,turn,pid,xid,rotations,request_us,baseline_us,repeat_us,call_us,read_us,attached_us,key_us,attached_calls,key_calls,capture_calls,capture_pair_calls,capture_guard_calls"
        )
        .unwrap();
        Self { out }
    }

    fn sample(
        &mut self,
        state: &str,
        access: &str,
        holders: usize,
        round: usize,
        rotations: usize,
        request_us: u128,
        sample: &Sample,
    ) {
        for turn in 0..3 {
            let values = [
                state.to_owned(),
                access.to_owned(),
                holders.to_string(),
                round.to_string(),
                (turn + 1).to_string(),
                sample.pid.to_string(),
                sample.xid.clone(),
                rotations.to_string(),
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
            ];
            writeln!(
                self.out,
                "{}",
                values
                    .iter()
                    .map(|v| csv_field(v))
                    .collect::<Vec<_>>()
                    .join(",")
            )
            .unwrap();
        }
    }

    fn flush(&mut self) {
        self.out.flush().unwrap();
    }
}

struct Controls {
    out: BufWriter<File>,
    rows: usize,
}

impl Controls {
    fn create(dir: &Path) -> Self {
        let file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dir.join("controls.csv"))
            .expect("create controls.csv");
        let mut out = BufWriter::new(file);
        writeln!(out, "scope,phase,check,expected,observed,pass").unwrap();
        Self { out, rows: 0 }
    }

    fn check(
        &mut self,
        scope: &str,
        phase: &str,
        check: &str,
        expected: &str,
        observed: &str,
        pass: bool,
    ) {
        let values = [
            scope,
            phase,
            check,
            expected,
            observed,
            if pass { "true" } else { "false" },
        ];
        writeln!(
            self.out,
            "{}",
            values
                .iter()
                .map(|v| csv_field(v))
                .collect::<Vec<_>>()
                .join(",")
        )
        .unwrap();
        self.out.flush().unwrap();
        self.rows += 1;
        assert!(
            pass,
            "control failed: {scope}/{phase}/{check}: expected {expected}, observed {observed}"
        );
    }
}

fn install_probe(t: &Txs) -> Sql {
    let admin = t.own.superuser();
    admin.batch(&format!(
        "ALTER DATABASE {} SET track_functions = 'all'",
        ident(&t.own.name)
    ));
    let admin = t.own.superuser();
    let tracking = admin
        .value("SHOW track_functions")
        .unwrap_or_else(|| "unset".to_owned());
    assert_eq!(
        tracking, "all",
        "expected track_functions=all on a fresh connection"
    );
    let runtime = ident(&t.own.runtime);
    admin.batch(&format!(
        r#"
CREATE SCHEMA probe;
GRANT USAGE ON SCHEMA probe TO {runtime};

CREATE FUNCTION probe.snapshot() RETURNS numeric[]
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
$s$;

CREATE FUNCTION probe.measure_rw() RETURNS text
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
  v_affected integer;
  v_pid integer := pg_catalog.pg_backend_pid();
  v_xid text := pg_catalog.pg_current_xact_id()::text;
  v_now_xid text;
  v_rows bigint;
  v_actor text;
  v_app text;
  v_uid text;
BEGIN
  v_t := pg_catalog.clock_timestamp();
  v_prior := probe.snapshot();
  v_baseline_us := extract(epoch FROM pg_catalog.clock_timestamp() - v_t) * 1000000;
  v_t := pg_catalog.clock_timestamp();
  v_repeat := probe.snapshot();
  v_repeat_us := extract(epoch FROM pg_catalog.clock_timestamp() - v_t) * 1000000;
  IF v_repeat IS DISTINCT FROM v_prior THEN
    RAISE EXCEPTION 'statistics snapshot changed on repeat';
  END IF;
  IF v_baseline_us < 0 OR v_repeat_us < 0 THEN
    RAISE EXCEPTION 'negative snapshot timing';
  END IF;
  FOR i IN 1..3 LOOP
    v_t := pg_catalog.clock_timestamp();
    UPDATE public.parents SET name = name WHERE id = 1;
    GET DIAGNOSTICS v_affected = ROW_COUNT;
    v_call_us[i] := round(extract(epoch FROM pg_catalog.clock_timestamp() - v_t) * 1000000, 3);
    v_t := pg_catalog.clock_timestamp();
    v_cur := probe.snapshot();
    v_read_us[i] := round(extract(epoch FROM pg_catalog.clock_timestamp() - v_t) * 1000000, 3);
    IF v_call_us[i] < 0 OR v_read_us[i] < 0 THEN
      RAISE EXCEPTION 'negative call timing at %', i;
    END IF;
    v_now_xid := coalesce(pg_catalog.pg_current_xact_id_if_assigned()::text, '');
    IF v_affected <> 1 OR pg_catalog.pg_backend_pid() <> v_pid OR v_now_xid <> v_xid THEN
      RAISE EXCEPTION 'row count, backend or transaction changed at %', i;
    END IF;
    IF (v_cur[1] - v_prior[1]) <> 1 THEN
      RAISE EXCEPTION 'unexpected attached calls at %: %', i, v_cur[1] - v_prior[1];
    END IF;
    IF (v_cur[2] - v_prior[2]) < 1 THEN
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
$f$;

CREATE FUNCTION probe.measure_ro() RETURNS text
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
  v_rows bigint;
  v_pid integer := pg_catalog.pg_backend_pid();
  v_xid text := coalesce(pg_catalog.pg_current_xact_id_if_assigned()::text, '0');
  v_now_xid text;
  v_actor text;
  v_app text;
  v_uid text;
BEGIN
  IF pg_catalog.current_setting('transaction_read_only') <> 'on' THEN
    RAISE EXCEPTION 'measure_ro requires a read-only transaction';
  END IF;
  v_t := pg_catalog.clock_timestamp();
  v_prior := probe.snapshot();
  v_baseline_us := extract(epoch FROM pg_catalog.clock_timestamp() - v_t) * 1000000;
  v_t := pg_catalog.clock_timestamp();
  v_repeat := probe.snapshot();
  v_repeat_us := extract(epoch FROM pg_catalog.clock_timestamp() - v_t) * 1000000;
  IF v_repeat IS DISTINCT FROM v_prior THEN
    RAISE EXCEPTION 'statistics snapshot changed on repeat';
  END IF;
  IF v_baseline_us < 0 OR v_repeat_us < 0 THEN
    RAISE EXCEPTION 'negative snapshot timing';
  END IF;
  FOR i IN 1..3 LOOP
    v_t := pg_catalog.clock_timestamp();
    SELECT count(*) INTO v_rows FROM vm.identity();
    v_call_us[i] := round(extract(epoch FROM pg_catalog.clock_timestamp() - v_t) * 1000000, 3);
    IF v_rows <> 1 THEN
      RAISE EXCEPTION 'vm.identity() returned % rows at %', v_rows, i;
    END IF;
    v_t := pg_catalog.clock_timestamp();
    v_cur := probe.snapshot();
    v_read_us[i] := round(extract(epoch FROM pg_catalog.clock_timestamp() - v_t) * 1000000, 3);
    IF v_call_us[i] < 0 OR v_read_us[i] < 0 THEN
      RAISE EXCEPTION 'negative call timing at %', i;
    END IF;
    IF pg_catalog.current_setting('transaction_read_only') <> 'on' THEN
      RAISE EXCEPTION 'transaction read-only state changed at %', i;
    END IF;
    v_now_xid := coalesce(pg_catalog.pg_current_xact_id_if_assigned()::text, '0');
    IF pg_catalog.pg_backend_pid() <> v_pid OR v_now_xid <> v_xid THEN
      RAISE EXCEPTION 'backend or transaction changed at %', i;
    END IF;
    IF (v_cur[1] - v_prior[1]) <> 1 THEN
      RAISE EXCEPTION 'unexpected attached calls at %: %', i, v_cur[1] - v_prior[1];
    END IF;
    IF (v_cur[2] - v_prior[2]) < 1 THEN
      RAISE EXCEPTION 'unexpected transaction_key calls at %: %', i, v_cur[2] - v_prior[2];
    END IF;
    IF (v_cur[3] - v_prior[3]) <> 0 OR (v_cur[4] - v_prior[4]) <> 0
       OR (v_cur[5] - v_prior[5]) <> 0 THEN
      RAISE EXCEPTION 'capture functions ran in a read-only verification at %', i;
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
$f$;
"#
    ));
    let runtime_before = admin.value(&format!(
        "SELECT count(*)::text FROM pg_catalog.pg_stat_activity
          WHERE datname = {} AND usename = {} AND pid <> pg_catalog.pg_backend_pid()",
        blackbox::own_database::literal(&t.own.name),
        blackbox::own_database::literal(&t.own.runtime)
    ));
    assert_eq!(
        runtime_before.as_deref(),
        Some("0"),
        "no runtime session should exist before the first measurement"
    );
    admin
}

fn sample_from_answer(answer: &Value) -> Sample {
    let text = answer["ok"]["rows"][0][0]
        .as_str()
        .unwrap_or_else(|| panic!("expected a sample text, got {answer}"));
    parse_sample(text)
}

fn warm_up(t: &Txs, controls: &mut Controls) {
    for operation in ["execute", "query", "execute", "query"] {
        let sql = if operation == "execute" {
            "SELECT probe.measure_rw() AS sample"
        } else {
            "SELECT probe.measure_ro() AS sample"
        };
        let call = step(operation, json!({ "own": true, "as": "user", "sql": sql }));
        let (response, answers) = t.run(&alice(), APP, &[call]);
        assert_eq!(response.status, 200, "warm-up: {}", response.describe());
        assert_eq!(answers.len(), 1, "warm-up: {answers:?}");
        let _ = sample_from_answer(&answers[0]);
    }
    controls.check(
        "probe",
        "warmup",
        "warmup_success",
        "4 operations",
        "4 operations",
        true,
    );
}

fn measure_current(t: &Txs, raw: &mut Raw, controls: &mut Controls, holders: usize) {
    let mut pids: BTreeMap<&str, BTreeSet<i64>> = BTreeMap::new();
    let mut samples = 0usize;
    for round in 0..ROUNDS {
        let order = if round % 2 == 0 {
            ["rw", "ro"]
        } else {
            ["ro", "rw"]
        };
        for access in order {
            let sql = if access == "rw" {
                "SELECT probe.measure_rw() AS sample"
            } else {
                "SELECT probe.measure_ro() AS sample"
            };
            let operation = if access == "rw" { "execute" } else { "query" };
            let step = step(operation, json!({ "own": true, "as": "user", "sql": sql }));
            let began = Instant::now();
            let (response, answers) = t.run(&alice(), APP, &[step]);
            let request_us = began.elapsed().as_micros();
            assert_eq!(response.status, 200, "{}", response.describe());
            assert_eq!(answers.len(), 1, "{answers:?}");
            let sample = sample_from_answer(&answers[0]);
            samples += 1;
            pids.entry(access).or_default().insert(sample.pid);
            raw.sample("current", access, holders, round, 0, request_us, &sample);
        }
    }
    let phase = format!("current/holders={holders}");
    for access in ["rw", "ro"] {
        let observed = format!("pids={:?}", pids.get(access));
        controls.check(
            "probe",
            &phase,
            &format!("same_backend_{access}"),
            "one pid",
            &observed,
            pids.get(access).is_some_and(|set| set.len() == 1),
        );
    }
    controls.check(
        "probe",
        &phase,
        "attribution_success",
        &format!("samples={}", ROUNDS * 2),
        &format!("samples={samples}"),
        samples == ROUNDS * 2,
    );
}

fn holders_now(admin: &Sql) -> BTreeMap<i64, i64> {
    admin
        .batch(
            "SELECT pid::text, count(*)::text FROM pg_catalog.pg_locks
              WHERE locktype = 'advisory' GROUP BY pid ORDER BY pid",
        )
        .into_iter()
        .map(|row| {
            let pid = row[0]
                .as_deref()
                .and_then(|v| v.parse::<i64>().ok())
                .expect("advisory pid");
            let count = row[1]
                .as_deref()
                .and_then(|v| v.parse::<i64>().ok())
                .expect("advisory count");
            (pid, count)
        })
        .collect()
}

struct Holders {
    sessions: Vec<(Sql, i64)>,
}

impl Holders {
    fn open(admin: &Sql, count: usize, controls: &mut Controls, phase: &str) -> Self {
        let url = shared().url("postgres");
        let mut sessions = Vec::new();
        for i in 0..count {
            let sql = Sql::connect(&url).unwrap_or_else(|e| panic!("holder connect: {e}"));
            let pid = sql
                .value("SELECT pg_catalog.pg_backend_pid()::text")
                .expect("holder pid")
                .parse::<i64>()
                .expect("holder pid integer");
            sql.batch(&format!(
                "BEGIN; SELECT pg_catalog.pg_try_advisory_xact_lock({i}, g)
                   FROM pg_catalog.generate_series(1, {LOCKS_PER_HOLDER}) g"
            ));
            sessions.push((sql, pid));
        }
        let expected_total = i64::try_from(count).expect("count") * LOCKS_PER_HOLDER;
        let locks = holders_now(admin);
        let expected_pids: BTreeSet<i64> = sessions.iter().map(|(_, pid)| *pid).collect();
        let actual_pids: BTreeSet<i64> = locks.keys().copied().collect();
        let each = sessions
            .iter()
            .all(|(_, pid)| locks.get(pid).copied() == Some(LOCKS_PER_HOLDER));
        let total: i64 = locks.values().sum();
        controls.check(
            "holders",
            phase,
            "locked_sessions",
            &format!(
                "pids={}; each_16=true; total={expected_total}",
                expected_pids.len()
            ),
            &format!("pids={}; each_16={each}; total={total}", actual_pids.len()),
            actual_pids == expected_pids && each && total == expected_total,
        );
        Self { sessions }
    }

    fn finish(self, admin: &Sql, controls: &mut Controls, phase: &str) {
        let pids: Vec<i64> = self.sessions.iter().map(|(_, pid)| *pid).collect();
        for (sql, _) in &self.sessions {
            sql.batch("ROLLBACK");
        }
        drop(self);
        let started = Instant::now();
        let clean = wait::poll_until(
            Duration::from_secs(10),
            Duration::from_millis(20),
            || {
                let locks = holders_now(admin);
                let sessions_left = admin
                    .value(&format!(
                        "SELECT count(*)::text FROM pg_catalog.pg_stat_activity
                          WHERE pid = ANY (ARRAY[{}]::integer[])",
                        pids.iter()
                            .map(i64::to_string)
                            .collect::<Vec<_>>()
                            .join(",")
                    ))
                    .unwrap_or_default();
                (locks.is_empty(), sessions_left)
            },
            |(locks_empty, sessions)| *locks_empty && sessions == "0",
        );
        let waited_ms = started.elapsed().as_millis();
        controls.check(
            "holders",
            phase,
            "cleanup",
            "advisory_locks=none; holder_sessions=0",
            &format!(
                "advisory_locks={}; holder_sessions={}; waited_ms={waited_ms}",
                if clean.0 { "none" } else { "present" },
                clean.1
            ),
            clean.0 && clean.1 == "0",
        );
    }
}

fn rotate(t: &Txs) -> blackbox::Response {
    let path = format!("/v1/applications/{APP}/history-keys/rotate");
    t.vm()
        .api_as(&administrator())
        .request(&path)
        .method("POST")
        .send()
}

fn prune_history(admin: &Sql, controls: &mut Controls, phase: &str) {
    admin.batch("SELECT vm.prune_key_history()");
    let count = admin
        .value("SELECT count(*)::text FROM vm.key_history")
        .unwrap_or_else(|| "missing".to_owned());
    controls.check(
        "probe",
        phase,
        "key_history_clean_before",
        "0",
        &count,
        count == "0",
    );
}

fn retired_history_rows(admin: &Sql) -> usize {
    admin
        .value("SELECT count(*)::text FROM vm.key_history")
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(0)
}

fn refusal_control(t: &Txs, controls: &mut Controls, phase: &str, operation: &str, old_ctx: &str) {
    let call = step(
        operation,
        json!({
            "own": true,
            "as": "user",
            "sql": "SELECT identity_after('vm.ctx', $1) AS r",
            "params": [old_ctx],
        }),
    );
    let (response, answers) = t.run(&alice(), APP, &[call]);
    assert_eq!(response.status, 200, "{}", response.describe());
    assert_eq!(answers.len(), 1, "{answers:?}");
    let r = &answers[0]["ok"]["rows"][0][0];
    let sqlstate = r["sqlstate"].as_str().unwrap_or("none");
    controls.check(
        "refusal",
        phase,
        &format!("old_ctx_new_{operation}"),
        "VM001",
        sqlstate,
        sqlstate == "VM001",
    );
}

fn forged_control(t: &Txs, controls: &mut Controls, phase: &str) {
    let forged = format!(
        "{}{}",
        "0".repeat(64),
        r#"{"user_id":"forged","application":"board","actor":"user","request":"forged"}"#
    );
    refusal_control(t, controls, phase, "query", &forged);
}

#[allow(clippy::too_many_arguments)]
fn measure_retired(
    t: &Txs,
    admin: &Sql,
    raw: &mut Raw,
    controls: &mut Controls,
    holders: usize,
    rotations: usize,
    rounds: usize,
) {
    let state = format!("retired_{rotations}");
    let mut pids: BTreeMap<&str, BTreeSet<i64>> = BTreeMap::new();
    let mut samples = 0usize;
    for round in 0..rounds {
        let order = if round % 2 == 0 {
            ["rw", "ro"]
        } else {
            ["ro", "rw"]
        };
        for access in order {
            let phase = format!("{state}/holders={holders}/{access}/round={round}");
            prune_history(admin, controls, &phase);
            let level = if access == "rw" { "write" } else { "read" };
            let probe_step = if access == "rw" {
                execute_in("t", "SELECT probe.measure_rw() AS sample")
            } else {
                query_in("t", "SELECT probe.measure_ro() AS sample")
            };
            let steps = vec![
                begin(Target::Own("user"), level, "t"),
                query_in(
                    "t",
                    &format!("SELECT pg_catalog.pg_advisory_xact_lock({LOCK_KEY})"),
                ),
                probe_step,
                query_in("t", "SELECT current_setting('vm.ctx') AS ctx"),
                commit("t"),
            ];
            admin.batch(&format!("SELECT pg_catalog.pg_advisory_lock({LOCK_KEY})"));
            let (seen, statuses, history_rows, joined) = std::thread::scope(|scope| {
                let handle = scope.spawn(|| {
                    let began = Instant::now();
                    let (response, answers) = t.run(&alice(), APP, &steps);
                    (response, answers, began.elapsed().as_micros())
                });
                let seen = wait::poll_until(
                    Duration::from_secs(10),
                    Duration::from_millis(20),
                    || {
                        admin.value(&format!(
                            "SELECT count(*)::text FROM pg_catalog.pg_stat_activity
                              WHERE datname = {} AND state = 'active'
                                AND wait_event_type = 'Lock'
                                AND query LIKE '%pg_advisory_xact_lock({LOCK_KEY})%'",
                            blackbox::own_database::literal(&t.own.name)
                        ))
                    },
                    |value| value.as_deref() == Some("1"),
                );
                let mut statuses = Vec::new();
                let mut history_rows = 0usize;
                if seen.as_deref() == Some("1") {
                    for _ in 0..rotations {
                        let response = rotate(t);
                        statuses.push(response.status);
                        if response.status != 200 {
                            break;
                        }
                    }
                    history_rows = retired_history_rows(admin);
                }
                admin.batch(&format!("SELECT pg_catalog.pg_advisory_unlock({LOCK_KEY})"));
                let joined = handle.join();
                (seen, statuses, history_rows, joined)
            });
            assert_eq!(
                seen.as_deref(),
                Some("1"),
                "{phase}: transaction did not wait on the coordination lock"
            );
            assert_eq!(
                statuses,
                vec![200; rotations],
                "{phase}: every rotation request must succeed"
            );
            controls.check(
                "probe",
                &phase,
                "retired_history_rows",
                &rotations.to_string(),
                &history_rows.to_string(),
                history_rows == rotations,
            );
            let (response, answers, request_us) =
                joined.unwrap_or_else(|_| panic!("{phase}: transaction thread failed"));
            assert_eq!(response.status, 200, "{phase}: {}", response.describe());
            assert_eq!(answers.len(), 5, "{phase}: {answers:?}");
            for index in [0, 1, 2, 3, 4] {
                assert!(
                    answers[index]["ok"].is_object(),
                    "{phase}: step {index} failed: {}",
                    answers[index]
                );
            }
            let sample = sample_from_answer(&answers[2]);
            let old_ctx = answers[3]["ok"]["rows"][0][0]
                .as_str()
                .unwrap_or_else(|| panic!("{phase}: no old ctx text in {}", answers[3]))
                .to_owned();
            samples += 1;
            pids.entry(access).or_default().insert(sample.pid);
            raw.sample(
                &state, access, holders, round, rotations, request_us, &sample,
            );
            refusal_control(t, controls, &phase, "execute", &old_ctx);
            refusal_control(t, controls, &phase, "query", &old_ctx);
        }
    }
    for access in ["rw", "ro"] {
        let observed = format!("pids={:?}", pids.get(access));
        controls.check(
            "probe",
            &format!("{state}/holders={holders}"),
            &format!("same_backend_{access}"),
            "one pid",
            &observed,
            pids.get(access).is_some_and(|set| set.len() == 1),
        );
    }
    controls.check(
        "probe",
        &format!("{state}/holders={holders}"),
        "attribution_success",
        &format!("samples={}", rounds * 2),
        &format!("samples={samples}"),
        samples == rounds * 2,
    );
}

#[test]
fn measure_current_and_retired_verification() {
    let out = PathBuf::from(
        std::env::var_os("HISTORY_RETIRED_OUT")
            .expect("HISTORY_RETIRED_OUT must name a new output directory"),
    );
    fs::create_dir_all(&out).expect("create output directory");
    let mut raw = Raw::create(&out);
    let mut controls = Controls::create(&out);

    let t = Txs::start();
    let admin = install_probe(&t);
    let base_url = shared().url("postgres");
    let cluster_admin = Sql::connect(&base_url).expect("cluster superuser connection");
    warm_up(&t, &mut controls);

    for holders_count in HOLDERS {
        let holders = Holders::open(
            &cluster_admin,
            holders_count,
            &mut controls,
            &format!("setup/holders={holders_count}"),
        );
        measure_current(&t, &mut raw, &mut controls, holders_count);
        forged_control(
            &t,
            &mut controls,
            &format!("current/holders={holders_count}"),
        );
        holders.finish(
            &cluster_admin,
            &mut controls,
            &format!("current/holders={holders_count}"),
        );
    }

    for holders_count in HOLDERS {
        let holders = Holders::open(
            &cluster_admin,
            holders_count,
            &mut controls,
            &format!("setup/holders={holders_count}"),
        );
        for rotations in [1usize, 8usize] {
            measure_retired(
                &t,
                &admin,
                &mut raw,
                &mut controls,
                holders_count,
                rotations,
                ROUNDS,
            );
            prune_history(
                &admin,
                &mut controls,
                &format!("retired_{rotations}/holders={holders_count}/cleanup"),
            );
        }
        forged_control(
            &t,
            &mut controls,
            &format!("retired/holders={holders_count}"),
        );
        holders.finish(
            &cluster_admin,
            &mut controls,
            &format!("retired/holders={holders_count}"),
        );
    }

    raw.flush();
    println!(
        "measurement complete: {} samples, {} control rows, output={}",
        ROUNDS * 2 * (2 + 2 * 2),
        controls.rows,
        out.display()
    );
}
