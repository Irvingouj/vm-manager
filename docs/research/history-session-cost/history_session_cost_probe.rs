//! Replay for docs/research/history-session-cost/README.md. Disposable database only.
//! The test requires SESSION_COST_OUT to name an empty output directory.
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use blackbox::history::APP;
use blackbox::own_database::{Migration, Own, OwnDatabase, assert_ok, literal, own_execute};
use blackbox::people::alice;
use blackbox::postgres::shared;
use blackbox::sql::Sql;
use blackbox::wait;

const ROUNDS: usize = 12;
const LOCK_HOLDERS: [usize; 2] = [0, 24];
const LOCKS_PER_HOLDER: i64 = 16;

fn rounds_i64() -> i64 {
    i64::try_from(ROUNDS).expect("rounds fit i64")
}

fn migration() -> Migration {
    Migration::new(
        "0000_items",
        &[
            "CREATE TABLE items(id int PRIMARY KEY, v int NOT NULL);",
            "INSERT INTO items SELECT i,0 FROM generate_series(1,256) i;",
        ],
    )
}

fn install_probe(sql: &Sql, role: &str) {
    sql.batch(&format!(
        r#"
        CREATE SCHEMA probe;
        CREATE TABLE probe.results(sample text);
        GRANT USAGE ON SCHEMA probe TO "{role}";
        GRANT INSERT ON probe.results TO "{role}";

        CREATE FUNCTION probe.snapshot() RETURNS numeric[] LANGUAGE sql VOLATILE AS $$
          SELECT ARRAY[
            coalesce(sum(calls) FILTER (WHERE funcname='attached'),0),
            coalesce(sum(calls) FILTER (WHERE funcname='transaction_key'),0),
            coalesce(sum(calls) FILTER (WHERE funcname='capture'),0),
            coalesce(sum(total_time) FILTER (WHERE funcname='attached'),0)::numeric * 1000,
            coalesce(sum(total_time) FILTER (WHERE funcname='transaction_key'),0)::numeric * 1000
          ]::numeric[]
          FROM pg_catalog.pg_stat_xact_user_functions WHERE schemaname='vm'
        $$;

        CREATE FUNCTION probe.measure(extra_before int) RETURNS text LANGUAGE plpgsql AS $$
        DECLARE
          prior numeric[]; current_stats numeric[]; check_stats numeric[];
          t timestamptz; affected int; baseline_us numeric; repeat_us numeric;
          attached numeric[]; nested numeric[]; reads numeric[]; updates numeric[];
          calls text[]; backend int := pg_catalog.pg_backend_pid();
          tx text := pg_catalog.pg_current_xact_id()::text;
        BEGIN
          t := pg_catalog.clock_timestamp();
          prior := probe.snapshot();
          baseline_us := extract(epoch FROM pg_catalog.clock_timestamp()-t)*1000000;
          IF baseline_us < 0 THEN RAISE EXCEPTION 'negative baseline timing'; END IF;
          FOR i IN 1..3 LOOP
            IF i = extra_before THEN
              t := pg_catalog.clock_timestamp();
              check_stats := probe.snapshot();
              repeat_us := extract(epoch FROM pg_catalog.clock_timestamp()-t)*1000000;
              IF repeat_us < 0 THEN RAISE EXCEPTION 'negative repeat timing'; END IF;
              IF check_stats IS DISTINCT FROM prior THEN
                RAISE EXCEPTION 'statistics changed during a repeated read';
              END IF;
            END IF;
            t := pg_catalog.clock_timestamp();
            UPDATE public.items SET v=v+1 WHERE id=1;
            GET DIAGNOSTICS affected = ROW_COUNT;
            updates[i] := extract(epoch FROM pg_catalog.clock_timestamp()-t)*1000000;
            t := pg_catalog.clock_timestamp();
            current_stats := probe.snapshot();
            reads[i] := extract(epoch FROM pg_catalog.clock_timestamp()-t)*1000000;
            IF updates[i] < 0 OR reads[i] < 0 THEN
              RAISE EXCEPTION 'negative update/read timing';
            END IF;
            IF affected <> 1 OR backend <> pg_catalog.pg_backend_pid()
               OR tx <> pg_catalog.pg_current_xact_id()::text THEN
              RAISE EXCEPTION 'row count, backend or transaction changed';
            END IF;
            IF (current_stats[1]-prior[1]) <> 1
               OR (current_stats[2]-prior[2]) <> 1
               OR (current_stats[3]-prior[3]) <> 1 THEN
              RAISE EXCEPTION 'unexpected function counts at call %: %/%/%', i,
                current_stats[1]-prior[1], current_stats[2]-prior[2], current_stats[3]-prior[3];
            END IF;
            calls[i] := concat_ws('/', current_stats[1]-prior[1],
                                       current_stats[2]-prior[2],
                                       current_stats[3]-prior[3]);
            attached[i] := round(current_stats[4]-prior[4], 3);
            nested[i] := round(current_stats[5]-prior[5], 3);
            IF attached[i] < 0 OR nested[i] < 0 THEN
              RAISE EXCEPTION 'negative function timing at call %', i;
            END IF;
            prior := current_stats;
          END LOOP;
          RETURN concat_ws('|',
            backend::text, tx, extra_before::text,
            baseline_us::text, repeat_us::text,
            array_to_string(updates, ','), array_to_string(reads, ','),
            array_to_string(attached, ','), array_to_string(nested, ','),
            array_to_string(calls, ';'),
            (attached[1]-attached[2])::text,
            (attached[1]-attached[3])::text,
            (attached[2]-attached[3])::text);
        END $$;
        "#,
        role = role
    ));
}

#[derive(Debug)]
struct Sample {
    pid: String,
    xid: String,
    extra_before: String,
    baseline_us: f64,
    repeat_us: f64,
    updates: Vec<f64>,
    reads: Vec<f64>,
    attached: Vec<f64>,
    nested: Vec<f64>,
    calls: Vec<Vec<i64>>,
    diffs: Vec<f64>,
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

fn parse_finite(value: &str, what: &str) -> f64 {
    let v: f64 = value
        .parse()
        .unwrap_or_else(|e| panic!("bad {what} value {value:?}: {e}"));
    assert!(v.is_finite(), "{what} must be finite, got {value:?}");
    v
}

fn parse_nonnegative_values(text: &str, what: &str) -> Vec<f64> {
    text.split(',')
        .map(|v| parse_finite_nonnegative(v, what))
        .collect()
}

fn parse_values(text: &str, what: &str) -> Vec<f64> {
    text.split(',').map(|v| parse_finite(v, what)).collect()
}

fn parse_sample(text: &str) -> Sample {
    let parts: Vec<&str> = text.split('|').collect();
    assert_eq!(parts.len(), 13, "unexpected probe sample {text:?}");
    let mut calls = Vec::new();
    for call in parts[9].split(';') {
        let counts: Vec<i64> = call
            .split('/')
            .map(|v| {
                v.parse::<i64>()
                    .unwrap_or_else(|e| panic!("bad count {v:?}: {e}"))
            })
            .collect();
        assert_eq!(counts, vec![1, 1, 1], "bad call counts {text:?}");
        calls.push(counts);
    }
    assert_eq!(calls.len(), 3, "expected three calls in {text:?}");
    let joined_diffs = parts[10..13].join(",");
    let sample = Sample {
        pid: parts[0].to_owned(),
        xid: parts[1].to_owned(),
        extra_before: parts[2].to_owned(),
        baseline_us: parse_finite_nonnegative(parts[3], "baseline_us"),
        repeat_us: parse_finite_nonnegative(parts[4], "repeat_us"),
        updates: parse_nonnegative_values(parts[5], "update_us"),
        reads: parse_nonnegative_values(parts[6], "read_us"),
        attached: parse_nonnegative_values(parts[7], "attached_us"),
        nested: parse_nonnegative_values(parts[8], "nested_key_us"),
        calls,
        diffs: parse_values(&joined_diffs, "attached_diff"),
    };
    assert_eq!(sample.updates.len(), 3);
    assert_eq!(sample.reads.len(), 3);
    assert_eq!(sample.attached.len(), 3);
    assert_eq!(sample.nested.len(), 3);
    sample
}

fn product_request(own: &Own, admin: &Sql, user: &blackbox::User, before: i64) -> Sample {
    let call = own_execute(
        "user",
        &format!("INSERT INTO probe.results SELECT probe.measure({before})"),
    );
    let (_, answer) = own.one(user, APP, &call);
    assert_ok(&answer, "probe measure");
    let sample = admin
        .value("DELETE FROM probe.results RETURNING sample")
        .unwrap_or_else(|| panic!("probe did not leave a sample"));
    parse_sample(&sample)
}

fn before_for(turn: i64, extra: usize) -> i64 {
    let extra_offset = if extra == 24 { 1 } else { 0 };
    if (turn + extra_offset).rem_euclid(2) == 0 {
        2
    } else {
        3
    }
}

struct Outputs {
    product: File,
    admin: File,
    schedule: File,
    checks: File,
}

impl Outputs {
    fn create(out: &Path) -> Self {
        let mut checks = File::create(out.join("checks.csv")).unwrap();
        writeln!(checks, "scope,phase,check,expected,observed,pass").unwrap();
        let mut product = File::create(out.join("product_raw.csv")).unwrap();
        writeln!(
            product,
            "arm,extra,condition,round,turn,order,backend_pid,xid,extra_before,baseline_us,repeat_us,update1_us,update2_us,update3_us,read1_us,read2_us,read3_us,attached1_us,attached2_us,attached3_us,key1_us,key2_us,key3_us,attached_calls_1,key_calls_1,capture_calls_1,attached_calls_2,key_calls_2,capture_calls_2,attached_calls_3,key_calls_3,capture_calls_3,attached1_minus2,attached1_minus3,attached2_minus3"
        )
        .unwrap();
        let mut admin = File::create(out.join("admin_raw.csv")).unwrap();
        writeln!(
            admin,
            "arm,extra,target,mode,round,order,combo_index,backend_pid,call_index,calls_before,calls_after,time_before_ms,time_after_ms,calls_delta,time_delta_ms,call_us"
        )
        .unwrap();
        let mut schedule = File::create(out.join("schedule.csv")).unwrap();
        writeln!(
            schedule,
            "arm,extra,global_seq,round,position,combo_index,target,mode,previous_mode,setup_calls"
        )
        .unwrap();
        Self {
            product,
            admin,
            schedule,
            checks,
        }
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
        writeln!(
            self.checks,
            "{scope},{phase},{check},{expected},{observed},{}",
            if pass { "true" } else { "false" }
        )
        .unwrap();
        assert!(
            pass,
            "control failed: {scope}/{phase}/{check}: expected {expected}, observed {observed}"
        );
    }

    fn product_row(
        &mut self,
        extra: usize,
        condition: &str,
        round: i64,
        turn: i64,
        order: i64,
        sample: &Sample,
    ) {
        let mut cols: Vec<String> = vec![
            "product".to_owned(),
            extra.to_string(),
            condition.to_owned(),
            round.to_string(),
            turn.to_string(),
            order.to_string(),
            sample.pid.clone(),
            sample.xid.clone(),
            sample.extra_before.clone(),
            format!("{:.4}", sample.baseline_us),
            format!("{:.4}", sample.repeat_us),
        ];
        for i in 0..3 {
            cols.push(format!("{:.4}", sample.updates[i]));
        }
        for i in 0..3 {
            cols.push(format!("{:.4}", sample.reads[i]));
        }
        for i in 0..3 {
            cols.push(format!("{:.4}", sample.attached[i]));
        }
        for i in 0..3 {
            cols.push(format!("{:.4}", sample.nested[i]));
        }
        for call in &sample.calls {
            for v in call {
                cols.push(v.to_string());
            }
        }
        for d in &sample.diffs {
            cols.push(format!("{:.4}", d));
        }
        writeln!(self.product, "{}", cols.join(",")).unwrap();
    }

    fn admin_row(&mut self, block: &AdminBlock<'_>, call: &AdminCallObservation) {
        writeln!(
            self.admin,
            "admin,{extra},{target},{mode},{round},{pos},{combo_index},{admin_pid},{call_index},{calls_before},{calls_after},{time_before_ms:.6},{time_after_ms:.6},{calls_delta},{time_delta_ms:.6},{call_us:.4}",
            extra = block.extra,
            target = block.target.name(),
            mode = block.mode.name(),
            round = block.round,
            pos = block.pos,
            combo_index = block.combo_index,
            admin_pid = block.admin_pid,
            call_index = call.call_index,
            calls_before = call.calls_before,
            calls_after = call.calls_after,
            time_before_ms = call.time_before_ms,
            time_after_ms = call.time_after_ms,
            calls_delta = call.calls_delta,
            time_delta_ms = call.time_delta_ms,
            call_us = call.call_us,
        )
        .unwrap();
    }

    fn verify_holders(
        &mut self,
        admin: &Sql,
        holders: &[LockHolder],
        extra: usize,
        scope: &str,
        phase: &str,
    ) {
        let by_pid = advisory_locks_by_pid(admin);
        let expected_pids: BTreeSet<i64> = holders.iter().map(|h| h.pid).collect();
        let actual_pids: BTreeSet<i64> = by_pid.keys().copied().collect();
        let each_sixteen = holders
            .iter()
            .all(|h| by_pid.get(&h.pid).copied() == Some(LOCKS_PER_HOLDER));
        let expected_total = i64::try_from(extra).expect("extra fits i64") * LOCKS_PER_HOLDER;
        let total: i64 = by_pid.values().sum();
        let observed = format!(
            "holder_pids={}; each_16={each_sixteen}; total_advisory={total}",
            actual_pids.len()
        );
        let expected = format!(
            "holder_pids={}; each_16=true; total_advisory={expected_total}",
            expected_pids.len()
        );
        self.check(
            scope,
            phase,
            "holder_locks",
            &expected,
            &observed,
            actual_pids == expected_pids && each_sixteen && total == expected_total,
        );
    }

    fn release_holders(&mut self, holders: Vec<LockHolder>, admin: &Sql, scope: &str, phase: &str) {
        let pids: Vec<i64> = holders.iter().map(|h| h.pid).collect();
        for holder in &holders {
            holder.sql.batch("ROLLBACK");
        }
        drop(holders);
        let started = Instant::now();
        let clean =
            wait::eventually_every(Duration::from_secs(10), Duration::from_millis(20), || {
                holder_session_count(admin, &pids) == 0 && advisory_lock_total(admin) == 0
            });
        let elapsed_ms = started.elapsed().as_millis();
        let sessions = holder_session_count(admin, &pids);
        let advisory = advisory_lock_total(admin);
        let observed = format!(
            "holder_sessions={sessions}; total_advisory={advisory}; waited_ms={elapsed_ms}"
        );
        self.check(
            scope,
            phase,
            "holder_cleanup",
            "holder_sessions=0; total_advisory=0",
            &observed,
            clean,
        );
    }
}

struct LockHolder {
    sql: Sql,
    pid: i64,
}

fn open_lock_holders(extra: usize) -> Vec<LockHolder> {
    let url = shared().url("postgres");
    let mut held = Vec::with_capacity(extra);
    for i in 0..extra {
        let sql = Sql::connect(&url).expect("lock holder connect");
        let pid = sql
            .value("SELECT pg_catalog.pg_backend_pid()::text")
            .expect("holder pid")
            .parse::<i64>()
            .expect("holder pid integer");
        sql.batch(&format!(
            "BEGIN; SELECT pg_catalog.pg_advisory_xact_lock({i}, g) FROM generate_series(1,16) g"
        ));
        held.push(LockHolder { sql, pid });
    }
    held
}

fn advisory_locks_by_pid(admin: &Sql) -> BTreeMap<i64, i64> {
    let rows = admin.batch(
        "SELECT pid::text, count(*)::text FROM pg_catalog.pg_locks
          WHERE locktype='advisory' GROUP BY pid ORDER BY pid",
    );
    rows.into_iter()
        .map(|row| {
            let pid = row
                .first()
                .and_then(|v| v.as_deref())
                .expect("advisory lock pid")
                .parse::<i64>()
                .expect("advisory lock pid integer");
            let count = row
                .get(1)
                .and_then(|v| v.as_deref())
                .expect("advisory lock count")
                .parse::<i64>()
                .expect("advisory lock count integer");
            (pid, count)
        })
        .collect()
}

fn advisory_lock_total(admin: &Sql) -> i64 {
    admin
        .value("SELECT count(*)::text FROM pg_catalog.pg_locks WHERE locktype='advisory'")
        .expect("advisory lock total")
        .parse::<i64>()
        .expect("advisory lock total integer")
}

fn holder_session_count(admin: &Sql, pids: &[i64]) -> i64 {
    if pids.is_empty() {
        return 0;
    }
    let list = pids
        .iter()
        .map(i64::to_string)
        .collect::<Vec<_>>()
        .join(",");
    admin
        .value(&format!(
            "SELECT count(*)::text FROM pg_catalog.pg_stat_activity WHERE pid IN ({list})"
        ))
        .expect("holder session count")
        .parse::<i64>()
        .expect("holder session count integer")
}

#[derive(Clone, Copy, Debug)]
enum AdminTarget {
    Key,
    Guard,
}

impl AdminTarget {
    fn name(self) -> &'static str {
        match self {
            Self::Key => "transaction_key",
            Self::Guard => "capture_guard",
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Mode {
    NoReset,
    DiscardPlans,
    DiscardAll,
}

impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::NoReset => "no_reset",
            Self::DiscardPlans => "discard_plans",
            Self::DiscardAll => "discard_all",
        }
    }
}

struct AdminBlock<'a> {
    extra: usize,
    target: AdminTarget,
    mode: Mode,
    round: i64,
    pos: i64,
    combo_index: usize,
    admin_pid: &'a str,
}

struct AdminCallObservation {
    call_index: i64,
    calls_before: i64,
    calls_after: i64,
    time_before_ms: f64,
    time_after_ms: f64,
    calls_delta: i64,
    time_delta_ms: f64,
    call_us: f64,
}

struct AdminTally {
    blocks: usize,
    discard_all_blocks: usize,
    separate_after_commit: usize,
    pid_stable: bool,
}

fn enable_tracking(db: &OwnDatabase, sql: &Sql) -> String {
    sql.batch(&format!(
        "ALTER DATABASE \"{}\" SET track_functions='all'",
        db.name
    ));
    db.superuser()
        .value("SHOW track_functions")
        .unwrap_or_else(|| "none".to_owned())
}

fn runtime_sessions_before(db: &OwnDatabase) -> String {
    db.superuser()
        .value(&format!(
            "SELECT count(*)::text FROM pg_catalog.pg_stat_activity
              WHERE datname={} AND usename={} AND pid <> pg_backend_pid()",
            literal(&db.name),
            literal(&db.runtime)
        ))
        .unwrap()
}

fn run_product_same_backend(out: &mut Outputs, extra: usize) -> OwnDatabase {
    let main_own = Own::start();
    let main_db = main_own.install(APP, &[migration()]);
    let main_sql = main_db.superuser();
    let tracking = enable_tracking(&main_db, &main_sql);
    out.check(
        "product",
        &format!("extra={extra}/start"),
        "track_functions",
        "all",
        &tracking,
        tracking == "all",
    );
    install_probe(&main_sql, &main_db.runtime);
    let runtime_before = runtime_sessions_before(&main_db);
    out.check(
        "product",
        &format!("extra={extra}/start"),
        "main_runtime_before",
        "0",
        &runtime_before,
        runtime_before == "0",
    );

    let user = alice();
    let last_turn = rounds_i64();
    let mut main_pid: Option<String> = None;
    let mut main_xids: HashSet<String> = HashSet::new();
    for turn in -1i64..=last_turn {
        let sample = product_request(&main_own, &main_sql, &user, before_for(turn, extra));
        if turn < 1 {
            if let Some(pid) = &main_pid {
                assert_eq!(pid, &sample.pid, "main warm-up pid changed");
            } else {
                main_pid = Some(sample.pid.clone());
            }
            out.product_row(extra, "warmup", turn, turn, 0, &sample);
        } else {
            assert_eq!(
                Some(&sample.pid),
                main_pid.as_ref(),
                "instrument cannot prove the same backend across main transactions"
            );
            assert!(
                main_xids.insert(sample.xid.clone()),
                "xid repeated across distinct main requests: {}",
                sample.xid
            );
            out.product_row(extra, "same_backend", turn, turn, 0, &sample);
        }
    }
    let main_row1 = main_sql
        .value("SELECT v::text FROM public.items WHERE id=1")
        .unwrap();
    let main_expected_row1 = i64::try_from(ROUNDS + 2).expect("rounds fit i64") * 3;
    let main_pid_text = main_pid.expect("main warm-up pid");
    out.check(
        "product",
        &format!("extra={extra}/main"),
        "same_backend",
        &format!("pid={main_pid_text}; distinct_xids={ROUNDS}; row1_v={main_expected_row1}"),
        &format!(
            "pid={main_pid_text}; distinct_xids={}; row1_v={main_row1}",
            main_xids.len()
        ),
        main_xids.len() == ROUNDS && main_row1 == main_expected_row1.to_string(),
    );
    drop(main_sql);
    drop(main_own);
    main_db
}

fn run_product_fresh(out: &mut Outputs, extra: usize) {
    let user = alice();
    let last_turn = rounds_i64();
    let mut fresh_zero = 0usize;
    let mut fresh_pids = BTreeSet::new();
    for round in 0i64..last_turn {
        let fresh = Own::start();
        let db = fresh.install(APP, &[migration()]);
        let sql = db.superuser();
        let tracking = enable_tracking(&db, &sql);
        assert_eq!(tracking, "all", "track_functions not active for fresh run");
        install_probe(&sql, &db.runtime);
        let runtime_before = runtime_sessions_before(&db);
        assert_eq!(
            runtime_before, "0",
            "fresh run {round} unexpectedly already has a runtime session"
        );
        fresh_zero += 1;
        let sample = product_request(&fresh, &sql, &user, before_for(round, extra));
        fresh_pids.insert(sample.pid.clone());
        out.product_row(extra, "fresh_backend", round, 0, round, &sample);
        drop(sql);
        drop(fresh);
    }
    out.check(
        "product",
        &format!("extra={extra}/fresh"),
        "fresh_runtime_before_zero",
        &format!("runs={last_turn}; zero={last_turn}"),
        &format!(
            "runs={last_turn}; zero={fresh_zero}; observed_distinct_pids={}",
            fresh_pids.len()
        ),
        fresh_zero == usize::try_from(last_turn).expect("rounds fit usize"),
    );
}

fn run_product_extra(out: &mut Outputs, admin_view: &Sql, extra: usize) -> OwnDatabase {
    let holders = open_lock_holders(extra);
    out.verify_holders(
        admin_view,
        &holders,
        extra,
        "product",
        &format!("extra={extra}/start"),
    );
    let main_db = run_product_same_backend(out, extra);
    run_product_fresh(out, extra);
    out.verify_holders(
        admin_view,
        &holders,
        extra,
        "product",
        &format!("extra={extra}/measurement_end"),
    );
    out.release_holders(
        holders,
        admin_view,
        "product",
        &format!("extra={extra}/cleanup"),
    );
    main_db
}

fn run_product_arm(out: &mut Outputs, admin_view: &Sql) -> OwnDatabase {
    let mut admin_db: Option<OwnDatabase> = None;
    for extra in LOCK_HOLDERS {
        admin_db = Some(run_product_extra(out, admin_view, extra));
    }
    admin_db.expect("at least one product database")
}

fn call_target(sql: &Sql, target: AdminTarget) {
    match target {
        AdminTarget::Key => {
            let ok = sql.value("SELECT vm.transaction_key() IS NOT NULL");
            assert_eq!(
                ok.as_deref(),
                Some("t"),
                "transaction_key should return non-null"
            );
        }
        AdminTarget::Guard => {
            sql.batch("SELECT vm.capture_guard()");
        }
    }
}

fn target_stats(sql: &Sql, target: AdminTarget) -> (i64, f64) {
    let name = target.name();
    let text = sql
        .value(&format!(
            "SELECT coalesce(sum(calls),0)::text || '|' || coalesce(sum(total_time),0)::text
               FROM pg_catalog.pg_stat_xact_user_functions
              WHERE schemaname='vm' AND funcname='{name}'"
        ))
        .unwrap_or_else(|| panic!("no xact stats row for {name}"));
    let (calls, time) = text
        .split_once('|')
        .unwrap_or_else(|| panic!("bad stats {text:?}"));
    let calls = calls
        .parse::<i64>()
        .unwrap_or_else(|e| panic!("bad calls {calls:?}: {e}"));
    let time = time
        .parse::<f64>()
        .unwrap_or_else(|e| panic!("bad time {time:?}: {e}"));
    assert!(time.is_finite() && time >= 0.0, "bad total_time {text:?}");
    (calls, time)
}

fn warm_target(admin: &Sql, target: AdminTarget) {
    admin.batch("BEGIN");
    for _ in 0..3 {
        call_target(admin, target);
    }
    admin.batch("COMMIT");
}

fn reset_after_commit(admin: &Sql, mode: Mode) {
    // The client sends each mode statement as its own request only after the
    // preceding COMMIT reply arrived (and DISCARD ALL cannot run inside a
    // transaction block). An unassigned xid is not proof: a transaction that
    // has not allocated one yet also has none.
    match mode {
        Mode::NoReset => {}
        Mode::DiscardPlans => {
            admin.batch("DISCARD PLANS");
        }
        Mode::DiscardAll => {
            admin.batch("DISCARD ALL");
            let tf = admin.value("SHOW track_functions");
            assert_eq!(
                tf.as_deref(),
                Some("all"),
                "DISCARD ALL changed track_functions"
            );
        }
    }
}

fn measure_admin_transaction(out: &mut Outputs, admin: &Sql, block: &AdminBlock<'_>) {
    admin.batch("BEGIN");
    let (mut prev_calls, mut prev_time) = target_stats(admin, block.target);
    for call_index in 1i64..=3 {
        call_target(admin, block.target);
        let (calls, time) = target_stats(admin, block.target);
        let dc = calls - prev_calls;
        let dt = time - prev_time;
        assert_eq!(
            dc, 1,
            "admin {:?} {:?} round {} call {call_index}: calls delta {dc}",
            block.target, block.mode, block.round
        );
        assert!(
            dt.is_finite() && dt >= 0.0,
            "admin {:?} {:?} round {} call {call_index}: invalid time delta {dt}",
            block.target,
            block.mode,
            block.round
        );
        let call_us = dt * 1000.0;
        assert!(
            call_us.is_finite() && call_us >= 0.0,
            "admin call_us must be finite and non-negative"
        );
        let call = AdminCallObservation {
            call_index,
            calls_before: prev_calls,
            calls_after: calls,
            time_before_ms: prev_time,
            time_after_ms: time,
            calls_delta: dc,
            time_delta_ms: dt,
            call_us,
        };
        out.admin_row(block, &call);
        prev_calls = calls;
        prev_time = time;
    }
    admin.batch("COMMIT");
}

fn run_admin_blocks(out: &mut Outputs, admin: &Sql, admin_pid: &str, extra: usize) -> AdminTally {
    let combos: [(AdminTarget, Mode); 6] = [
        (AdminTarget::Key, Mode::NoReset),
        (AdminTarget::Guard, Mode::NoReset),
        (AdminTarget::Key, Mode::DiscardPlans),
        (AdminTarget::Guard, Mode::DiscardPlans),
        (AdminTarget::Key, Mode::DiscardAll),
        (AdminTarget::Guard, Mode::DiscardAll),
    ];
    let last_turn = rounds_i64();
    let mut previous_mode = "none";
    let mut tally = AdminTally {
        blocks: 0,
        discard_all_blocks: 0,
        separate_after_commit: 0,
        pid_stable: true,
    };
    for round in 0i64..last_turn {
        for pos in 0i64..6 {
            let rotated = (pos + round * 5).rem_euclid(6);
            let combo_index = usize::try_from(rotated).expect("combo index");
            let (target, mode) = combos[combo_index];
            writeln!(
                out.schedule,
                "admin,{extra},{},{round},{pos},{combo_index},{},{},{previous_mode},3",
                round * 6 + pos + 1,
                target.name(),
                mode.name()
            )
            .unwrap();
            previous_mode = mode.name();

            let block = AdminBlock {
                extra,
                target,
                mode,
                round,
                pos,
                combo_index,
                admin_pid,
            };
            warm_target(admin, block.target);
            reset_after_commit(admin, block.mode);
            if matches!(block.mode, Mode::DiscardAll) {
                tally.discard_all_blocks += 1;
            }
            tally.separate_after_commit += 1;
            let pid_after_mode = admin
                .value("SELECT pg_catalog.pg_backend_pid()::text")
                .unwrap();
            if pid_after_mode != admin_pid {
                tally.pid_stable = false;
            }
            assert_eq!(pid_after_mode, admin_pid, "admin backend pid changed");

            measure_admin_transaction(out, admin, &block);
            let pid_after = admin
                .value("SELECT pg_catalog.pg_backend_pid()::text")
                .unwrap();
            if pid_after != admin_pid {
                tally.pid_stable = false;
            }
            assert_eq!(
                pid_after, admin_pid,
                "admin backend pid changed after measurement"
            );
            tally.blocks += 1;
        }
    }
    tally
}

fn run_admin_extra(out: &mut Outputs, admin_view: &Sql, admin_db: &OwnDatabase, extra: usize) {
    let holders = open_lock_holders(extra);
    out.verify_holders(
        admin_view,
        &holders,
        extra,
        "admin",
        &format!("extra={extra}/start"),
    );
    let admin = admin_db.superuser();
    let admin_pid = admin
        .value("SELECT pg_catalog.pg_backend_pid()::text")
        .unwrap();
    let tracking = admin.value("SHOW track_functions");
    out.check(
        "admin",
        &format!("extra={extra}/start"),
        "track_functions",
        "all",
        tracking.as_deref().unwrap_or("none"),
        tracking.as_deref() == Some("all"),
    );

    let tally = run_admin_blocks(out, &admin, &admin_pid, extra);
    let expected_blocks = ROUNDS * 6;
    out.check(
        "admin",
        &format!("extra={extra}/measurement"),
        "admin_blocks",
        &format!(
            "blocks={expected_blocks}; calls={}; separate_after_commit={expected_blocks}",
            expected_blocks * 3
        ),
        &format!(
            "blocks={}; calls={}; separate_after_commit={}",
            tally.blocks,
            tally.blocks * 3,
            tally.separate_after_commit
        ),
        tally.blocks == expected_blocks && tally.separate_after_commit == expected_blocks,
    );
    out.check(
        "admin",
        &format!("extra={extra}/measurement"),
        "admin_pid_and_tracking",
        &format!(
            "same_pid=true; discard_all_tracking={}",
            expected_blocks / 3
        ),
        &format!(
            "same_pid={}; discard_all_tracking={}",
            tally.pid_stable, tally.discard_all_blocks
        ),
        tally.pid_stable && tally.discard_all_blocks == expected_blocks / 3,
    );
    out.verify_holders(
        admin_view,
        &holders,
        extra,
        "admin",
        &format!("extra={extra}/measurement_end"),
    );
    drop(admin);
    out.release_holders(
        holders,
        admin_view,
        "admin",
        &format!("extra={extra}/cleanup"),
    );
}

fn run_admin_arm(out: &mut Outputs, admin_view: &Sql, admin_db: &OwnDatabase) {
    for extra in LOCK_HOLDERS {
        run_admin_extra(out, admin_view, admin_db, extra);
    }
}

fn open_output_dir() -> PathBuf {
    let out_dir = PathBuf::from(
        std::env::var("SESSION_COST_OUT")
            .expect("SESSION_COST_OUT must name an empty output directory"),
    );
    fs::create_dir_all(&out_dir).expect("create output directory");
    assert!(
        fs::read_dir(&out_dir)
            .expect("read output directory")
            .next()
            .is_none(),
        "SESSION_COST_OUT must be empty"
    );
    out_dir
}

fn write_server_info(out_dir: &Path, admin_view: &Sql) {
    let server_info = format!(
        "server_version={}\nserver_version_num={}\nadmin_observer_role={}\n",
        admin_view.value("SHOW server_version").unwrap(),
        admin_view.value("SHOW server_version_num").unwrap(),
        admin_view.value("SELECT current_user::text").unwrap()
    );
    fs::write(out_dir.join("server_info.txt"), server_info).expect("write server_info.txt");
}

fn main_test() {
    let out_dir = open_output_dir();
    let mut out = Outputs::create(&out_dir);

    let admin_view = Sql::connect(&shared().url("postgres")).expect("admin view connect");
    write_server_info(&out_dir, &admin_view);

    let admin_db = run_product_arm(&mut out, &admin_view);
    run_admin_arm(&mut out, &admin_view, &admin_db);
}

#[test]
fn session_cost_probe() {
    main_test();
}
