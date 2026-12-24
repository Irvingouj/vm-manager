//! Replay instructions in history-capture-cost.md. Disposable database only.
use blackbox::history::APP;
use blackbox::own_database::{Migration, Own, assert_ok, own_execute};
use blackbox::people::alice;
use blackbox::sql::Sql;
use std::fmt::Write;
use std::time::Instant;

fn value(sql: &Sql, query: &str) -> String {
    sql.value(query).unwrap()
}

fn micros(sql: &Sql, report: &mut String) {
    for statement in [
        "1",
        "vm.transaction_key()",
        "vm.before_commit()",
        "set_config('vm.ctx', repeat('x',192), true)",
    ] {
        let query = "SELECT probe.elapsed()";
        sql.batch(&format!(
            "CREATE OR REPLACE FUNCTION probe.elapsed() RETURNS numeric LANGUAGE plpgsql AS $$
        DECLARE t timestamptz;
        BEGIN
          PERFORM {statement};
          t := clock_timestamp();
          FOR i IN 1..50 LOOP PERFORM {statement}; END LOOP;
          RETURN round(extract(epoch FROM clock_timestamp()-t)*1000000/50,2);
        END $$"
        ));
        write!(report, "server {statement}:").unwrap();
        for _ in 0..5 {
            write!(report, " {}", value(sql, query)).unwrap();
        }
        writeln!(report).unwrap();
    }
    sql.batch("BEGIN");
    // Each simple-query message goes in a single exchange. Use dummy data only.
    let attach = format!(
        "SELECT set_config('vm.ctx','{}',true); SELECT 1",
        "x".repeat(192)
    );
    let key = "SELECT vm.transaction_key()";
    let joined = format!("{key}; {attach}");
    for turn in 0..6 {
        for offset in 0..5 {
            let (label, messages): (_, &[&str]) = match (turn + offset) % 5 {
                0 => ("baseline", &["SELECT 1"]),
                1 => ("key", &[key]),
                2 => ("joined", &[&joined]),
                3 => ("split", &[key, &attach]),
                _ => ("attach", &[&attach]),
            };
            let t = Instant::now();
            for _ in 0..25 {
                for message in messages {
                    sql.batch(message);
                }
            }
            writeln!(
                report,
                "client {turn} {label} {:.2}",
                t.elapsed().as_secs_f64() * 1e6 / 25.
            )
            .unwrap();
        }
    }
    sql.batch("ROLLBACK");
}

#[test]
fn cost() {
    let own = Own::start();
    let migration = Migration::new(
        "0000_items",
        &[
            "CREATE TABLE items(id int PRIMARY KEY, v int NOT NULL);",
            "INSERT INTO items SELECT i,0 FROM generate_series(1,256) i;",
        ],
    );
    let db = own.install(APP, &[migration]);
    let sql = db.superuser();
    sql.batch(&format!(
        "ALTER DATABASE \"{}\" SET track_functions='all'",
        db.name
    ));
    sql.batch(&format!(r#"
      CREATE SCHEMA probe;
      CREATE TABLE probe.plain (LIKE public.items INCLUDING ALL);
      INSERT INTO probe.plain SELECT * FROM public.items;
      CREATE TABLE probe.sink(n int);
      CREATE TABLE probe.samples(n int, captured numeric, plain numeric, stats text);
      GRANT USAGE ON SCHEMA probe TO "{role}";
      GRANT SELECT,UPDATE ON probe.plain TO "{role}";
      GRANT INSERT ON probe.samples,probe.sink TO "{role}";
      CREATE FUNCTION probe.measure(k int, turn int) RETURNS int LANGUAGE plpgsql AS $$
      DECLARE t timestamptz; a numeric; b numeric; prior jsonb; affected integer;
      BEGIN
        SELECT jsonb_object_agg(funcname,jsonb_build_array(calls,total_time)) INTO prior
        FROM pg_stat_xact_user_functions WHERE schemaname='vm';
        FOR j IN 1..2 LOOP
          IF (turn+j)%2=0 THEN
            t:=clock_timestamp();
            UPDATE public.items SET v=v+1 WHERE id<=k;
            a:=extract(epoch FROM clock_timestamp()-t)*1000000;
          ELSE
            t:=clock_timestamp();
            UPDATE probe.plain SET v=v+1 WHERE id<=k;
            b:=extract(epoch FROM clock_timestamp()-t)*1000000;
          END IF;
          GET DIAGNOSTICS affected = ROW_COUNT;
          IF affected<>k THEN RAISE EXCEPTION 'wrong count'; END IF;
        END LOOP;
        INSERT INTO probe.samples SELECT k,a,b,string_agg(funcname||':'||
          (calls-coalesce((prior->funcname->>0)::bigint,0))||':'||
          round((total_time::numeric-coalesce((prior->funcname->>1)::numeric,0))*1000,1),',' ORDER BY funcname)
        FROM pg_stat_xact_user_functions WHERE schemaname='vm' AND funcname IN ('attached','capture','transaction_key');
        RETURN k;
      END $$;
    "#,role=db.runtime));
    let mut report = format!("Postgres {}\n", value(&sql, "SHOW server_version"));
    let mut idle = Vec::new();
    for _ in 0..3 {
        let (_, answer) = own.one(
            &alice(),
            APP,
            &own_execute("user", "UPDATE items SET v=v+1 WHERE id=1"),
        );
        assert_ok(&answer, "warm up");
        sql.batch("UPDATE probe.plain SET v=v+1 WHERE id=1");
    }
    for extra in [0, 24] {
        for i in 0..extra {
            let c = db.superuser();
            c.batch(&format!(
                "BEGIN; SELECT pg_advisory_xact_lock({i},g) FROM generate_series(1,16) g"
            ));
            idle.push(c);
        }
        let locks = "SELECT count(*)||' advisory='||count(*) FILTER (WHERE locktype='advisory') FROM pg_locks";
        writeln!(report, "extra={extra} locks={}", value(&sql, locks)).unwrap();
        micros(&sql, &mut report);
        for turn in 0..8 {
            for k in [1, 32, 256] {
                let call = own_execute(
                    "user",
                    &format!("INSERT INTO probe.sink SELECT probe.measure({k},{turn})"),
                );
                let (_, answer) = own.one(&alice(), APP, &call);
                assert_ok(&answer, "instrumented write");
                let sample = value(
                    &sql,
                    "DELETE FROM probe.samples RETURNING captured::int||' '||plain::int||' '||coalesce(stats,'missing')",
                );
                let call = own_execute(
                    "user",
                    &format!("UPDATE items SET v=v+1 WHERE id BETWEEN 1 AND {k}"),
                );
                let t = Instant::now();
                let (_, answer) = own.one(&alice(), APP, &call);
                let wall = t.elapsed().as_micros();
                assert_ok(&answer, "ordinary write");
                sql.batch(&format!(
                    "UPDATE probe.plain SET v=v+1 WHERE id BETWEEN 1 AND {k}"
                ));
                writeln!(report, "{turn} {k} {wall} {sample}").unwrap();
            }
        }
        writeln!(report, "end locks={}", value(&sql, locks)).unwrap();
    }
    drop(idle);
    std::fs::write("../docs/research/history-capture-cost.log", report).unwrap();
}
