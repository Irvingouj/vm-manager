//! Included columns are payload, outside the primary key.

use std::time::Duration;

use blackbox::INSTALLER;
use blackbox::changed_outside::{Stopped, stop};
use blackbox::history::{
    APP, Change, assert_change, history, history_where, platform_sql, send_later_ok,
};
use blackbox::history_reading::{public, read_ok, write};
use blackbox::own_database::{Migration, Own, OwnDatabase};
use blackbox::people::alice;
use blackbox::sql::Sql;
use blackbox::wait;
use serde_json::{Value, json};

fn change_keys(own: &Own) -> (OwnDatabase, String) {
    let db = own.install(
        APP,
        &[Migration::new(
            "0000_covering",
            &[
                "CREATE TABLE items (id int, v int, PRIMARY KEY (id) INCLUDE (v));",
                "INSERT INTO items VALUES (1,10),(2,20);",
            ],
        )],
    );
    let request = write(
        own,
        APP,
        &alice(),
        "user",
        "UPDATE items SET id=10-id, v=v+1",
    );
    (db, request)
}

#[test]
fn included_values_are_in_the_images_and_changed_but_never_the_stored_key() {
    let own = Own::start();
    let (db, request) = change_keys(&own);
    let mut rows = history(&db);
    assert_eq!(rows.len(), 2);
    rows.sort_by_key(|row| row["old"]["id"].as_i64());
    for (id, row) in (1..=2).zip(rows) {
        assert_change(
            &row,
            &Change::by(&alice().id, "user", &request)
                .on("public", "items")
                .update(
                    json!({"id":id}),
                    json!({"id":id,"v":10*id}),
                    json!({"id":10-id,"v":10*id+1}),
                    json!(["id", "v"]),
                ),
            "covering primary key",
        );
    }
}

#[test]
fn history_finds_the_update_by_original_id_alone() {
    let own = Own::start();
    let (_, request) = change_keys(&own);
    let call = public("user", "items", &json!({"key":{"id":1}}));
    let (_, changes, _) = read_ok(&own, APP, &alice(), &call);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["request"], request);
    assert_eq!(changes[0]["old"], json!([1, 10]));
    assert_eq!(changes[0]["new"], json!([9, 11]));
}

#[test]
fn history_rejects_an_included_column_even_when_its_value_matches() {
    let own = Own::start();
    change_keys(&own);
    let call = public("user", "items", &json!({"key":{"id":1,"v":10}}));
    let (_, changes, _) = read_ok(&own, APP, &alice(), &call);
    assert!(changes.is_empty(), "unexpected matches: {changes:?}");
}

#[test]
fn insert_payload_update_and_delete_share_one_key() {
    let own = Own::start();
    let db = own.install(
        APP,
        &[Migration::new(
            "0000_items",
            &["CREATE TABLE items (id int, v int, PRIMARY KEY(id) INCLUDE(v));"],
        )],
    );
    let run = |sql| write(&own, APP, &alice(), "user", sql);
    let insert = run("INSERT INTO items VALUES (1,10)");
    let update = run("UPDATE items SET v=11 WHERE id=1");
    let delete = run("DELETE FROM items WHERE id=1");
    let rows = history(&db);
    assert_eq!(rows.len(), 3);
    let keys: Vec<_> = rows.iter().map(|r| &r["key"]).collect();
    assert_eq!(json!(keys), json!([{"id":1},{"id":1},{"id":1}]));
    let user = alice();
    let key = json!({"id":1});
    let first = json!({"id":1,"v":10});
    let last = json!({"id":1,"v":11});
    assert_change(
        &rows[0],
        &Change::by(&user.id, "user", &insert)
            .on("public", "items")
            .insert(key.clone(), first.clone()),
        "insert with included payload",
    );
    assert_change(
        &rows[1],
        &Change::by(&user.id, "user", &update)
            .on("public", "items")
            .update(key.clone(), first, last.clone(), json!(["v"])),
        "only the included payload changes",
    );
    assert_change(
        &rows[2],
        &Change::by(&user.id, "user", &delete)
            .on("public", "items")
            .delete(key.clone(), last),
        "delete with included payload",
    );
    let (_, changes, _) = read_ok(
        &own,
        APP,
        &user,
        &public("user", "items", &json!({"key":key})),
    );
    let requests: Vec<_> = changes
        .iter()
        .map(|r| r["request"].as_str().unwrap())
        .collect();
    assert_eq!(requests, [delete, update, insert]);
}

fn composite(definition: &str) {
    let own = Own::start();
    let db = own.install(APP, &[Migration::new("0000_items", &[definition])]);
    write(
        &own,
        APP,
        &alice(),
        "user",
        "INSERT INTO items(id,v,tenant) VALUES (7,10,1),(7,20,2),(8,30,1)",
    );
    let rows = history(&db);
    assert_eq!(rows.len(), 3);
    for row in rows {
        assert_eq!(
            row["key"],
            json!({"tenant":row["new"]["tenant"],"id":row["new"]["id"]})
        );
    }
    let lookup = |key: Value| {
        read_ok(
            &own,
            APP,
            &alice(),
            &public("user", "items", &json!({"key":key})),
        )
        .1
    };
    let matches = lookup(json!({"id":"7","tenant":1}));
    assert_eq!(matches.len(), 1);
    assert_eq!(matches[0]["new"], json!([7, 10, 1]));
    for wrong in [
        json!({"id":7}),
        json!({"tenant":1}),
        json!({"id":7,"tenant":1,"v":10}),
    ] {
        assert!(lookup(wrong).is_empty());
    }
}

#[test]
fn composite_key_order_can_differ_from_table_order() {
    composite("CREATE TABLE items(id int,v int,tenant int,PRIMARY KEY(tenant,id));");
}

#[test]
fn composite_key_keeps_both_columns_but_excludes_payload() {
    composite("CREATE TABLE items(id int,v int,tenant int,PRIMARY KEY(tenant,id) INCLUDE(v));");
}

#[test]
fn attaching_a_prefilled_table_uses_the_partitioned_parents_key() {
    let own = Own::start();
    let mut sent = vec![Migration::new(
        "0000_parts",
        &["CREATE TABLE parts(id int,v int,PRIMARY KEY(id) INCLUDE(v)) PARTITION BY RANGE (id);"],
    )];
    let db = own.install(APP, &sent);
    let name = "0001_attach";
    send_later_ok(
        &own,
        &mut sent,
        &[Migration::new(
            name,
            &[
                "CREATE TABLE incoming (LIKE parts);",
                "INSERT INTO incoming VALUES (1,10),(2,20);",
                "ALTER TABLE parts ATTACH PARTITION incoming FOR VALUES FROM (1) TO (10);",
            ],
        )],
    );
    let mut rows = history_where(&db, "h.kind <> 'structure'");
    assert_eq!(rows.len(), 2);
    rows.sort_by_key(|r| r["new"]["id"].as_i64());
    for (id, row) in (1..=2).zip(rows) {
        assert_change(
            &row,
            &Change::by_migration(INSTALLER, name)
                .on("public", "parts")
                .insert(json!({"id":id}), json!({"id":id,"v":10*id})),
            "attached row",
        );
    }
}

#[test]
fn rewriting_the_included_payload_pairs_rows_by_the_unchanged_key() {
    let own = Own::start();
    let mut sent = vec![Migration::new(
        "0000_items",
        &[
            "CREATE TABLE items(id int,v int,PRIMARY KEY(id) INCLUDE(v));",
            "INSERT INTO items VALUES (1,10),(2,20);",
        ],
    )];
    let db = own.install(APP, &sent);
    let name = "0001_rewrite";
    send_later_ok(
        &own,
        &mut sent,
        &[Migration::new(
            name,
            &["ALTER TABLE items ALTER COLUMN v TYPE int USING 30-v;"],
        )],
    );
    let mut rows = history_where(&db, "h.kind <> 'structure'");
    assert_eq!(rows.len(), 2, "{rows:?}");
    rows.sort_by_key(|r| r["old"]["id"].as_i64());
    for (id, row) in (1..=2).zip(rows) {
        assert_change(
            &row,
            &Change::by_migration(INSTALLER, name)
                .on("public", "items")
                .update(
                    json!({"id":id}),
                    json!({"id":id,"v":10*id}),
                    json!({"id":id,"v":30-10*id}),
                    json!(["v"]),
                ),
            "rewritten included value",
        );
    }
}

#[derive(Debug)]
struct IndexReads {
    sequential: i64,
    key_entries: i64,
    all_entries: i64,
}

fn reads(sql: &Sql) -> IndexReads {
    let rows = sql.batch(
        "SELECT t.seq_scan,
                coalesce(sum(i.idx_tup_read) FILTER (WHERE i.indexrelname='change_history_row'),0),
                sum(i.idx_tup_read)
         FROM pg_stat_user_tables t JOIN pg_stat_user_indexes i USING (relid)
         WHERE t.relid='change_history'::regclass GROUP BY t.seq_scan",
    );
    let count = |column: usize| rows[0][column].as_ref().unwrap().parse().unwrap();
    IndexReads {
        sequential: count(0),
        key_entries: count(1),
        all_entries: count(2),
    }
}

fn stop_and_drain(own: Own, sql: &Sql) -> Stopped {
    // pg_stat_force_next_flush affects only the loader. Other backends can
    // still owe statistics for building indexes on the empty table or for
    // reading a key. Stop the program so it cannot open more connections,
    // then wait for all its backends to publish on exit. Each poll and the
    // subsequent sample run in separate transactions on the observer.
    let stopped = stop(own);
    assert!(
        wait::eventually(Duration::from_secs(5), || {
            sql.value(
                "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database()
                 AND backend_type='client backend' AND pid<>pg_backend_pid()",
            )
            .as_deref()
                == Some("0")
        }),
        "the program's platform database sessions did not exit"
    );
    stopped
}

fn indexed_lookup(definition: &str) {
    let own = Own::start();
    let db = own.install(APP, &[Migration::new("0000_items", &[definition])]);
    let sql = platform_sql(&db);
    // A bounded variant of history_million's loader. Give every exact key
    // a newer ambiguous neighbour. No host writes during the measurement.
    sql.batch(&format!(
        "SET statement_timeout = '10s';
         INSERT INTO change_history
            (application,id,at,schema_name,table_name,kind,key,new,user_id,actor,migration)
         SELECT '{APP}', i, now(), 'public','items','insert',
                CASE WHEN i<=4096 THEN jsonb_build_object('id',k)
                     ELSE jsonb_build_object('id',k,'v',i) END,
                jsonb_build_object('id',k,'v',i), 'loader','migration','seed'
         FROM (SELECT i, 1+(i-1)%4096 AS k FROM generate_series(1,8192) AS i) AS seed;
         ANALYZE change_history;
         SELECT pg_stat_force_next_flush();"
    ));
    // Warm a different key and verify its statistics reached the baseline.
    // The restarted program receives exactly one measured request.
    let warm = public("user", "items", &json!({"key":{"id":42}}));
    let (_, warmed, _) = read_ok(&own, APP, &alice(), &warm);
    assert_eq!(warmed.len(), 1);
    assert_eq!(warmed[0]["id"], "42");
    let stopped = stop_and_drain(own, &sql);
    let own = stopped.start();
    let call = public("user", "items", &json!({"key":{"id":1703}}));
    let before = reads(&sql);
    assert!(
        before.key_entries > 0,
        "missing warm-up statistics: {before:?}"
    );
    let (_, changes, _) = read_ok(&own, APP, &alice(), &call);
    stop_and_drain(own, &sql);
    let after = reads(&sql);
    assert_eq!(changes.len(), 1);
    assert_eq!(changes[0]["id"], "1703");
    assert_eq!(changes[0]["key"], json!({"id":1703}));
    assert_eq!(changes[0]["new"], json!([1703, 1703]));
    assert_eq!(
        after.sequential, before.sequential,
        "{before:?} -> {after:?}"
    );
    assert!(
        after.key_entries > before.key_entries,
        "{before:?} -> {after:?}"
    );
    assert!(
        (1..=100).contains(&(after.all_entries - before.all_entries)),
        "{before:?} -> {after:?}"
    );
}

#[test]
fn indexed_exact_lookup_with_a_plain_primary_key() {
    indexed_lookup("CREATE TABLE items(id int PRIMARY KEY,v int);");
}

#[test]
fn indexed_exact_lookup_with_an_included_column() {
    indexed_lookup("CREATE TABLE items(id int,v int,PRIMARY KEY(id) INCLUDE(v));");
}
