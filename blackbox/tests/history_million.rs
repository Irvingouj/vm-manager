//! Measure one real host read. Only the fixture loader bypasses the host.
use std::time::{Duration, Instant};

use blackbox::history::{APP, platform_sql};
use blackbox::history_reading::{public, read_ok};
use blackbox::own_database::{Migration, Own};
use blackbox::people::alice;
use blackbox::sql::Sql;
use blackbox::wait;
use serde_json::json;

fn load(sql: &Sql) {
    let start = Instant::now();
    sql.batch(
        "SET statement_timeout = '10s';
         SET max_parallel_workers_per_gather = 0;
         SET temp_file_limit = '32MB';
         ALTER TABLE change_history SET (autovacuum_enabled = false)",
    );
    // At most 40 transactions, each 25,000 fixed-width keys and short rows.
    // Stop at 768 MiB of heap and indexes (plus at most one batch).
    for first in (1..=1_000_000).step_by(25_000) {
        assert!(start.elapsed() < Duration::from_secs(90));
        sql.batch(&format!(
            "INSERT INTO change_history
             (application,id,at,schema_name,table_name,kind,key,new,user_id,actor,migration)
             SELECT '{APP}', i, now(), 'public','items','insert',
                    jsonb_build_object('id',i), jsonb_build_object('id',i),
                    'loader','migration','seed'
             FROM generate_series({first}, {first}+24999) AS i"
        ));
        let bytes = sql
            .value("SELECT pg_total_relation_size('change_history')")
            .unwrap();
        assert!(bytes.parse::<u64>().unwrap() <= 768 * 1024 * 1024);
    }
    sql.batch("ANALYZE change_history");
    assert_eq!(
        sql.value("SELECT count(*) FROM change_history").as_deref(),
        Some("1000000")
    );
    sql.batch("SELECT pg_stat_force_next_flush()");
    eprintln!(
        "Million changes: loaded and analyzed in {:?}, size including indexes: {}",
        start.elapsed(),
        sql.value("SELECT pg_size_pretty(pg_total_relation_size('change_history'))")
            .unwrap()
    );
}

#[derive(Debug)]
struct Reads {
    sequential: i64,
    entries: i64,
    key_scans: i64,
}

fn reads(sql: &Sql) -> Reads {
    let rows = sql.batch(
        "SELECT t.seq_scan, sum(i.idx_tup_read),
                coalesce(sum(i.idx_scan) FILTER (WHERE pg_get_indexdef(i.indexrelid) ~ '\\mkey\\M'),0)
         FROM pg_stat_user_tables t JOIN pg_stat_user_indexes i USING (relid)
         WHERE t.relid = 'change_history'::regclass GROUP BY t.seq_scan",
    );
    let count = |n: usize| rows[0][n].as_ref().unwrap().parse().unwrap();
    Reads {
        sequential: count(0),
        entries: count(1),
        key_scans: count(2),
    }
}

#[test]
fn host_finds_one_change_among_a_million_by_key() {
    let own = Own::start();
    let db = own.install(
        APP,
        &[Migration::new(
            "items",
            &["CREATE TABLE items(id integer PRIMARY KEY)"],
        )],
    );
    let sql = platform_sql(&db);
    load(&sql);
    // No other requests or writes in this database during the measurement.
    let call = public("user", "items", &json!({"key":{"id":413017}}));
    let before = reads(&sql);
    let start = Instant::now();
    let (_, changes, _) = read_ok(&own, APP, &alice(), &call);
    eprintln!(
        "Million changes: one HTTP request through history took {:?}",
        start.elapsed()
    );
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["id"], "413017");
    assert_eq!(changes[0]["new"], json!([413017]));

    // Postgres publishes backend statistics asynchronously.
    wait::eventually(Duration::from_secs(5), || {
        let now = reads(&sql);
        now.entries > before.entries || now.sequential > before.sequential
    });
    let after = reads(&sql);
    eprintln!(
        "Before {before:?}, after {after:?}; index, scans, entries read: {:?}",
        sql.batch(
            "SELECT pg_get_indexdef(indexrelid), idx_scan, idx_tup_read
                   FROM pg_stat_user_indexes WHERE relid = 'change_history'::regclass"
        )
    );
    assert_eq!(after.sequential, before.sequential);
    assert!(after.key_scans > before.key_scans);
    // Allow tree boundaries and structure entries, reject a broad index walk.
    assert!((1..=100).contains(&(after.entries - before.entries)));
}
