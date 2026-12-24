//! Replay from history-capture-repeat.md. Only the rig's private Postgres.
use blackbox::history::APP;
use blackbox::own_database::{Migration, Own, assert_ok, own_execute};
use blackbox::people::alice;
use blackbox::sql::Sql;
use std::fmt::Write;

fn install_probe(sql: &Sql, role: &str) {
    sql.batch(&format!(
        r#"
        CREATE SCHEMA probe;
        CREATE TABLE probe.results(sample text);
        GRANT USAGE ON SCHEMA probe TO "{role}";
        GRANT INSERT ON probe.results TO "{role}";

        -- One snapshot, in calls and inclusive microseconds. The initial
        -- transaction key request is outside the measured differences.
        CREATE FUNCTION probe.snapshot() RETURNS numeric[] LANGUAGE sql VOLATILE AS $$
          SELECT ARRAY[
            coalesce(sum(calls) FILTER (WHERE funcname='attached'),0),
            coalesce(sum(calls) FILTER (WHERE funcname='transaction_key'),0),
            coalesce(sum(calls) FILTER (WHERE funcname='capture'),0),
            coalesce(sum(total_time) FILTER (WHERE funcname='attached'),0)::numeric * 1000,
            coalesce(sum(total_time) FILTER (WHERE funcname='transaction_key'),0)::numeric * 1000
          ]::numeric[]
          FROM pg_stat_xact_user_functions WHERE schemaname='vm'
        $$;

        CREATE FUNCTION probe.measure(extra_before int) RETURNS text LANGUAGE plpgsql AS $$
        DECLARE
          prior numeric[]; current_stats numeric[]; check_stats numeric[];
          t timestamptz; affected int; baseline_us numeric; repeat_us numeric;
          attached numeric[]; nested numeric[]; reads numeric[]; updates numeric[];
          counts text[]; backend int := pg_backend_pid(); tx xid8 := pg_current_xact_id();
        BEGIN
          t := clock_timestamp();
          prior := probe.snapshot();
          baseline_us := extract(epoch FROM clock_timestamp()-t)*1000000;
          FOR i IN 1..3 LOOP
            IF i = extra_before THEN
              t := clock_timestamp();
              check_stats := probe.snapshot();
              repeat_us := extract(epoch FROM clock_timestamp()-t)*1000000;
              IF check_stats IS DISTINCT FROM prior THEN
                RAISE EXCEPTION 'statistics changed during a repeated read';
              END IF;
            END IF;
            t := clock_timestamp();
            UPDATE public.items SET v=v+1 WHERE id=1;
            GET DIAGNOSTICS affected = ROW_COUNT;
            updates[i] := extract(epoch FROM clock_timestamp()-t)*1000000;
            t := clock_timestamp();
            current_stats := probe.snapshot();
            reads[i] := extract(epoch FROM clock_timestamp()-t)*1000000;
            IF affected <> 1 OR backend <> pg_backend_pid() OR tx <> pg_current_xact_id() THEN
              RAISE EXCEPTION 'row count, backend or transaction changed';
            END IF;
            counts[i] := concat_ws('/',current_stats[1]-prior[1],
                                        current_stats[2]-prior[2],current_stats[3]-prior[3]);
            IF counts[i] <> '1/1/1' THEN
              RAISE EXCEPTION 'unexpected function counts: %', counts[i];
            END IF;
            attached[i] := round(current_stats[4]-prior[4],3);
            nested[i] := round(current_stats[5]-prior[5],3);
            prior := current_stats;
          END LOOP;
          RETURN concat_ws(' ', extra_before, baseline_us::int, repeat_us::int,
            array_to_string(counts,','), array_to_string(updates::int[],','),
            array_to_string(reads::int[],','), array_to_string(attached,','),
            array_to_string(nested,','), attached[1]-attached[2],
            attached[1]-attached[3], attached[2]-attached[3]);
        END $$;
        "#
    ));
}

fn lock_count(sql: &Sql) -> String {
    sql.value(
        "SELECT count(*)||' advisory='||count(*) FILTER (WHERE locktype='advisory') FROM pg_locks",
    )
    .unwrap()
}

#[test]
fn repeat() {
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
    install_probe(&sql, &db.runtime);
    let version = sql.value("SHOW server_version").unwrap();
    let mut log = format!("Postgres {version}\n");
    log.push_str("extra turn extra_before initial_read extra_read calls(A/K/C) update read A K A1-A2 A1-A3 A2-A3 (us)\n");
    let mut idle = Vec::new();
    for extra in [0, 24] {
        for i in 0..extra {
            let c = db.superuser();
            c.batch(&format!(
                "BEGIN; SELECT pg_advisory_xact_lock({i},g) FROM generate_series(1,16) g"
            ));
            idle.push(c);
        }
        writeln!(log, "start locks={}", lock_count(&sql)).unwrap();
        for turn in -1..=7 {
            // Reverse the alternation across phases for seven observations per arm.
            let before = if (turn + extra / 24) % 2 == 0 { 2 } else { 3 };
            let call = own_execute(
                "user",
                &format!("INSERT INTO probe.results SELECT probe.measure({before})"),
            );
            let (_, answer) = own.one(&alice(), APP, &call);
            assert_ok(&answer, "three consecutive updates");
            let sample = sql
                .value("DELETE FROM probe.results RETURNING sample")
                .unwrap();
            writeln!(log, "{extra} {turn} {sample}").unwrap();
        }
        writeln!(log, "end locks={}", lock_count(&sql)).unwrap();
    }
    drop(idle);
    assert_eq!(
        sql.value("SELECT v FROM public.items WHERE id=1").unwrap(),
        "54"
    );
    std::fs::write("../docs/research/history-capture-repeat.log", log).unwrap();
}
