// Adapted from history_update_pairs::each_many_row_update_verifies_identity_once_even_in_the_same_transaction
// and docs/research/history-capture-repeat.rs. No probe grants or trigger changes.
use blackbox::history::{APP, history};
use blackbox::history_earlier::assert_form;
use blackbox::own_database::{Migration, Own, assert_ok, ident, own_execute};
use blackbox::people::alice;
use std::time::Instant;

#[test]
fn abba() {
    let rev = std::env::var("REV").unwrap();
    let arm = std::env::var("ARM").unwrap();
    let schema =
        std::fs::read_to_string(format!("{rev}/crates/vibe/src/own_db_schema.sql")).unwrap();
    let start = schema
        .find("SELECT pg_catalog.array_agg(a.attname::text ORDER BY pg_catalog.array_position(i.indkey")
        .unwrap();
    let lookup = schema[start..].split_inclusive(';').next().unwrap();
    assert!(lookup.contains("v_relation AND i.indisprimary;"));
    let own = Own::start();
    let shapes = [
        ("narrow", 2, false),
        ("wide", 128, false),
        ("composite", 128, true),
    ];
    let mut ddl = vec![r#"CREATE FUNCTION counts() RETURNS numeric[] LANGUAGE sql VOLATILE AS $$
    SELECT ARRAY[sum(calls) FILTER(WHERE funcname='capture'),sum(calls) FILTER(WHERE funcname='attached'),
       sum(calls) FILTER(WHERE funcname='capture_pair'),sum(total_time) FILTER(WHERE funcname='capture')*1000,
       sum(total_time) FILTER(WHERE funcname='capture_pair')*1000,sum(total_time) FILTER(WHERE funcname='attached')*1000]::numeric[]
       FROM pg_stat_xact_user_functions WHERE schemaname='vm'
    $$;"#.to_string()];
    for (name, cols, composite) in shapes {
        let extras = (2..cols)
            .map(|i| format!(",c{i} int NOT NULL DEFAULT {i}"))
            .collect::<String>();
        let (pk, insert, pred, expected) = if composite {
            (
                "c127,id",
                "(id,v,c127) SELECT i%128,0,i/128",
                "id=1 AND c127=0",
                "ARRAY['c127','id']",
            )
        } else {
            ("id", "(id,v) SELECT i,0", "id=1", "ARRAY['id']")
        };
        ddl.push(format!(
            "CREATE TABLE {name}(id int,v int NOT NULL{extras},PRIMARY KEY({pk}));"
        ));
        ddl.push(format!(
            "INSERT INTO {name}{insert} FROM generate_series(0,255) i;"
        ));
        ddl.push(format!(r#"CREATE FUNCTION sample_{name}() RETURNS text LANGUAGE plpgsql VOLATILE AS $$
        DECLARE a numeric[]; b numeric[]; t timestamptz; elapsed numeric; matched int;
                v_relation oid := 'public.{name}'::regclass; v_key text[]; catalog_us numeric;
        BEGIN
          a := counts();
          t := clock_timestamp();
          FOR j IN 1..5 LOOP
            UPDATE public.{name} SET v=v+1 WHERE {pred};
            GET DIAGNOSTICS matched = ROW_COUNT;
            IF matched <> 1 THEN RAISE EXCEPTION 'unexpected row count'; END IF;
          END LOOP;
          elapsed := extract(epoch FROM clock_timestamp()-t)*1000000;
          b := counts();
          FOR j IN 1..3 LOOP
            IF b[j]-coalesce(a[j],0) IS DISTINCT FROM 5::numeric THEN
              RAISE EXCEPTION 'unexpected counts % %',a,b;
            END IF;
          END LOOP;
          -- Separate invoker-side proxy. Same SELECT as this revision's trigger,
          -- executed after the captured UPDATE sample, outside its timers.
          t := clock_timestamp();
          FOR j IN 1..30 LOOP
            {lookup}
          END LOOP;
          catalog_us := extract(epoch FROM clock_timestamp()-t)*1000000;
          IF v_key IS DISTINCT FROM {expected} THEN RAISE EXCEPTION 'wrong key %',v_key; END IF;
          RETURN concat_ws(',',round((b[4]-coalesce(a[4],0))/5,3),round(elapsed/5,3),
            round((b[5]-coalesce(a[5],0))/5,3),round((b[6]-coalesce(a[6],0))/5,3),round(catalog_us/30,3));
        END $$;"#));
    }
    let db = own.install(
        APP,
        &[Migration::new(
            "0000_items",
            &ddl.iter().map(String::as_str).collect::<Vec<_>>(),
        )],
    );
    assert_form(&db, 6);
    let sql = db.superuser();
    let actual = sql
        .value("SELECT prosrc FROM pg_proc WHERE oid='vm.capture()'::regprocedure")
        .unwrap();
    assert!(actual.contains(lookup));
    println!(
        "META {arm} {rev} pg={} cluster={} db={} indnkeyatts={}",
        sql.value("SHOW server_version").unwrap(),
        sql.value("SELECT system_identifier FROM pg_control_system()")
            .unwrap(),
        db.name,
        lookup.contains("indnkeyatts")
    );
    // Existing rig instrumentation only. The DB and this setting die with the rig.
    sql.batch(&format!(
        "ALTER DATABASE {} SET track_functions='all'",
        ident(&db.name)
    ));
    for turn in -4i32..15 {
        for j in 0..3 {
            let offset = usize::try_from(turn + 4).unwrap();
            let name = shapes[(j + offset) % shapes.len()].0;
            let op = own_execute("user", &format!("SELECT sample_{name}() AS times"));
            let start = Instant::now();
            let (_, answer) = own.one(&alice(), APP, &op);
            let wall = start.elapsed().as_secs_f64() * 1e6;
            assert_ok(&answer, "sample");
            let times = answer["ok"]["rows"][0][0].as_str().unwrap();
            assert_eq!(times.split(',').count(), 5);
            println!("ROW,{arm},{rev},{name},{turn},{times},{wall:.1}");
        }
    }
    let changes = history(&db);
    assert_eq!(changes.len(), 285);
    for (name, _, composite) in shapes {
        let found: Vec<_> = changes.iter().filter(|c| c["table_name"] == name).collect();
        assert_eq!(found.len(), 95);
        for (i, c) in found.into_iter().enumerate() {
            assert_eq!(c["kind"], "update");
            assert_eq!(c["new"]["v"], i + 1);
            assert_eq!(c["key"]["id"], 1);
            assert_eq!(
                c["key"].as_object().unwrap().len(),
                if composite { 2 } else { 1 }
            );
            if composite {
                assert_eq!(c["key"]["c127"], 0);
            }
        }
    }
    println!("DONE {arm} {rev} changes=285");
}
