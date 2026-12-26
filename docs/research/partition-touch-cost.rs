//! Paired controlled measurement of the persistent partition-touch trigger on
//! normal Application UPDATEs through the real program and runtime role.
//! Disposable own database and private PostgreSQL only. Requires
//! TOUCH_COST_OUT to name a new CSV file. Run at commit `7dc8adfe` (before the
//! trigger became migration-scoped at `6df7e26b`); this probe expects the
//! persistent trigger to be installed on `probe.with_touch` and not on
//! `probe.plain`.
use std::fs::File;
use std::io::Write;

use blackbox::history::APP;
use blackbox::own_database::{Migration, Own, assert_ok, ident, own_execute};
use blackbox::people::alice;

const PAIRS: i64 = 12;
const SIZES: [i64; 3] = [1, 32, 256];

#[test]
fn partition_touch_paired_cost() {
    let out_path = std::env::var("TOUCH_COST_OUT").expect("TOUCH_COST_OUT");
    let mut out = File::create(&out_path).expect("create TOUCH_COST_OUT");
    writeln!(
        out,
        "pair,rows,order,with_touch_us,plain_us,delta_us,touch_calls_with,touch_calls_plain,touch_time_with_us,capture_calls_with,capture_calls_plain"
    )
    .unwrap();

    let own = Own::start();
    let db = own.install(
        APP,
        &[Migration::new(
            "0000_touch_cost",
            &[
                "CREATE SCHEMA probe;",
                "CREATE TABLE probe.with_touch (id int PRIMARY KEY, v int NOT NULL) PARTITION BY RANGE (id);",
                "CREATE TABLE probe.with_touch_low PARTITION OF probe.with_touch FOR VALUES FROM (0) TO (128);",
                "CREATE TABLE probe.with_touch_high PARTITION OF probe.with_touch FOR VALUES FROM (128) TO (300);",
                "CREATE TABLE probe.plain (id int PRIMARY KEY, v int NOT NULL) PARTITION BY RANGE (id);",
                "CREATE TABLE probe.plain_low PARTITION OF probe.plain FOR VALUES FROM (0) TO (128);",
                "CREATE TABLE probe.plain_high PARTITION OF probe.plain FOR VALUES FROM (128) TO (300);",
                "INSERT INTO probe.with_touch SELECT i, 0 FROM generate_series(1, 256) i;",
                "INSERT INTO probe.plain SELECT i, 0 FROM generate_series(1, 256) i;",
            ],
        )],
    );
    let sql = db.superuser();
    sql.batch(&format!(
        "ALTER DATABASE {} SET track_functions = 'all'",
        ident(&db.name)
    ));
    sql.batch("SET track_functions = 'all'");
    sql.batch(&format!(
        "GRANT USAGE ON SCHEMA probe TO {};
         GRANT SELECT, UPDATE ON probe.with_touch, probe.with_touch_low, probe.with_touch_high,
                                  probe.plain, probe.plain_low, probe.plain_high TO {};
         CREATE TABLE probe.samples (turn int, rows int, result jsonb);
         GRANT INSERT ON probe.samples TO {};",
        ident(&db.runtime),
        ident(&db.runtime),
        ident(&db.runtime)
    ));

    // Remove the root touch trigger from probe.plain: Postgres removes its
    // clones on the partitions. Any clone left behind is dropped explicitly.
    let root_touch: Vec<String> = sql
        .batch(
            "SELECT g.tgname::text
               FROM pg_trigger g
              WHERE g.tgfoid = 'vm.capture_touch()'::regprocedure
                AND g.tgrelid = 'probe.plain'::regclass
              ORDER BY g.tgname",
        )
        .into_iter()
        .filter_map(|row| row.into_iter().next().flatten())
        .collect();
    for trigger in root_touch {
        sql.batch(&format!(
            "DROP TRIGGER {} ON probe.plain",
            ident(&trigger)
        ));
    }
    let remaining = sql.batch(
        "SELECT g.tgrelid::regclass::text, g.tgname::text
           FROM pg_trigger g
          WHERE g.tgfoid = 'vm.capture_touch()'::regprocedure
            AND g.tgrelid IN ('probe.plain_low'::regclass,
                               'probe.plain_high'::regclass)
          ORDER BY g.tgrelid, g.tgname",
    );
    for row in remaining {
        let table = row.first().and_then(|v| v.as_deref()).expect("table");
        let trigger = row.get(1).and_then(|v| v.as_deref()).expect("trigger");
        sql.batch(&format!("DROP TRIGGER {} ON {}", ident(trigger), table));
    }
    let with_touch_triggers =
        sql.value(
            "SELECT count(*)::text FROM pg_trigger g
              WHERE g.tgfoid = 'vm.capture_touch()'::regprocedure
                AND g.tgrelid IN ('probe.with_touch'::regclass,
                                   'probe.with_touch_low'::regclass,
                                   'probe.with_touch_high'::regclass)",
        )
        .expect("count with_touch triggers");
    let plain_triggers =
        sql.value(
            "SELECT count(*)::text FROM pg_trigger g
              WHERE g.tgfoid = 'vm.capture_touch()'::regprocedure
                AND g.tgrelid IN ('probe.plain'::regclass,
                                   'probe.plain_low'::regclass,
                                   'probe.plain_high'::regclass)",
        )
        .expect("count plain triggers");
    assert_eq!(
        with_touch_triggers, "3",
        "expected root and two partition touch triggers in with_touch"
    );
    assert_eq!(
        plain_triggers, "0",
        "expected no touch triggers in plain control"
    );

    sql.batch(
        r#"
CREATE OR REPLACE FUNCTION probe.measure(k int, turn int) RETURNS int
LANGUAGE plpgsql AS $f$
DECLARE
  t timestamptz;
  with_us numeric;
  plain_us numeric;
  touch_with_before bigint;
  touch_with_after bigint;
  touch_plain_before bigint;
  touch_plain_after bigint;
  touch_time_with numeric;
  touch_time_plain numeric;
  time_with_before numeric;
  time_with_after numeric;
  time_plain_before numeric;
  time_plain_after numeric;
  capture_with_before bigint;
  capture_with_after bigint;
  capture_plain_before bigint;
  capture_plain_after bigint;
  affected integer;
BEGIN
  IF turn % 2 = 0 THEN
    SELECT coalesce(sum(calls),0)::bigint, coalesce(sum(total_time),0)
      INTO touch_with_before, time_with_before
      FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname='capture_touch';
    SELECT coalesce(sum(calls),0)::bigint INTO capture_with_before
      FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname IN ('capture','capture_pair');
    t := clock_timestamp();
    UPDATE probe.with_touch SET v = v + 1 WHERE id <= k;
    with_us := extract(epoch FROM clock_timestamp() - t) * 1000000;
    GET DIAGNOSTICS affected = ROW_COUNT;
    IF affected <> k THEN RAISE EXCEPTION 'with_touch affected % not %', affected, k; END IF;
    SELECT coalesce(sum(calls),0)::bigint, coalesce(sum(total_time),0)
      INTO touch_with_after, time_with_after
      FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname='capture_touch';
    SELECT coalesce(sum(calls),0)::bigint INTO capture_with_after
      FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname IN ('capture','capture_pair');

    SELECT coalesce(sum(calls),0)::bigint, coalesce(sum(total_time),0)
      INTO touch_plain_before, time_plain_before
      FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname='capture_touch';
    SELECT coalesce(sum(calls),0)::bigint INTO capture_plain_before
      FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname IN ('capture','capture_pair');
    t := clock_timestamp();
    UPDATE probe.plain SET v = v + 1 WHERE id <= k;
    plain_us := extract(epoch FROM clock_timestamp() - t) * 1000000;
    GET DIAGNOSTICS affected = ROW_COUNT;
    IF affected <> k THEN RAISE EXCEPTION 'plain affected % not %', affected, k; END IF;
    SELECT coalesce(sum(calls),0)::bigint, coalesce(sum(total_time),0)
      INTO touch_plain_after, time_plain_after
      FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname='capture_touch';
    SELECT coalesce(sum(calls),0)::bigint INTO capture_plain_after
      FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname IN ('capture','capture_pair');
  ELSE
    SELECT coalesce(sum(calls),0)::bigint, coalesce(sum(total_time),0)
      INTO touch_plain_before, time_plain_before
      FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname='capture_touch';
    SELECT coalesce(sum(calls),0)::bigint INTO capture_plain_before
      FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname IN ('capture','capture_pair');
    t := clock_timestamp();
    UPDATE probe.plain SET v = v + 1 WHERE id <= k;
    plain_us := extract(epoch FROM clock_timestamp() - t) * 1000000;
    GET DIAGNOSTICS affected = ROW_COUNT;
    IF affected <> k THEN RAISE EXCEPTION 'plain affected % not %', affected, k; END IF;
    SELECT coalesce(sum(calls),0)::bigint, coalesce(sum(total_time),0)
      INTO touch_plain_after, time_plain_after
      FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname='capture_touch';
    SELECT coalesce(sum(calls),0)::bigint INTO capture_plain_after
      FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname IN ('capture','capture_pair');

    SELECT coalesce(sum(calls),0)::bigint, coalesce(sum(total_time),0)
      INTO touch_with_before, time_with_before
      FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname='capture_touch';
    SELECT coalesce(sum(calls),0)::bigint INTO capture_with_before
      FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname IN ('capture','capture_pair');
    t := clock_timestamp();
    UPDATE probe.with_touch SET v = v + 1 WHERE id <= k;
    with_us := extract(epoch FROM clock_timestamp() - t) * 1000000;
    GET DIAGNOSTICS affected = ROW_COUNT;
    IF affected <> k THEN RAISE EXCEPTION 'with_touch affected % not %', affected, k; END IF;
    SELECT coalesce(sum(calls),0)::bigint, coalesce(sum(total_time),0)
      INTO touch_with_after, time_with_after
      FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname='capture_touch';
    SELECT coalesce(sum(calls),0)::bigint INTO capture_with_after
      FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname IN ('capture','capture_pair');
  END IF;
  touch_time_with := (time_with_after - time_with_before) * 1000;
  touch_time_plain := (time_plain_after - time_plain_before) * 1000;
  INSERT INTO probe.samples VALUES (turn, k, jsonb_build_object(
    'with_touch_us', with_us,
    'plain_us', plain_us,
    'touch_calls_with', touch_with_after - touch_with_before,
    'touch_calls_plain', touch_plain_after - touch_plain_before,
    'touch_time_with_us', touch_time_with,
    'touch_time_plain_us', touch_time_plain,
    'capture_calls_with', capture_with_after - capture_with_before,
    'capture_calls_plain', capture_plain_after - capture_plain_before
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

    // Warm up both arms through the real host/runtime path.
    for _ in 0..3 {
        let (_, answer) = own.one(
            &alice(),
            APP,
            &own_execute("user", "SELECT probe.measure(1, 0)"),
        );
        assert_ok(&answer, "warm-up");
        sql.batch("DELETE FROM probe.samples");
    }

    for turn in 0..PAIRS {
        for k in SIZES {
            let (_, answer) = own.one(
                &alice(),
                APP,
                &own_execute("user", &format!("SELECT probe.measure({k}, {turn})")),
            );
            assert_ok(&answer, "measure");
            let text = sql
                .value("DELETE FROM probe.samples RETURNING result::text")
                .expect("sample");
            let value: serde_json::Value = serde_json::from_str(&text).expect("json");
            let with = value["with_touch_us"].as_f64().expect("with");
            let plain = value["plain_us"].as_f64().expect("plain");
            let touch_calls_with = value["touch_calls_with"].as_i64().expect("tw");
            let touch_calls_plain = value["touch_calls_plain"].as_i64().expect("tp");
            let touch_time_with = value["touch_time_with_us"].as_f64().expect("tt");
            let cap_with = value["capture_calls_with"].as_i64().expect("cw");
            let cap_plain = value["capture_calls_plain"].as_i64().expect("cp");
            assert_eq!(touch_calls_with, k, "touch calls with k={k}");
            assert_eq!(touch_calls_plain, 0, "touch calls plain k={k}");
            assert_eq!(cap_with, cap_plain, "capture calls equal k={k}");
            assert!(
                with.is_finite() && plain.is_finite() && with > 0.0 && plain > 0.0,
                "finite positive times"
            );
            writeln!(
                out,
                "{turn},{k},{},{with:.3},{plain:.3},{:.3},{touch_calls_with},{touch_calls_plain},{touch_time_with:.3},{cap_with},{cap_plain}",
                if turn % 2 == 0 { "with_first" } else { "plain_first" },
                with - plain
            )
            .unwrap();
        }
    }
    out.flush().unwrap();
}
