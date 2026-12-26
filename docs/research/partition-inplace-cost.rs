//! Paired controlled measurement of the runtime cost an in-place UPDATE of a
//! partitioned table carries in own database form 9 (row-trigger pairs,
//! #204) against form 7 (transition-order pairing), through the real program
//! and runtime role. Disposable own databases and private PostgreSQL only.
//! Requires INPLACE_COST_OUT to name a new CSV file.
use std::fs::File;
use std::io::Write;

use blackbox::history::APP;
use blackbox::history_earlier::{
    CURRENT_FORM, FORM_SEVEN, Programs, assert_form, with_programs,
};
use blackbox::own_database::{Migration, Own, OwnDatabase, assert_ok, ident, own_execute};
use blackbox::people::alice;
use serde_json::Value;

const TEST: &str = "partition_inplace_paired_cost";
const PAIRS: i64 = 12;
const SIZES: [i64; 3] = [1, 32, 256];

fn migration() -> Migration {
    Migration::new(
        "0000_inplace_cost",
        &[
            "CREATE SCHEMA probe;",
            "CREATE TABLE probe.items (id int PRIMARY KEY, v int NOT NULL) PARTITION BY RANGE (id);",
            "CREATE TABLE probe.items_low PARTITION OF probe.items FOR VALUES FROM (0) TO (128);",
            "CREATE TABLE probe.items_high PARTITION OF probe.items FOR VALUES FROM (128) TO (300);",
            "INSERT INTO probe.items SELECT i, 0 FROM generate_series(1, 256) i;",
        ],
    )
}

struct Arm {
    own: Own,
    db: OwnDatabase,
}

fn start_arm(label: &str, form: i32) -> Arm {
    let own = Own::start();
    let db = own.install(APP, &[migration()]);
    assert_form(&db, form);
    if form == 7 {
        own.api().share_with_everyone(APP);
    }
    let sql = db.superuser();
    sql.batch(&format!(
        "ALTER DATABASE {} SET track_functions = 'all'",
        ident(&db.name)
    ));
    sql.batch("SET track_functions = 'all'");
    sql.batch(&format!(
        "GRANT USAGE ON SCHEMA probe TO {};
         GRANT SELECT, UPDATE ON probe.items, probe.items_low, probe.items_high TO {};
         CREATE TABLE probe.samples (turn int, rows int, result jsonb);
         GRANT INSERT ON probe.samples TO {};",
        ident(&db.runtime),
        ident(&db.runtime),
        ident(&db.runtime)
    ));
    let touch_triggers = sql.value(
        "SELECT count(*)::text FROM pg_trigger g
           JOIN pg_proc p ON p.oid = g.tgfoid
          WHERE p.proname = 'capture_touch'
            AND p.pronamespace = 'vm'::regnamespace
            AND g.tgrelid IN ('probe.items'::regclass,
                              'probe.items_low'::regclass,
                              'probe.items_high'::regclass)",
    );
    assert_eq!(
        touch_triggers.as_deref(),
        Some("0"),
        "{label}: expected no runtime capture_touch trigger"
    );
    let pair_triggers = sql.value(
        "SELECT count(*)::text FROM pg_trigger g
           JOIN pg_proc p ON p.oid = g.tgfoid
          WHERE p.proname = 'capture_pair'
            AND p.pronamespace = 'vm'::regnamespace
            AND g.tgrelid IN ('probe.items_low'::regclass,
                              'probe.items_high'::regclass)",
    );
    assert_eq!(
        pair_triggers.as_deref(),
        Some("2"),
        "{label}: expected the two partition leaf capture_pair triggers"
    );
    sql.batch(
        r#"
CREATE OR REPLACE FUNCTION probe.measure(k int, turn int) RETURNS int
LANGUAGE plpgsql AS $f$
DECLARE
  t timestamptz;
  micros numeric;
  pair_before bigint; pair_after bigint;
  cap_before bigint; cap_after bigint;
  touch_before bigint; touch_after bigint;
  pair_time_before numeric; pair_time_after numeric;
  cap_time_before numeric; cap_time_after numeric;
  touch_time_before numeric; touch_time_after numeric;
  affected integer;
BEGIN
  SELECT coalesce(sum(calls),0)::bigint, coalesce(sum(total_time),0)
    INTO pair_before, pair_time_before
    FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname='capture_pair';
  SELECT coalesce(sum(calls),0)::bigint, coalesce(sum(total_time),0)
    INTO cap_before, cap_time_before
    FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname='capture';
  SELECT coalesce(sum(calls),0)::bigint, coalesce(sum(total_time),0)
    INTO touch_before, touch_time_before
    FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname='capture_touch';
  t := clock_timestamp();
  UPDATE probe.items SET v = v + 1 WHERE id <= k;
  micros := extract(epoch FROM clock_timestamp() - t) * 1000000;
  GET DIAGNOSTICS affected = ROW_COUNT;
  IF affected <> k THEN RAISE EXCEPTION 'affected % not %', affected, k; END IF;
  SELECT coalesce(sum(calls),0)::bigint, coalesce(sum(total_time),0)
    INTO pair_after, pair_time_after
    FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname='capture_pair';
  SELECT coalesce(sum(calls),0)::bigint, coalesce(sum(total_time),0)
    INTO cap_after, cap_time_after
    FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname='capture';
  SELECT coalesce(sum(calls),0)::bigint, coalesce(sum(total_time),0)
    INTO touch_after, touch_time_after
    FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname='capture_touch';
  INSERT INTO probe.samples VALUES (turn, k, jsonb_build_object(
    'us', micros,
    'pair_calls', pair_after - pair_before,
    'pair_us', (pair_time_after - pair_time_before) * 1000,
    'capture_calls', cap_after - cap_before,
    'capture_us', (cap_time_after - cap_time_before) * 1000,
    'touch_calls', touch_after - touch_before,
    'touch_us', (touch_time_after - touch_time_before) * 1000
  ));
  RETURN k;
END
$f$;
"#,
    );
    sql.batch(&format!(
        "GRANT EXECUTE ON FUNCTION probe.measure(int, int) TO {}",
        ident(&db.runtime)
    ));
    Arm { own, db }
}

fn measure(arm: &Arm, k: i64, turn: i64) -> Value {
    let (_, answer) = arm.own.one(
        &alice(),
        APP,
        &own_execute("user", &format!("SELECT probe.measure({k}, {turn})")),
    );
    assert_ok(&answer, "measure");
    let text = arm
        .db
        .superuser()
        .value("DELETE FROM probe.samples RETURNING result::text")
        .expect("sample result");
    serde_json::from_str(&text).expect("sample JSON")
}

fn run_pair(programs: &Programs, code: &str) {
    let mut out = File::create(code).expect("create INPLACE_COST_OUT");
    writeln!(
        out,
        "pair,rows,order,earlier_us,current_us,delta_us,earlier_pair_calls,current_pair_calls,earlier_capture_calls,current_capture_calls,earlier_touch_calls,current_touch_calls,earlier_pair_time_us,current_pair_time_us,earlier_capture_time_us,current_capture_time_us,earlier_touch_time_us,current_touch_time_us"
    )
    .unwrap();

    programs.use_earlier();
    let earlier = start_arm("form 7", 7);
    programs.use_current();
    let current = start_arm("form 9", CURRENT_FORM);

    for _ in 0..2 {
        for k in SIZES {
            let _ = measure(&earlier, k, 0);
            let _ = measure(&current, k, 0);
        }
    }

    for turn in 0..PAIRS {
        for k in SIZES {
            let earlier_first = turn % 2 == 0;
            let (earlier_result, current_result) = if earlier_first {
                let e = measure(&earlier, k, turn);
                let c = measure(&current, k, turn);
                (e, c)
            } else {
                let c = measure(&current, k, turn);
                let e = measure(&earlier, k, turn);
                (e, c)
            };
            let check = |value: &Value, who: &str| {
                let us = value["us"].as_f64().expect("us");
                assert!(us.is_finite() && us > 0.0, "{who}: finite positive time");
                assert_eq!(value["pair_calls"].as_i64(), Some(k), "{who}: pair calls");
                assert_eq!(
                    value["capture_calls"].as_i64(),
                    Some(1),
                    "{who}: one statement capture"
                );
                assert_eq!(
                    value["touch_calls"].as_i64(),
                    Some(0),
                    "{who}: no runtime touch calls"
                );
                us
            };
            let e_us = check(&earlier_result, "earlier");
            let c_us = check(&current_result, "current");
            let num = |value: &Value, key: &str| value[key].as_f64().expect(key);
            writeln!(
                out,
                "{turn},{k},{},{e_us:.3},{c_us:.3},{:.3},{},{},{},{},{},{},{:.3},{:.3},{:.3},{:.3},{:.3},{:.3}",
                if earlier_first {
                    "earlier_first"
                } else {
                    "current_first"
                },
                c_us - e_us,
                earlier_result["pair_calls"].as_i64().unwrap_or(-1),
                current_result["pair_calls"].as_i64().unwrap_or(-1),
                earlier_result["capture_calls"].as_i64().unwrap_or(-1),
                current_result["capture_calls"].as_i64().unwrap_or(-1),
                earlier_result["touch_calls"].as_i64().unwrap_or(-1),
                current_result["touch_calls"].as_i64().unwrap_or(-1),
                num(&earlier_result, "pair_us"),
                num(&current_result, "pair_us"),
                num(&earlier_result, "capture_us"),
                num(&current_result, "capture_us"),
                num(&earlier_result, "touch_us"),
                num(&current_result, "touch_us"),
            )
            .unwrap();
        }
    }
    out.flush().unwrap();
}

#[test]
fn partition_inplace_paired_cost() {
    let path = std::env::var("INPLACE_COST_OUT").expect("INPLACE_COST_OUT");
    with_programs(TEST, &FORM_SEVEN, |programs| run_pair(programs, &path));
}
