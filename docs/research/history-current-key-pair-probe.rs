//! Bounded block probe for docs/research/history-current-key-pair.md.
//!
//! One block creates a disposable own database through the real program and
//! measures current-key single-row captured UPDATEs on a reused backend.
//! Environment: PAIR_ARM, PAIR_HOLDERS, PAIR_POSITION, PAIR_RAW_OUT,
//! PAIR_CONTROLS_OUT. No secret or captured value is written.

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use blackbox::history::{APP, history};
use blackbox::own_database::{Migration, ident};
use blackbox::people::alice;
use blackbox::postgres::shared;
use blackbox::sql::Sql;
use blackbox::transactions::{Txs, step};
use blackbox::vm::VmOptions;
use blackbox::wait;
use serde_json::{Value, json};

const LOCK_HOLDERS: usize = 24;
const LOCKS_PER_HOLDER: i64 = 16;
const WARMUP: usize = 2;
const TRANSACTIONS: usize = 8;
const INITIAL_VALUE: i64 = 0;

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
            let pid = row[0]
                .as_deref()
                .and_then(|value| value.parse::<i64>().ok())
                .expect("advisory pid");
            let count = row[1]
                .as_deref()
                .and_then(|value| value.parse::<i64>().ok())
                .expect("advisory count");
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

#[test]
fn measure_current_key_block() {
    let arm = env_required("PAIR_ARM");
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

    let migrations = [Migration::new("0004_current_key_pair", &MEASUREMENT_SQL)];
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
    raw.flush().unwrap();
    controls.flush().unwrap();
    println!(
        "block arm={arm} holders={holders} position={position} samples={}",
        TRANSACTIONS * 3
    );
}
