//! Rotating the Change history identity keys (CONTRACT.md, "Rotating the
//! Change history identity keys"; ADR 0053).

use std::sync::Barrier;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use blackbox::admin;
use blackbox::changed_outside::stop;
use blackbox::history::{
    APP, NO_IDENTITY, attempt, base64, from_hex, history, history_standard, identity_now,
    session_as, table_rows,
};
use blackbox::history_earlier::{
    CURRENT_FORM, FORM_NINE, assert_form, duplicate_ids, with_programs,
};
use blackbox::lost_answer::HeldPostgres;
use blackbox::out_of_reach::{capture_triggers, platform_role};
use blackbox::outbound_surface::DbProxy;
use blackbox::own_database::{
    Own, OwnDatabase, assert_ok, comment_of, ident, literal, own_execute, own_query,
};
use blackbox::people::{administrator, alice, installer};
use blackbox::postgres::{Platform, PrivatePostgres, shared};
use blackbox::scenario::Scenario;
use blackbox::server_log::{Entry, entries, log_everything, sent_by};
use blackbox::shared_database::token;
use blackbox::sql::Sql;
use blackbox::transactions::{
    Target, Txs, begin, commit, execute_in, insert_marker, query_in, sleep, step,
};
use blackbox::vm::VmOptions;
use blackbox::{Request, Response, User, Vm, assert_api_error};
use serde_json::{Value, json};

struct Keys {
    generation: i64,
    k1: String,
    k2: String,
}

fn read_keys_via(sql: &Sql) -> Keys {
    let rows = sql.batch(
        "SELECT generation::text, encode(k1, 'hex'), encode(k2, 'hex'),
                octet_length(k1)::text, octet_length(k2)::text
           FROM vm.keys",
    );
    assert_eq!(rows.len(), 1, "expected one row in vm.keys, got {rows:?}");
    let row = &rows[0];
    let text = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
    assert_eq!(text(3), "32", "expected k1 to be 32 bytes: {row:?}");
    assert_eq!(text(4), "32", "expected k2 to be 32 bytes: {row:?}");
    assert_ne!(text(1), text(2), "expected k1 and k2 to differ: {row:?}");
    Keys {
        generation: text(0)
            .parse()
            .unwrap_or_else(|_| panic!("expected an integer generation, got {row:?}")),
        k1: text(1),
        k2: text(2),
    }
}

fn read_keys(db: &OwnDatabase) -> Keys {
    read_keys_via(&db.superuser())
}

fn assert_no_key_material(text: &str, keys: &Keys, context: &str) {
    for (name, hex) in [("k1", keys.k1.as_str()), ("k2", keys.k2.as_str())] {
        let bytes = from_hex(hex).unwrap_or_else(|| panic!("{context}: key is not hex: {hex}"));
        for form in [hex.to_owned(), base64(&bytes, false), base64(&bytes, true)] {
            assert!(
                !text.contains(&form),
                "{context}: key {name} appears in the answer or log as {form:?}"
            );
        }
    }
}

fn rotated_records(vm: &Vm) -> Vec<Value> {
    vm.records()
        .into_iter()
        .filter(|record| record["event"] == "history-keys-rotated")
        .collect()
}

fn rotate_request_without_body(vm: &Vm, application: &str) -> Request {
    let path = format!("/v1/applications/{application}/history-keys/rotate");
    vm.api_as(&administrator()).request(&path).method("POST")
}

fn rotate_as_admin(vm: &Vm, application: &str, body: Option<&str>) -> Response {
    let path = format!("/v1/applications/{application}/history-keys/rotate");
    let api = vm.api_as(&administrator());
    match body {
        Some(body) => api.post_raw(&path, body),
        None => api.request(&path).method("POST").send(),
    }
}

fn rotate_as_admin_within(vm: &Vm, application: &str, timeout: Duration) -> Response {
    rotate_request_without_body(vm, application)
        .timeout(timeout)
        .send()
}

fn send_own_call(
    own: &Own,
    user: &User,
    application: &str,
    call: &Value,
    timeout: Duration,
) -> Result<Response, String> {
    own.vm
        .request(application, "/")
        .as_user(user)
        .method("POST")
        .json(&json!({ "calls": [call] }))
        .timeout(timeout)
        .try_send()
}

fn response_is_unavailable(response: &Response) -> bool {
    if response.status == 503 {
        return true;
    }
    if response.status != 200 {
        return false;
    }
    let body = response.json();
    body["answers"][0].get("ok").is_none()
        && body["answers"][0]["error"]["kind"].as_str() == Some("unavailable")
}

fn assert_own_call_unavailable(response: &Response, context: &str) {
    if response.status == 503 {
        let text = response.text().to_ascii_lowercase();
        assert!(
            text.contains("unavailable"),
            "{context}: expected `503` `unavailable`\n{}",
            response.describe()
        );
        return;
    }
    assert_eq!(
        response.status,
        200,
        "{context}: expected the operation to be unavailable, got\n{}",
        response.describe()
    );
    let body = response.json();
    assert!(
        body["answers"][0].get("ok").is_none(),
        "{context}: expected the old key not to be used, got {body}"
    );
    assert_eq!(
        body["answers"][0]["error"]["kind"].as_str(),
        Some("unavailable"),
        "{context}: expected `unavailable`, got {body}"
    );
}

fn current_ctx(own: &Own, actor: &str) -> String {
    let (_, answer) = own.one(
        &alice(),
        APP,
        &own_query(actor, "SELECT current_setting('vm.ctx') AS ctx"),
    );
    assert_ok(&answer, "reading vm.ctx");
    answer["ok"]["rows"][0][0]
        .as_str()
        .filter(|ctx| !ctx.is_empty())
        .unwrap_or_else(|| panic!("expected vm.ctx to be non-empty text, got {answer}"))
        .to_owned()
}

fn session_on(url: &str, role: Option<&str>) -> Sql {
    let sql = Sql::connect(url)
        .unwrap_or_else(|error| panic!("cannot reach the own database for the test: {error}"));
    if let Some(role) = role {
        sql.batch(&format!("SET ROLE {}", ident(role)));
        let who = sql.value("SELECT current_user::text");
        assert_eq!(
            who.as_deref(),
            Some(role),
            "the harness's own check: the session must be {role}"
        );
    }
    sql
}

fn assert_old_ctx_refused_on(sql: &Sql, ctx: &str) {
    sql.batch("BEGIN");
    let set = attempt(
        sql,
        &format!("SELECT set_config('vm.ctx', {}, true)", literal(ctx)),
    );
    assert!(
        set.is_ok(),
        "expected setting old vm.ctx to succeed, got {set:?}"
    );
    let identity = identity_now(sql);
    assert!(
        matches!(&identity, Err(error) if error.code == NO_IDENTITY),
        "expected old vm.ctx in a new transaction to fail with {NO_IDENTITY}, got {identity:?}"
    );
    let write = attempt(sql, "INSERT INTO things (title) VALUES ('old ctx replay')");
    assert!(
        matches!(&write, Err(error) if error.code == NO_IDENTITY),
        "expected a write with old vm.ctx to fail with {NO_IDENTITY}, got {write:?}"
    );
    sql.batch("ROLLBACK");
}

fn assert_old_ctx_refused(db: &OwnDatabase, ctx: &str) {
    let sql = session_as(db, Some(&db.runtime));
    assert_old_ctx_refused_on(&sql, ctx);
}

fn read_key_pair_without_generation(db: &OwnDatabase) -> (String, String) {
    let rows = db.rows(
        "SELECT encode(k1, 'hex'), encode(k2, 'hex'),
                octet_length(k1)::text, octet_length(k2)::text
           FROM vm.keys",
    );
    assert_eq!(rows.len(), 1, "expected one row in vm.keys, got {rows:?}");
    let row = &rows[0];
    let text = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
    assert_eq!(text(2), "32", "expected k1 to be 32 bytes: {row:?}");
    assert_eq!(text(3), "32", "expected k2 to be 32 bytes: {row:?}");
    assert_ne!(text(0), text(1), "expected k1 and k2 to differ: {row:?}");
    (text(0), text(1))
}

fn forged_old_key_ctx_sql(keys: &Keys) -> String {
    let identity = json!({
        "user_id": "alice",
        "application": APP,
        "actor": "user",
        "request": "forged-with-retired-key",
    })
    .to_string();
    format!(
        "WITH i AS (SELECT {}::text AS id)
         SELECT set_config('vm.ctx',
           encode(sha256(decode('{}', 'hex') || sha256(decode('{}', 'hex') || convert_to(
             'vm.ctx v1' || chr(10) || vm.transaction_key() || chr(10) || i.id, 'UTF8'))), 'hex') || i.id,
           true)
           FROM i",
        literal(&identity),
        keys.k2,
        keys.k1
    )
}

fn assert_old_key_refused_in_new_write_transaction_on(sql: &Sql, keys: &Keys) {
    sql.batch("BEGIN");
    let set = attempt(sql, &forged_old_key_ctx_sql(keys));
    assert!(
        set.is_ok(),
        "expected setting a forged vm.ctx under the retired key to succeed, got {set:?}"
    );
    let identity = identity_now(sql);
    assert!(
        matches!(&identity, Err(error) if error.code == NO_IDENTITY),
        "expected the retired key in a new read-write transaction to fail with {NO_IDENTITY}, got {identity:?}"
    );
    let write = attempt(
        sql,
        "INSERT INTO things (title) VALUES ('forged with the retired key')",
    );
    assert!(
        matches!(&write, Err(error) if error.code == NO_IDENTITY),
        "expected a write with the retired key to fail with {NO_IDENTITY}, got {write:?}"
    );
    sql.batch("ROLLBACK");
}

fn assert_old_key_refused_in_new_write_transaction(db: &OwnDatabase, keys: &Keys) {
    let sql = session_as(db, Some(&db.runtime));
    assert_old_key_refused_in_new_write_transaction_on(&sql, keys);
}

fn assert_old_key_refused_in_new_read_only_transaction_on(sql: &Sql, keys: &Keys) {
    sql.batch("BEGIN TRANSACTION READ ONLY");
    let read_only = sql.value("SELECT current_setting('transaction_read_only')");
    assert_eq!(
        read_only.as_deref(),
        Some("on"),
        "the harness's own check: expected a read-only transaction"
    );
    let set = attempt(sql, &forged_old_key_ctx_sql(keys));
    assert!(
        set.is_ok(),
        "expected setting a forged vm.ctx under the retired key to succeed, got {set:?}"
    );
    let identity = identity_now(sql);
    assert!(
        matches!(&identity, Err(error) if error.code == NO_IDENTITY),
        "expected the retired key in a new read-only transaction to fail with {NO_IDENTITY}, got {identity:?}"
    );
    sql.batch("ROLLBACK");
}

fn assert_old_key_refused_in_new_read_only_transaction(db: &OwnDatabase, keys: &Keys) {
    let sql = session_as(db, Some(&db.runtime));
    assert_old_key_refused_in_new_read_only_transaction_on(&sql, keys);
}

fn retired_history_via(sql: &Sql) -> Vec<(String, String)> {
    sql.batch(
        "SELECT retired_before_xid::text, retired_at::text
           FROM vm.key_history ORDER BY retired_before_xid",
    )
    .into_iter()
    .map(|row| {
        let text = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
        (text(0), text(1))
    })
    .collect()
}

fn retired_history(db: &OwnDatabase) -> Vec<(String, String)> {
    retired_history_via(&db.superuser())
}

fn direct_rotate_pending_audits_on(sql: &Sql, by: &str, count: usize) {
    for index in 0..count {
        let expected = i64::try_from(index).unwrap() + 2;
        let generation = sql
            .value(&format!(
                "SELECT generation::text FROM vm.rotate_keys({})",
                literal(by)
            ))
            .unwrap_or_else(|| panic!("expected vm.rotate_keys to answer a generation"))
            .parse::<i64>()
            .unwrap_or_else(|error| panic!("expected a generation, got {error}"));
        assert_eq!(generation, expected, "direct rotation {index}");
    }
}

fn direct_rotate_pending_audits(db: &OwnDatabase, by: &str, count: usize) {
    let sql = db.superuser();
    direct_rotate_pending_audits_on(&sql, by, count);
}

fn logged_statement(entry: &Entry) -> Option<&str> {
    if let Some(sql) = entry.text.strip_prefix("LOG:  statement: ") {
        return Some(sql);
    }
    let rest = entry.text.strip_prefix("LOG:  execute ")?;
    let (_, sql) = rest.split_once(": ")?;
    Some(sql)
}

fn normalized_sql(sql: &str) -> String {
    sql.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase()
}

fn is_rotation_audit_batch(sql: &str) -> bool {
    let normalized = normalized_sql(sql);
    normalized.contains("vm.key_rotations")
        && normalized.contains("not emitted")
        && normalized.contains("limit")
}

fn is_drop_database_of(entry: &Entry, database: &str) -> bool {
    let Some(sql) = logged_statement(entry) else {
        return false;
    };
    let normalized = normalized_sql(sql);
    normalized.contains("drop database") && normalized.contains(&database.to_ascii_lowercase())
}

fn record_generations(records: &[Value]) -> Vec<i64> {
    records
        .iter()
        .map(|record| {
            record["generation"]
                .as_i64()
                .unwrap_or_else(|| panic!("expected a generation in {record}"))
        })
        .collect()
}

fn audit_rows_of(db: &OwnDatabase) -> Vec<(i64, String, bool)> {
    db.rows(
        "SELECT generation::text, by_user, emitted::text
           FROM vm.key_rotations ORDER BY vm.key_rotations.generation",
    )
    .into_iter()
    .map(|row| {
        let text = |i: usize| row.get(i).cloned().flatten().unwrap_or_default();
        let generation = text(0)
            .parse::<i64>()
            .unwrap_or_else(|error| panic!("expected an integer generation: {error}"));
        (generation, text(1), text(2) == "true")
    })
    .collect()
}

fn pending_audit_generations(db: &OwnDatabase) -> Vec<i64> {
    audit_rows_of(db)
        .into_iter()
        .filter(|(_, _, emitted)| !*emitted)
        .map(|(generation, _, _)| generation)
        .collect()
}

fn fixture_audit_mark_attempts(db: &OwnDatabase) -> i64 {
    db.superuser()
        .value(
            "SELECT CASE WHEN is_called THEN last_value::text ELSE '0' END
               FROM public.fixture_audit_mark_attempts",
        )
        .unwrap_or_else(|| panic!("expected the fixture's audit-mark attempt sequence to answer"))
        .parse::<i64>()
        .unwrap_or_else(|error| panic!("expected an integer audit-mark attempt count: {error}"))
}

fn assert_no_harness_own_database_sessions(db: &OwnDatabase, context: &str) {
    let sessions = db.instance().value(&format!(
        "SELECT count(*)::text FROM pg_stat_activity
          WHERE datname = {} AND usename = current_user",
        literal(&db.name)
    ));
    assert_eq!(
        sessions.as_deref(),
        Some("0"),
        "{context}: the test must hold no own-database session during reservation checks"
    );
}

fn in_open_write_transaction(
    t: &Txs,
    before: &str,
    after: &str,
    sleep_ms: u64,
    during: impl FnOnce(&Txs) -> Vec<Value>,
) -> (Response, Vec<Value>, Vec<Value>) {
    let steps = [
        begin(Target::Own("user"), "write", "t"),
        execute_in("t", &insert_marker(Target::Own("user"), before)),
        sleep(sleep_ms),
        execute_in("t", &insert_marker(Target::Own("user"), after)),
        commit("t"),
    ];
    std::thread::scope(|scope| {
        let handle = scope.spawn(|| t.run(&alice(), APP, &steps));
        let platform = blackbox::history::platform_sql(&t.own);
        let own_sql = t.own.superuser();
        let idle = format!(
            "SELECT count(*)::text FROM pg_stat_activity
              WHERE datname = {} AND usename = {} AND state = 'idle in transaction'",
            literal(&t.own.name),
            literal(&t.own.runtime)
        );
        let (logged, open) = blackbox::wait::poll_until(
            Duration::from_secs(10),
            Duration::from_millis(50),
            || {
                (
                    platform
                        .value(
                            "SELECT count(*)::text FROM operation_log
                              WHERE application = 'board' AND operation = 'execute'
                                AND outcome = 'allowed'",
                        )
                        .unwrap_or_default(),
                    own_sql.value(&idle).unwrap_or_default(),
                )
            },
            |(logged, open)| logged == "1" && open == "1",
        );
        assert_eq!(
            (logged.as_str(), open.as_str()),
            ("1", "1"),
            "expected the first write complete and the transaction open before rotation"
        );
        let extra = during(t);
        let still_open = own_sql.value(&idle).unwrap_or_default();
        assert_eq!(
            still_open, "1",
            "the rotation work must finish while the transaction is still open"
        );
        let (response, answers) = handle
            .join()
            .unwrap_or_else(|_| panic!("the transaction request thread failed"));
        (response, answers, extra)
    })
}

fn rotation_in_open_transaction(
    t: &Txs,
    rotations: usize,
    before: &str,
    after: &str,
) -> (Response, Vec<Value>, Vec<Value>) {
    in_open_write_transaction(t, before, after, 1500, |t| {
        let mut rotated = Vec::new();
        for _ in 0..rotations {
            let answer = rotate_as_admin(t.vm(), APP, None);
            assert_eq!(
                answer.status,
                200,
                "expected rotation to succeed: {}",
                answer.describe()
            );
            rotated.push(answer.json());
        }
        rotated
    })
}

fn assert_transaction_committed_with_sleep(
    t: &Txs,
    response: &Response,
    answers: &[Value],
    markers: [&str; 2],
    slept_ms: u64,
) {
    assert_eq!(answers.len(), 5, "{answers:?}");
    for index in [0, 1, 3, 4] {
        assert!(
            answers[index]["ok"].is_object(),
            "expected step {index} to run, got {}",
            answers[index]
        );
    }
    assert_eq!(answers[2]["slept"], json!(slept_ms), "{}", answers[2]);
    assert!(
        answers.iter().all(|answer| answer.get("error").is_none()),
        "no step of the transaction may fail: {answers:?}"
    );
    let entries = t.entries_of(response);
    assert_eq!(
        entries.len(),
        4,
        "expected begin, two executes and commit in the Operation log, got {entries:?}"
    );
    assert_eq!(
        entries
            .iter()
            .map(|entry| entry["operation"].as_str().unwrap_or_default())
            .collect::<Vec<_>>(),
        vec!["begin", "execute", "execute", "commit"]
    );
    assert!(
        entries.iter().all(|entry| entry["outcome"] == "allowed"),
        "expected every transaction step allowed, got {entries:?}"
    );
    let rows = history(&t.own);
    assert_eq!(rows.len(), 2, "expected two recorded inserts, got {rows:?}");
    for marker in markers {
        let found: Vec<&Value> = rows
            .iter()
            .filter(|row| row["new"]["title"] == marker)
            .collect();
        assert_eq!(
            found.len(),
            1,
            "expected one history row for {marker}: {rows:?}"
        );
        assert_eq!(found[0]["kind"], "insert", "{}", found[0]);
        assert_eq!(found[0]["table_name"], "things", "{}", found[0]);
        assert_eq!(found[0]["user_id"], alice().id, "{}", found[0]);
        assert_eq!(found[0]["actor"], "user", "{}", found[0]);
        assert_eq!(found[0]["application"], APP, "{}", found[0]);
        assert_eq!(
            found[0]["request"],
            json!(response.request_id()),
            "{}",
            found[0]
        );
    }
    assert_eq!(
        t.own.column("SELECT count(*)::text FROM things"),
        vec!["2".to_owned()],
        "expected both rows in things"
    );
}

fn assert_transaction_committed(
    t: &Txs,
    response: &Response,
    answers: &[Value],
    markers: [&str; 2],
) {
    assert_transaction_committed_with_sleep(t, response, answers, markers, 1500);
}

fn in_open_read_transaction(
    t: &Txs,
    sleep_ms: u64,
    during: impl FnOnce(&Txs) -> Vec<Value>,
) -> (Response, Vec<Value>, Vec<Value>) {
    let steps = [
        begin(Target::Own("user"), "read", "r"),
        sleep(sleep_ms),
        query_in("r", "SELECT user_id FROM vm.identity()"),
        commit("r"),
    ];
    std::thread::scope(|scope| {
        let handle = scope.spawn(|| t.run(&alice(), APP, &steps));
        let platform = blackbox::history::platform_sql(&t.own);
        let own_sql = t.own.superuser();
        let idle = format!(
            "SELECT count(*)::text FROM pg_stat_activity
              WHERE datname = {} AND usename = {} AND state = 'idle in transaction'",
            literal(&t.own.name),
            literal(&t.own.runtime)
        );
        let (logged, open) = blackbox::wait::poll_until(
            Duration::from_secs(10),
            Duration::from_millis(50),
            || {
                (
                    platform
                        .value(
                            "SELECT count(*)::text FROM operation_log
                              WHERE application = 'board' AND operation = 'begin'
                                AND outcome = 'allowed'",
                        )
                        .unwrap_or_default(),
                    own_sql.value(&idle).unwrap_or_default(),
                )
            },
            |(logged, open)| logged == "1" && open == "1",
        );
        assert_eq!(
            (logged.as_str(), open.as_str()),
            ("1", "1"),
            "expected the read-only transaction open before rotation"
        );
        let extra = during(t);
        let still_open = own_sql.value(&idle).unwrap_or_default();
        assert_eq!(
            still_open, "1",
            "the rotation work must finish while the read-only transaction is still open"
        );
        let (response, answers) = handle
            .join()
            .unwrap_or_else(|_| panic!("the transaction request thread failed"));
        (response, answers, extra)
    })
}

fn assert_read_transaction_verified_alice_after(
    response: &Response,
    answers: &[Value],
    slept_ms: u64,
) {
    assert_eq!(response.status, 200, "{}", response.describe());
    assert_eq!(answers.len(), 4, "{answers:?}");
    assert!(
        answers.iter().all(|answer| answer.get("error").is_none()),
        "no step of the read-only transaction may fail: {answers:?}"
    );
    assert_eq!(answers[1]["slept"], json!(slept_ms), "{}", answers[1]);
    assert_eq!(
        answers[2]["ok"]["rows"],
        json!([["alice"]]),
        "expected the old read-only transaction to verify its identity: {}",
        answers[2]
    );
    assert_eq!(answers[3]["ok"], json!({}), "{}", answers[3]);
}

fn assert_read_transaction_verified_alice(response: &Response, answers: &[Value]) {
    assert_read_transaction_verified_alice_after(response, answers, 6000);
}

fn refuse_own_database_connections(db: &OwnDatabase) {
    let instance = db.instance();
    instance.batch(&format!(
        "ALTER DATABASE {} WITH ALLOW_CONNECTIONS false",
        ident(&db.name)
    ));
    blackbox::wait::poll_until(
        Duration::from_secs(10),
        Duration::from_millis(100),
        || -> i64 {
            instance
                .value(&format!(
                    "SELECT count(pg_terminate_backend(pid))::text FROM pg_stat_activity WHERE datname = {} AND pid <> pg_backend_pid()",
                    literal(&db.name)
                ))
                .and_then(|value| value.parse().ok())
                .unwrap_or(0)
        },
        |left| *left == 0,
    );
}

fn restore_own_database_connections(db: &OwnDatabase) {
    db.instance().batch(&format!(
        "ALTER DATABASE {} WITH ALLOW_CONNECTIONS true",
        ident(&db.name)
    ));
}

#[test]
fn rotation_is_administrators_only_and_refusals_follow_the_api_order() {
    let own = Own::start();
    own.create("empty");
    let db = own.install(APP, &history_standard());
    let alice = alice();
    let admin = administrator();
    let path = format!("/v1/applications/{APP}/history-keys/rotate");
    let missing = "/v1/applications/missing/history-keys/rotate";
    let no_db = "/v1/applications/empty/history-keys/rotate";
    let initial = read_keys(&db);
    assert_eq!(
        initial.generation, 1,
        "a new own database starts at generation 1"
    );

    let anonymous = own.vm.api_request(&path).method("POST").send();
    assert_eq!(anonymous.status, 401, "{}", anonymous.describe());
    let mut texts = vec![anonymous.text()];

    let alice_api = own.vm.api_as(&alice);
    let forbidden = [
        (
            alice_api.request(missing).method("POST").send(),
            "non-admin on an unknown Application",
        ),
        (
            alice_api.request(&path).method("POST").send(),
            "non-admin with an empty body",
        ),
        (
            alice_api.post_raw(&path, "not json"),
            "non-admin with a malformed body",
        ),
        (
            alice_api.request(&path).method("GET").send(),
            "non-admin with a wrong method",
        ),
        (
            alice_api.request(no_db).method("POST").send(),
            "non-admin on an Application without an own database",
        ),
    ];
    for (response, _context) in forbidden {
        assert_api_error(&response, 403, "not-an-administrator");
        texts.push(response.text());
    }

    let unknown = rotate_as_admin(&own.vm, "missing", None);
    assert_api_error(&unknown, 404, "not-found");
    texts.push(unknown.text());
    let without_database = rotate_as_admin(&own.vm, "empty", None);
    assert_api_error(&without_database, 404, "not-found");
    texts.push(without_database.text());

    let wrong_method = own.vm.api_as(&admin).request(&path).method("GET").send();
    assert_api_error(&wrong_method, 405, "method-not-allowed");
    let allow: Vec<String> = wrong_method
        .header("allow")
        .unwrap_or_default()
        .split(',')
        .map(|method| method.trim().to_ascii_uppercase())
        .filter(|method| !method.is_empty())
        .collect();
    assert_eq!(
        allow,
        vec!["POST".to_owned()],
        "{}",
        wrong_method.describe()
    );
    texts.push(wrong_method.text());

    for body in [r#"[]"#, r#"{"x":1}"#, r#""text""#, "1", "null", "not json"] {
        let bad = rotate_as_admin(&own.vm, APP, Some(body));
        assert_api_error(&bad, 400, "malformed");
        texts.push(bad.text());
    }

    let after_refusals = read_keys(&db);
    assert_eq!(after_refusals.generation, initial.generation);
    assert_eq!(after_refusals.k1, initial.k1);
    assert_eq!(after_refusals.k2, initial.k2);
    assert!(
        rotated_records(&own.vm).is_empty(),
        "expected no audit record for refused rotations"
    );
    let refusal_text = texts.join("\n");
    assert_no_key_material(&refusal_text, &initial, "refused rotation answers");
    let raw_log = own
        .vm
        .lines()
        .into_iter()
        .map(|line| line.raw)
        .collect::<Vec<_>>()
        .join("\n");
    assert_no_key_material(
        &raw_log,
        &initial,
        "the program log after refused rotations",
    );

    let whitespace = rotate_as_admin(&own.vm, APP, Some(" \n\t "));
    whitespace.expect_status(200);
    assert_eq!(
        whitespace.json(),
        json!({"application": APP, "generation": 2})
    );
    let records = rotated_records(&own.vm);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["application"], APP);
    assert_eq!(records[0]["by"], admin.id);
    assert_eq!(records[0]["generation"], 2);
}

#[test]
fn rotation_returns_generations_changes_keys_and_preserves_rows_and_history() {
    let own = Own::start();
    let db = own.install(APP, &history_standard());
    let alice = alice();
    let admin = administrator();
    let (_, seeded) = own.one(
        &alice,
        APP,
        &own_execute(
            "user",
            "INSERT INTO things (id, title, size) VALUES (1001, 'before rotation', 1)",
        ),
    );
    assert_ok(&seeded, "seeding a row before rotation");
    let old_ctx = current_ctx(&own, "user");
    let before_rows = table_rows(&db, "things");
    let before_history = history(&db);
    let before_captures = capture_triggers(&db);
    let before_database = db.fingerprint();
    let initial = read_keys(&db);
    assert_eq!(initial.generation, 1, "generation starts at 1");

    let first = rotate_as_admin(&own.vm, APP, None);
    first.expect_status(200);
    let first_text = first.text();
    assert_eq!(first.json(), json!({"application": APP, "generation": 2}));
    let after_first = read_keys(&db);
    assert_eq!(after_first.generation, 2);
    assert_ne!(after_first.k1, initial.k1, "k1 must change");
    assert_ne!(after_first.k2, initial.k2, "k2 must change");
    assert_no_key_material(&first_text, &initial, "first rotation answer");
    assert_no_key_material(&first_text, &after_first, "first rotation answer");
    let records = rotated_records(&own.vm);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["application"], APP);
    assert_eq!(records[0]["by"], admin.id);
    assert_eq!(records[0]["generation"], 2);
    assert_eq!(table_rows(&db, "things"), before_rows);
    assert_eq!(history(&db), before_history);
    assert_eq!(capture_triggers(&db), before_captures);
    assert_eq!(db.fingerprint(), before_database);

    let (_, written) = own.one(
        &alice,
        APP,
        &own_execute("user", "UPDATE things SET size = 2 WHERE id = 1001"),
    );
    assert_ok(&written, "a write after rotation");
    let after_write = history(&db);
    assert_eq!(after_write.len(), before_history.len() + 1);
    assert_eq!(&after_write[..before_history.len()], &before_history[..]);
    assert_eq!(after_write.last().unwrap()["changed"], json!(["size"]));
    assert_old_ctx_refused(&db, &old_ctx);

    let rows_after_write = table_rows(&db, "things");
    let history_after_write = history(&db);
    let captures_after_write = capture_triggers(&db);
    let database_after_write = db.fingerprint();
    let second = rotate_as_admin(&own.vm, APP, Some("{}"));
    second.expect_status(200);
    let second_text = second.text();
    assert_eq!(second.json(), json!({"application": APP, "generation": 3}));
    let after_second = read_keys(&db);
    assert_eq!(after_second.generation, 3);
    assert_ne!(after_second.k1, after_first.k1, "k1 must change again");
    assert_ne!(after_second.k2, after_first.k2, "k2 must change again");
    let records = rotated_records(&own.vm);
    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(records[1]["application"], APP);
    assert_eq!(records[1]["by"], admin.id);
    assert_eq!(records[1]["generation"], 3);
    assert_eq!(table_rows(&db, "things"), rows_after_write);
    assert_eq!(history(&db), history_after_write);
    assert_eq!(capture_triggers(&db), captures_after_write);
    assert_eq!(db.fingerprint(), database_after_write);
    assert_old_ctx_refused(&db, &old_ctx);

    let raw_log = own
        .vm
        .lines()
        .into_iter()
        .map(|line| line.raw)
        .collect::<Vec<_>>()
        .join("\n");
    for (label, keys) in [
        ("initial", &initial),
        ("first rotation", &after_first),
        ("second rotation", &after_second),
    ] {
        assert_no_key_material(&raw_log, keys, &format!("the program log ({label})"));
        assert_no_key_material(&first_text, keys, &format!("first answer ({label})"));
        assert_no_key_material(&second_text, keys, &format!("second answer ({label})"));
    }
}

#[test]
fn an_in_flight_transaction_commits_across_one_rotation() {
    let t = Txs::start();
    let alice = alice();
    let (_, context) = t.run(
        &alice,
        APP,
        &[step(
            "query",
            json!({ "own": true, "as": "user", "sql": "SELECT current_setting('vm.ctx') AS ctx" }),
        )],
    );
    let old_ctx = context[0]["ok"]["rows"][0][0]
        .as_str()
        .unwrap_or_else(|| panic!("expected old vm.ctx, got {}", context[0]))
        .to_owned();
    let (response, answers, rotations) =
        rotation_in_open_transaction(&t, 1, "before-one-rotation", "after-one-rotation");
    assert_eq!(
        rotations,
        vec![json!({"application": APP, "generation": 2})]
    );
    assert_transaction_committed(
        &t,
        &response,
        &answers,
        ["before-one-rotation", "after-one-rotation"],
    );
    assert_eq!(read_keys(&t.own).generation, 2);
    assert_old_ctx_refused(&t.own, &old_ctx);
}

#[test]
fn an_in_flight_transaction_survives_two_rotations_and_new_work_uses_the_latest_key() {
    let t = Txs::start();
    let alice = alice();
    let (_, context) = t.run(
        &alice,
        APP,
        &[step(
            "query",
            json!({ "own": true, "as": "user", "sql": "SELECT current_setting('vm.ctx') AS ctx" }),
        )],
    );
    let old_ctx = context[0]["ok"]["rows"][0][0]
        .as_str()
        .unwrap_or_else(|| panic!("expected old vm.ctx, got {}", context[0]))
        .to_owned();
    let (response, answers, rotations) =
        rotation_in_open_transaction(&t, 2, "before-two-rotations", "after-two-rotations");
    assert_eq!(
        rotations,
        vec![
            json!({"application": APP, "generation": 2}),
            json!({"application": APP, "generation": 3}),
        ]
    );
    assert_transaction_committed(
        &t,
        &response,
        &answers,
        ["before-two-rotations", "after-two-rotations"],
    );
    assert_eq!(read_keys(&t.own).generation, 3);
    assert_old_ctx_refused(&t.own, &old_ctx);

    let new_work = step(
        "execute",
        json!({
            "own": true,
            "as": "user",
            "sql": "INSERT INTO things (title) VALUES ('after-two-rotations-new-transaction')",
        }),
    );
    let (_, written) = t.run(&alice, APP, &[new_work]);
    assert!(
        written[0]["ok"].is_object(),
        "expected new work after two rotations to succeed, got {}",
        written[0]
    );
    let rows = history(&t.own);
    assert_eq!(rows.len(), 3, "{rows:?}");
    let newest = rows.last().unwrap();
    assert_eq!(
        newest["new"]["title"],
        "after-two-rotations-new-transaction"
    );
}

#[test]
fn rotation_survives_a_restart_preserving_generation_keys_rows_and_history() {
    let own = Own::start();
    let db = own.install(APP, &history_standard());
    let alice = alice();
    let (_, seeded) = own.one(
        &alice,
        APP,
        &own_execute(
            "user",
            "INSERT INTO things (id, title, size) VALUES (2001, 'before restart', 1)",
        ),
    );
    assert_ok(&seeded, "seeding a row before rotation");
    let old_ctx = current_ctx(&own, "user");
    let rotated = rotate_as_admin(&own.vm, APP, None);
    rotated.expect_status(200);
    assert_eq!(rotated.json(), json!({"application": APP, "generation": 2}));
    let keys = read_keys(&db);
    assert_eq!(keys.generation, 2);
    let (_, written) = own.one(
        &alice,
        APP,
        &own_execute("user", "UPDATE things SET size = 2 WHERE id = 2001"),
    );
    assert_ok(&written, "a write before the restart");
    let rows_before = table_rows(&db, "things");
    let history_before = history(&db);
    assert_eq!(history_before.len(), 2, "{history_before:?}");

    let stopped = stop(own);
    let restarted = stopped.start();
    let after_restart = read_keys(&db);
    assert_eq!(after_restart.generation, 2);
    assert_eq!(after_restart.k1, keys.k1);
    assert_eq!(after_restart.k2, keys.k2);
    assert_eq!(table_rows(&db, "things"), rows_before);
    assert_eq!(history(&db), history_before);
    assert_old_ctx_refused(&db, &old_ctx);

    let (_, written) = restarted.one(
        &alice,
        APP,
        &own_execute("user", "UPDATE things SET size = 3 WHERE id = 2001"),
    );
    assert_ok(&written, "a write after the restart");
    let after_write = history(&db);
    assert_eq!(after_write.len(), history_before.len() + 1);
    assert_eq!(&after_write[..history_before.len()], &history_before[..]);

    let next = rotate_as_admin(&restarted.vm, APP, Some("{}"));
    next.expect_status(200);
    assert_eq!(next.json(), json!({"application": APP, "generation": 3}));
    let after_next = read_keys(&db);
    assert_eq!(after_next.generation, 3);
    assert_ne!(after_next.k1, keys.k1);
    assert_ne!(after_next.k2, keys.k2);
    assert_old_ctx_refused(&db, &old_ctx);
}

#[test]
fn rotation_when_the_own_database_refuses_connections_is_503_unavailable_and_not_logged() {
    let own = Own::start();
    let db = own.install(APP, &history_standard());
    let initial = read_keys(&db);
    let instance = db.instance();
    instance.batch(&format!(
        "ALTER DATABASE {} WITH ALLOW_CONNECTIONS false",
        ident(&db.name)
    ));
    blackbox::wait::poll_until(
        Duration::from_secs(10),
        Duration::from_millis(100),
        || -> i64 {
            instance
                .value(&format!(
                    "SELECT count(pg_terminate_backend(pid))::text FROM pg_stat_activity WHERE datname = {} AND pid <> pg_backend_pid()",
                    literal(&db.name)
                ))
                .and_then(|value| value.parse().ok())
                .unwrap_or(0)
        },
        |left| *left == 0,
    );
    let answer = rotate_as_admin(&own.vm, APP, None);
    instance.batch(&format!(
        "ALTER DATABASE {} WITH ALLOW_CONNECTIONS true",
        ident(&db.name)
    ));
    assert_api_error(&answer, 503, "unavailable");
    let after = read_keys(&db);
    assert_eq!(after.generation, initial.generation);
    assert_eq!(after.k1, initial.k1);
    assert_eq!(after.k2, initial.k2);
    assert!(
        rotated_records(&own.vm).is_empty(),
        "expected no audit record for an unavailable rotation"
    );
}

#[test]
fn retirement_is_ordered_by_transaction_id_not_by_clock() {
    let t = Txs::start();
    let alice = alice();
    let (_, context) = t.run(
        &alice,
        APP,
        &[step(
            "query",
            json!({ "own": true, "as": "user", "sql": "SELECT current_setting('vm.ctx') AS ctx" }),
        )],
    );
    let old_ctx = context[0]["ok"]["rows"][0][0]
        .as_str()
        .unwrap_or_else(|| panic!("expected old vm.ctx, got {}", context[0]))
        .to_owned();
    let initial = read_keys(&t.own);
    assert_eq!(initial.generation, 1, "generation starts at 1");
    let (response, answers, _) = in_open_write_transaction(
        &t,
        "before-xid-retirement",
        "after-xid-retirement",
        6000,
        |t| {
            let rotated = rotate_as_admin(t.vm(), APP, None);
            rotated.expect_status(200);
            assert_eq!(rotated.json(), json!({"application": APP, "generation": 2}));
            let after_rotation = read_keys(&t.own);
            assert_eq!(after_rotation.generation, 2);
            assert_ne!(after_rotation.k1, initial.k1);
            assert_ne!(after_rotation.k2, initial.k2);
            let retired = retired_history(&t.own);
            assert_eq!(retired.len(), 1, "expected one retired pair: {retired:?}");
            assert!(
                !retired[0].0.is_empty(),
                "expected a recorded retired_before_xid: {retired:?}"
            );
            assert!(
                !retired[0].1.is_empty(),
                "expected a recorded retired_at: {retired:?}"
            );
            t.own.rows(
                "UPDATE vm.key_history
                    SET retired_at = '2999-01-01T00:00:00+00'::timestamptz",
            );
            t.own.rows(
                "UPDATE vm.key_rotations
                    SET rotated_at = '2999-01-01T00:00:00+00'::timestamptz",
            );
            assert_old_key_refused_in_new_write_transaction(&t.own, &initial);
            t.own.rows(
                "UPDATE vm.key_history
                    SET retired_at = '1999-01-01T00:00:00+00'::timestamptz",
            );
            t.own.rows(
                "UPDATE vm.key_rotations
                    SET rotated_at = '1999-01-01T00:00:00+00'::timestamptz",
            );
            assert_old_key_refused_in_new_write_transaction(&t.own, &initial);
            Vec::new()
        },
    );
    assert_transaction_committed_with_sleep(
        &t,
        &response,
        &answers,
        ["before-xid-retirement", "after-xid-retirement"],
        6000,
    );
    assert_eq!(
        read_keys(&t.own).generation,
        2,
        "the open transaction's commit must leave the rotation in place"
    );
    assert_old_ctx_refused(&t.own, &old_ctx);
}

#[test]
fn sequential_rotations_keep_retired_pairs_bounded_to_eight() {
    let own = Own::start();
    let db = own.install(APP, &history_standard());
    let admin = administrator();
    let mut previous = read_keys(&db);
    assert_eq!(previous.generation, 1, "generation starts at 1");
    for generation in 2_i64..=12 {
        let answer = rotate_as_admin(&own.vm, APP, None);
        assert_eq!(answer.status, 200, "{}", answer.describe());
        assert_eq!(
            answer.json(),
            json!({"application": APP, "generation": generation})
        );
        let current = read_keys(&db);
        assert_eq!(current.generation, generation);
        assert_ne!(current.k1, previous.k1, "k1 must change at {generation}");
        assert_ne!(current.k2, previous.k2, "k2 must change at {generation}");
        let retired = retired_history(&db);
        assert!(
            retired.len() <= 8,
            "expected at most 8 retired pairs, got {}: {retired:?}",
            retired.len()
        );
        let records = rotated_records(&own.vm);
        assert_eq!(
            records.len(),
            usize::try_from(generation - 1).unwrap(),
            "{records:?}"
        );
        let last = records.last().unwrap();
        assert_eq!(last["application"], APP);
        assert_eq!(last["by"], admin.id);
        assert_eq!(last["generation"], generation);
        previous = current;
    }
    assert!(
        retired_history(&db).len() <= 8,
        "expected at most 8 retired pairs after sequential rotations"
    );
}

#[test]
fn a_ninth_rotation_with_a_write_transaction_needing_eight_retired_pairs_is_503_and_changes_nothing()
 {
    let t = Txs::start();
    let alice = alice();
    let (_, context) = t.run(
        &alice,
        APP,
        &[step(
            "query",
            json!({ "own": true, "as": "user", "sql": "SELECT current_setting('vm.ctx') AS ctx" }),
        )],
    );
    let old_ctx = context[0]["ok"]["rows"][0][0]
        .as_str()
        .unwrap_or_else(|| panic!("expected old vm.ctx, got {}", context[0]))
        .to_owned();
    let (response, answers, _) =
        in_open_write_transaction(&t, "before-bound", "after-bound", 6000, |t| {
            let mut previous = read_keys(&t.own);
            assert_eq!(previous.generation, 1);
            for generation in 2_i64..=9 {
                let answer = rotate_as_admin(t.vm(), APP, None);
                assert_eq!(answer.status, 200, "{}", answer.describe());
                assert_eq!(
                    answer.json(),
                    json!({"application": APP, "generation": generation})
                );
                let current = read_keys(&t.own);
                assert_eq!(current.generation, generation);
                assert_ne!(current.k1, previous.k1);
                assert_ne!(current.k2, previous.k2);
                assert!(
                    retired_history(&t.own).len() <= 8,
                    "expected at most 8 retired pairs at generation {generation}"
                );
                previous = current;
            }
            assert_eq!(read_keys(&t.own).generation, 9);
            assert_eq!(
                retired_history(&t.own).len(),
                8,
                "all eight retired pairs are still needed by the open transaction"
            );
            assert_eq!(rotated_records(t.vm()).len(), 8);
            let audits_before = t.own.column("SELECT count(*)::text FROM vm.key_rotations");
            assert_eq!(audits_before, vec!["8".to_owned()]);
            let refused = rotate_as_admin(t.vm(), APP, None);
            assert_api_error(&refused, 503, "unavailable");
            let at_bound = previous;
            let unchanged = read_keys(&t.own);
            assert_eq!(unchanged.generation, at_bound.generation);
            assert_eq!(unchanged.k1, at_bound.k1);
            assert_eq!(unchanged.k2, at_bound.k2);
            assert_eq!(retired_history(&t.own).len(), 8);
            assert_eq!(rotated_records(t.vm()).len(), 8);
            assert_eq!(
                t.own.column("SELECT count(*)::text FROM vm.key_rotations"),
                audits_before
            );
            assert_no_key_material(
                &refused.text(),
                &unchanged,
                "the refused ninth rotation's answer",
            );
            Vec::new()
        });
    assert_transaction_committed_with_sleep(
        &t,
        &response,
        &answers,
        ["before-bound", "after-bound"],
        6000,
    );
    assert_eq!(
        read_keys(&t.own).generation,
        9,
        "the committed transaction must leave generation 9"
    );
    let before_next = read_keys(&t.own);
    let next = rotate_as_admin(t.vm(), APP, None);
    next.expect_status(200);
    assert_eq!(next.json(), json!({"application": APP, "generation": 10}));
    let after_next = read_keys(&t.own);
    assert_eq!(after_next.generation, 10);
    assert_ne!(after_next.k1, before_next.k1);
    assert_ne!(after_next.k2, before_next.k2);
    let retired_after = retired_history(&t.own);
    assert!(
        retired_after.len() < 8,
        "expected pruning to free retired pairs after the transaction ended, got {}: {retired_after:?}",
        retired_after.len()
    );
    assert!(retired_after.len() <= 8);
    let records = rotated_records(t.vm());
    assert_eq!(records.len(), 9, "{records:?}");
    let last = records.last().unwrap();
    assert_eq!(last["application"], APP);
    assert_eq!(last["by"], administrator().id);
    assert_eq!(last["generation"], 10);
    assert_eq!(
        t.own.column("SELECT count(*)::text FROM vm.key_rotations"),
        vec!["9".to_owned()]
    );
    assert_old_ctx_refused(&t.own, &old_ctx);
}

#[test]
fn a_ninth_rotation_with_a_read_only_transaction_is_503_then_restart_prunes_and_next_rotation_succeeds()
 {
    let t = Txs::start();
    let alice = alice();
    let (_, context) = t.run(
        &alice,
        APP,
        &[step(
            "query",
            json!({ "own": true, "as": "user", "sql": "SELECT current_setting('vm.ctx') AS ctx" }),
        )],
    );
    let old_ctx = context[0]["ok"]["rows"][0][0]
        .as_str()
        .unwrap_or_else(|| panic!("expected old vm.ctx, got {}", context[0]))
        .to_owned();
    let (response, answers, _) = in_open_read_transaction(&t, 6000, |t| {
        let mut previous = read_keys(&t.own);
        assert_eq!(previous.generation, 1);
        for generation in 2_i64..=9 {
            let answer = rotate_as_admin(t.vm(), APP, None);
            assert_eq!(answer.status, 200, "{}", answer.describe());
            assert_eq!(
                answer.json(),
                json!({"application": APP, "generation": generation})
            );
            let current = read_keys(&t.own);
            assert_eq!(current.generation, generation);
            assert_ne!(current.k1, previous.k1);
            assert_ne!(current.k2, previous.k2);
            assert!(
                retired_history(&t.own).len() <= 8,
                "expected at most 8 retired pairs at generation {generation}"
            );
            previous = current;
        }
        assert_eq!(read_keys(&t.own).generation, 9);
        assert_eq!(
            retired_history(&t.own).len(),
            8,
            "the open read-only transaction keeps all eight retired pairs retained"
        );
        assert_eq!(rotated_records(t.vm()).len(), 8);
        let audits_before = t.own.column("SELECT count(*)::text FROM vm.key_rotations");
        assert_eq!(audits_before, vec!["8".to_owned()]);
        let refused = rotate_as_admin(t.vm(), APP, None);
        assert_api_error(&refused, 503, "unavailable");
        let at_bound = previous;
        let unchanged = read_keys(&t.own);
        assert_eq!(unchanged.generation, at_bound.generation);
        assert_eq!(unchanged.k1, at_bound.k1);
        assert_eq!(unchanged.k2, at_bound.k2);
        assert_eq!(retired_history(&t.own).len(), 8);
        assert_eq!(rotated_records(t.vm()).len(), 8);
        assert_eq!(
            t.own.column("SELECT count(*)::text FROM vm.key_rotations"),
            audits_before
        );
        Vec::new()
    });
    assert_read_transaction_verified_alice(&response, &answers);
    let before_restart_retired = retired_history(&t.own).len();
    assert!(
        before_restart_retired > 0,
        "expected retired pairs retained before the restart"
    );
    assert!(before_restart_retired <= 8);
    let Txs { scenario, own: db } = t;
    let Scenario { vm, .. } = scenario;
    let stopped = stop(Own { vm });
    let restarted = stopped.start();
    let after_restart = read_keys(&db);
    assert_eq!(after_restart.generation, 9);
    let after_restart_retired = retired_history(&db).len();
    assert!(
        after_restart_retired < before_restart_retired,
        "expected start to prune retired pairs without a rotation: {before_restart_retired} before, {after_restart_retired} after"
    );
    assert!(after_restart_retired <= 8);
    let next = rotate_as_admin(&restarted.vm, APP, None);
    next.expect_status(200);
    assert_eq!(next.json(), json!({"application": APP, "generation": 10}));
    let records = rotated_records(&restarted.vm);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["application"], APP);
    assert_eq!(records[0]["by"], administrator().id);
    assert_eq!(records[0]["generation"], 10);
    assert!(retired_history(&db).len() <= 8);
    assert_old_ctx_refused(&db, &old_ctx);
    let history_before_write = history(&db);
    let written = restarted
        .vm
        .request(APP, "/")
        .as_user(&alice)
        .method("POST")
        .json(&json!({
            "steps": [step(
                "execute",
                json!({
                    "own": true,
                    "as": "user",
                    "sql": "INSERT INTO things (title) VALUES ('after the read-only bound')",
                }),
            )],
        }))
        .timeout(Duration::from_secs(40))
        .send();
    assert_eq!(written.status, 200, "{}", written.describe());
    let body = written.json();
    assert!(
        body["answers"][0]["ok"].is_object(),
        "expected the write after the read-only bound to run, got {body}"
    );
    let after_write = history(&db);
    assert_eq!(
        after_write.len(),
        history_before_write.len() + 1,
        "expected one more history row after the write: {after_write:?}"
    );
    assert_eq!(
        &after_write[..history_before_write.len()],
        &history_before_write[..]
    );
    assert_eq!(
        after_write.last().unwrap()["new"]["title"],
        "after the read-only bound"
    );
}

#[test]
fn a_committed_rotation_whose_answer_is_lost_is_503_reconciled_audited_and_served_without_restart()
{
    let postgres = shared();
    let target = format!("{}:{}", postgres.host(), postgres.port())
        .parse()
        .expect("the shared Postgres's address");
    let proxy = DbProxy::start(target);
    let name = format!("vm_platform_history_key_lost_{}", token());
    let platform = Platform::on_address(postgres, &name, proxy.address());
    let own = Own::start_with(&VmOptions::new().platform(&platform));
    let db = own.install(APP, &history_standard());
    let alice = alice();
    let admin = administrator();
    let (_, seeded) = own.one(
        &alice,
        APP,
        &own_execute(
            "user",
            "INSERT INTO things (id, title, size) VALUES (4001, 'before lost answer', 1)",
        ),
    );
    assert_ok(&seeded, "seeding a row before the lost answer");
    let old_ctx = current_ctx(&own, "user");
    let rows_before = table_rows(&db, "things");
    let history_before = history(&db);
    let initial = read_keys(&db);
    assert_eq!(initial.generation, 1);
    proxy.drop_answer_after_commit("rotate_keys");
    let answer = rotate_as_admin_within(&own.vm, APP, Duration::from_secs(60));
    assert_api_error(&answer, 503, "unavailable");
    let answer_text = answer.text();
    let dropped = blackbox::wait::poll_until(
        Duration::from_secs(10),
        Duration::from_millis(20),
        || proxy.dropped_answers(),
        |dropped| *dropped >= 1,
    );
    assert_eq!(
        dropped, 1,
        "expected the proxy to drop exactly one committed transaction's answer"
    );
    let after = read_keys(&db);
    assert_eq!(
        after.generation, 2,
        "the rotation committed in the own database and must stand"
    );
    assert_ne!(after.k1, initial.k1);
    assert_ne!(after.k2, initial.k2);
    let records = blackbox::wait::poll_until(
        Duration::from_secs(15),
        Duration::from_millis(50),
        || rotated_records(&own.vm),
        |records| !records.is_empty(),
    );
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["application"], APP);
    assert_eq!(records[0]["by"], admin.id);
    assert_eq!(records[0]["generation"], 2);
    let emitted = blackbox::wait::poll_until(
        Duration::from_secs(15),
        Duration::from_millis(50),
        || {
            db.superuser()
                .value("SELECT emitted::text FROM vm.key_rotations WHERE generation = 2")
        },
        |emitted| emitted.as_deref() == Some("true"),
    );
    assert_eq!(
        emitted.as_deref(),
        Some("true"),
        "the reconciled durable audit row must be marked emitted"
    );
    assert_eq!(table_rows(&db, "things"), rows_before);
    assert_eq!(history(&db), history_before);
    assert_no_key_material(&answer_text, &initial, "the lost-answer response");
    assert_no_key_material(&answer_text, &after, "the lost-answer response");
    let raw_log = own
        .vm
        .lines()
        .into_iter()
        .map(|line| line.raw)
        .collect::<Vec<_>>()
        .join("\n");
    assert_no_key_material(&raw_log, &initial, "the program log after reconciliation");
    assert_no_key_material(&raw_log, &after, "the program log after reconciliation");

    let (_, written) = own.one(
        &alice,
        APP,
        &own_execute("user", "UPDATE things SET size = 2 WHERE id = 4001"),
    );
    assert_ok(&written, "a write using the reconciled new key");
    let after_write = history(&db);
    assert_eq!(after_write.len(), history_before.len() + 1);
    assert_eq!(&after_write[..history_before.len()], &history_before[..]);
    assert_old_ctx_refused(&db, &old_ctx);
    assert_old_key_refused_in_new_write_transaction(&db, &initial);
    let next = rotate_as_admin(&own.vm, APP, None);
    next.expect_status(200);
    assert_eq!(next.json(), json!({"application": APP, "generation": 3}));
    assert_eq!(read_keys(&db).generation, 3);
    let records = rotated_records(&own.vm);
    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(records[1]["generation"], 3);
}

#[test]
fn a_committed_rotation_unknown_to_the_program_is_audited_on_start_and_not_logged_again() {
    let own = Own::start();
    let db = own.install(APP, &history_standard());
    let alice = alice();
    let admin = administrator();
    let (_, seeded) = own.one(
        &alice,
        APP,
        &own_execute(
            "user",
            "INSERT INTO things (id, title, size) VALUES (5001, 'before direct rotation', 1)",
        ),
    );
    assert_ok(&seeded, "seeding a row before a direct rotation");
    let old_ctx = current_ctx(&own, "user");
    let rows_before = table_rows(&db, "things");
    let history_before = history(&db);
    let initial = read_keys(&db);
    let rotated_rows = db.rows(&format!(
        "SELECT generation::text, encode(k1, 'hex'), encode(k2, 'hex')
           FROM vm.rotate_keys({})",
        literal(&admin.id)
    ));
    assert_eq!(rotated_rows.len(), 1, "{rotated_rows:?}");
    let rotated_row = &rotated_rows[0];
    let rotated_gen = rotated_row[0]
        .as_deref()
        .and_then(|text| text.parse::<i64>().ok())
        .unwrap_or_else(|| panic!("expected a generation, got {rotated_rows:?}"));
    let rotated_k1 = rotated_row[1].clone().unwrap_or_default();
    let rotated_k2 = rotated_row[2].clone().unwrap_or_default();
    assert_eq!(rotated_gen, 2);
    assert_eq!(from_hex(&rotated_k1).map(|bytes| bytes.len()), Some(32));
    assert_eq!(from_hex(&rotated_k2).map(|bytes| bytes.len()), Some(32));
    let rotated_keys = Keys {
        generation: rotated_gen,
        k1: rotated_k1,
        k2: rotated_k2,
    };
    assert_ne!(rotated_keys.k1, initial.k1);
    assert_ne!(rotated_keys.k2, initial.k2);
    let pending = db.rows(
        "SELECT generation::text, by_user, emitted::text
           FROM vm.key_rotations ORDER BY vm.key_rotations.generation",
    );
    assert_eq!(pending.len(), 1, "{pending:?}");
    assert_eq!(pending[0][0].as_deref(), Some("2"));
    assert_eq!(pending[0][1].as_deref(), Some(admin.id.as_str()));
    assert_eq!(pending[0][2].as_deref(), Some("false"));
    assert!(
        rotated_records(&own.vm).is_empty(),
        "the program cannot know of a rotation it did not make"
    );

    let stopped = stop(own);
    let restarted = stopped.start();
    let records = blackbox::wait::poll_until(
        Duration::from_secs(15),
        Duration::from_millis(50),
        || rotated_records(&restarted.vm),
        |records| !records.is_empty(),
    );
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["application"], APP);
    assert_eq!(records[0]["by"], admin.id);
    assert_eq!(records[0]["generation"], 2);
    assert_eq!(
        db.superuser()
            .value("SELECT emitted::text FROM vm.key_rotations WHERE generation = 2")
            .as_deref(),
        Some("true"),
        "startup reconciliation must mark the audit row emitted"
    );
    let after_start = read_keys(&db);
    assert_eq!(after_start.generation, 2);
    assert_eq!(after_start.k1, rotated_keys.k1);
    assert_eq!(after_start.k2, rotated_keys.k2);
    assert_eq!(table_rows(&db, "things"), rows_before);
    assert_eq!(history(&db), history_before);
    let raw_log = restarted
        .vm
        .lines()
        .into_iter()
        .map(|line| line.raw)
        .collect::<Vec<_>>()
        .join("\n");
    assert_no_key_material(&raw_log, &initial, "the restarted program's log");
    assert_no_key_material(&raw_log, &rotated_keys, "the restarted program's log");

    let (_, written) = restarted.one(
        &alice,
        APP,
        &own_execute("user", "UPDATE things SET size = 2 WHERE id = 5001"),
    );
    assert_ok(&written, "a write after startup reconciliation");
    let after_write = history(&db);
    assert_eq!(after_write.len(), history_before.len() + 1);
    assert_eq!(&after_write[..history_before.len()], &history_before[..]);
    assert_old_ctx_refused(&db, &old_ctx);
    assert_old_key_refused_in_new_write_transaction(&db, &initial);

    let stopped_again = stop(restarted);
    let restarted_again = stopped_again.start();
    assert!(
        rotated_records(&restarted_again.vm).is_empty(),
        "an already emitted rotation must not be logged again"
    );
    let next = rotate_as_admin(&restarted_again.vm, APP, None);
    next.expect_status(200);
    assert_eq!(next.json(), json!({"application": APP, "generation": 3}));
    let records = rotated_records(&restarted_again.vm);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["application"], APP);
    assert_eq!(records[0]["by"], admin.id);
    assert_eq!(records[0]["generation"], 3);
    let after_next = read_keys(&db);
    assert_eq!(after_next.generation, 3);
    assert_ne!(after_next.k1, rotated_keys.k1);
    assert_ne!(after_next.k2, rotated_keys.k2);
    assert_eq!(
        db.superuser()
            .value("SELECT count(*)::text FROM vm.key_rotations"),
        Some("2".to_owned())
    );
}

#[test]
fn concurrent_rotations_of_one_application_apply_in_some_order() {
    let own = Own::start();
    let db = own.install(APP, &history_standard());
    let alice = alice();
    let admin = administrator();
    let (_, seeded) = own.one(
        &alice,
        APP,
        &own_execute(
            "user",
            "INSERT INTO things (id, title, size) VALUES (6001, 'before concurrent rotation', 1)",
        ),
    );
    assert_ok(&seeded, "seeding a row before concurrent rotations");
    let old_ctx = current_ctx(&own, "user");
    let rows_before = table_rows(&db, "things");
    let history_before = history(&db);
    let initial = read_keys(&db);
    let barrier = Barrier::new(2);
    let answers: Vec<Response> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..2)
            .map(|_| {
                let barrier = &barrier;
                let vm = &own.vm;
                scope.spawn(move || {
                    barrier.wait();
                    rotate_as_admin(vm, APP, None)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("a rotation thread failed"))
            .collect()
    });
    let mut generations = Vec::new();
    for answer in &answers {
        assert_eq!(answer.status, 200, "{}", answer.describe());
        let body = answer.json();
        assert_eq!(body["application"], APP);
        generations.push(
            body["generation"]
                .as_i64()
                .unwrap_or_else(|| panic!("expected a generation in {body}")),
        );
    }
    generations.sort_unstable();
    assert_eq!(generations, vec![2, 3]);
    let after = read_keys(&db);
    assert_eq!(after.generation, 3);
    assert_ne!(after.k1, initial.k1);
    assert_ne!(after.k2, initial.k2);
    let retired = retired_history(&db).len();
    assert!(
        (1..=8).contains(&retired),
        "expected between 1 and 8 retired pairs, got {retired}"
    );
    let records = rotated_records(&own.vm);
    assert_eq!(records.len(), 2, "{records:?}");
    let mut record_generations: Vec<i64> = records
        .iter()
        .map(|record| {
            record["generation"]
                .as_i64()
                .unwrap_or_else(|| panic!("expected a generation in {record}"))
        })
        .collect();
    record_generations.sort_unstable();
    assert_eq!(record_generations, vec![2, 3]);
    for record in &records {
        assert_eq!(record["application"], APP);
        assert_eq!(record["by"], admin.id);
    }
    assert_eq!(table_rows(&db, "things"), rows_before);
    assert_eq!(history(&db), history_before);
    assert_old_ctx_refused(&db, &old_ctx);
    let (_, written) = own.one(
        &alice,
        APP,
        &own_execute("user", "UPDATE things SET size = 2 WHERE id = 6001"),
    );
    assert_ok(&written, "a write after concurrent rotations");
    assert_eq!(history(&db).len(), history_before.len() + 1);
}

#[test]
fn rotating_one_application_changes_no_other_and_different_applications_rotate_independently() {
    const OTHER: &str = "ledger";
    let own = Own::start();
    let a_db = own.install(APP, &history_standard());
    let b_db = own.install(OTHER, &history_standard());
    let alice = alice();
    let admin = administrator();
    let (_, seeded_a) = own.one(
        &alice,
        APP,
        &own_execute(
            "user",
            "INSERT INTO things (id, title, size) VALUES (7001, 'a before', 1)",
        ),
    );
    assert_ok(&seeded_a, "seeding the first Application's row");
    let (_, seeded_b) = own.one(
        &alice,
        OTHER,
        &own_execute(
            "user",
            "INSERT INTO things (id, title, size) VALUES (7002, 'b before', 1)",
        ),
    );
    assert_ok(&seeded_b, "seeding the second Application's row");
    let a_ctx = current_ctx(&own, "user");
    let a_rows_before = table_rows(&a_db, "things");
    let b_rows_before = table_rows(&b_db, "things");
    let a_history_before = history(&a_db);
    let b_history_before = history(&b_db);
    let a_initial = read_keys(&a_db);
    let b_initial = read_keys(&b_db);
    assert_eq!(a_initial.generation, 1);
    assert_eq!(b_initial.generation, 1);
    let b_retired_before = retired_history(&b_db);
    assert!(b_retired_before.is_empty());
    let b_rotations_before = b_db.rows(
        "SELECT generation::text, by_user, emitted::text
           FROM vm.key_rotations ORDER BY vm.key_rotations.generation",
    );
    assert!(b_rotations_before.is_empty());

    let first_a = rotate_as_admin(&own.vm, APP, None);
    first_a.expect_status(200);
    assert_eq!(first_a.json(), json!({"application": APP, "generation": 2}));
    let a_after_first = read_keys(&a_db);
    assert_eq!(a_after_first.generation, 2);
    assert_ne!(a_after_first.k1, a_initial.k1);
    assert_ne!(a_after_first.k2, a_initial.k2);
    assert_eq!(read_keys(&b_db).generation, b_initial.generation);
    assert_eq!(read_keys(&b_db).k1, b_initial.k1);
    assert_eq!(read_keys(&b_db).k2, b_initial.k2);
    assert_eq!(retired_history(&b_db), b_retired_before);
    assert_eq!(
        b_db.rows(
            "SELECT generation::text, by_user, emitted::text
               FROM vm.key_rotations ORDER BY generation",
        ),
        b_rotations_before
    );
    assert_eq!(table_rows(&b_db, "things"), b_rows_before);
    assert_eq!(history(&b_db), b_history_before);
    let records_after_first = rotated_records(&own.vm);
    assert_eq!(records_after_first.len(), 1, "{records_after_first:?}");
    assert_eq!(records_after_first[0]["application"], APP);
    let (_, written_b) = own.one(
        &alice,
        OTHER,
        &own_execute("user", "UPDATE things SET size = 2 WHERE id = 7002"),
    );
    assert_ok(
        &written_b,
        "a write in the second Application after the first rotated",
    );
    let b_history_after_write = history(&b_db);
    assert_eq!(b_history_after_write.len(), b_history_before.len() + 1);
    assert_eq!(
        &b_history_after_write[..b_history_before.len()],
        &b_history_before[..]
    );
    let b_rows_after_write = table_rows(&b_db, "things");

    let barrier = Barrier::new(2);
    let answers: Vec<(&str, Response)> = std::thread::scope(|scope| {
        let handles: Vec<_> = [APP, OTHER]
            .into_iter()
            .map(|application| {
                let barrier = &barrier;
                let vm = &own.vm;
                scope.spawn(move || {
                    barrier.wait();
                    (application, rotate_as_admin(vm, application, None))
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().expect("a rotation thread failed"))
            .collect()
    });
    for (application, answer) in &answers {
        assert_eq!(answer.status, 200, "{}", answer.describe());
        let expected = if *application == APP { 3 } else { 2 };
        assert_eq!(
            answer.json(),
            json!({"application": application, "generation": expected})
        );
    }
    let a_after = read_keys(&a_db);
    let b_after = read_keys(&b_db);
    assert_eq!(a_after.generation, 3);
    assert_eq!(b_after.generation, 2);
    assert_ne!(a_after.k1, a_after_first.k1);
    assert_ne!(a_after.k2, a_after_first.k2);
    assert_ne!(b_after.k1, b_initial.k1);
    assert_ne!(b_after.k2, b_initial.k2);
    assert_eq!(table_rows(&a_db, "things"), a_rows_before);
    assert_eq!(history(&a_db), a_history_before);
    assert_eq!(table_rows(&b_db, "things"), b_rows_after_write);
    assert_eq!(history(&b_db), b_history_after_write);
    let records = rotated_records(&own.vm);
    assert_eq!(records.len(), 3, "{records:?}");
    let a_records: Vec<&Value> = records
        .iter()
        .filter(|record| record["application"] == APP)
        .collect();
    let b_records: Vec<&Value> = records
        .iter()
        .filter(|record| record["application"] == OTHER)
        .collect();
    assert_eq!(a_records.len(), 2, "{a_records:?}");
    assert_eq!(b_records.len(), 1, "{b_records:?}");
    assert_eq!(b_records[0]["by"], admin.id);
    assert_eq!(b_records[0]["generation"], 2);
    assert_eq!(a_records[0]["generation"], 2);
    assert_eq!(a_records[1]["generation"], 3);
    assert_eq!(
        a_db.column("SELECT count(*)::text FROM vm.key_rotations"),
        vec!["2".to_owned()]
    );
    assert_eq!(
        b_db.column("SELECT count(*)::text FROM vm.key_rotations"),
        vec!["1".to_owned()]
    );
    assert_old_ctx_refused(&a_db, &a_ctx);
}

#[test]
fn form_nine_database_upgrades_to_current_form_preserving_keys_rows_and_history() {
    let test = "form_nine_database_upgrades_to_current_form_preserving_keys_rows_and_history";
    with_programs(test, &FORM_NINE, |programs| {
        let earlier = Own::start();
        let db = earlier.install(APP, &history_standard());
        earlier.api().share_with_everyone(APP);
        assert_form(&db, 9);
        let alice = alice();
        let admin = administrator();
        let (_, seeded) = earlier.one(
            &alice,
            APP,
            &own_execute(
                "user",
                "INSERT INTO things (id, title, size) VALUES (8001, 'in form 9', 1)",
            ),
        );
        assert_ok(&seeded, "seeding a row in form 9");
        let (_, updated) = earlier.one(
            &alice,
            APP,
            &own_execute("user", "UPDATE things SET size = 2 WHERE id = 8001"),
        );
        assert_ok(&updated, "updating a row in form 9");
        let old_ctx = current_ctx(&earlier, "user");
        let rows_before = table_rows(&db, "things");
        let history_before = history(&db);
        assert_eq!(history_before.len(), 2, "{history_before:?}");
        let (old_k1, old_k2) = read_key_pair_without_generation(&db);
        let initial = Keys {
            generation: 1,
            k1: old_k1,
            k2: old_k2,
        };
        let stopped = stop(earlier);
        programs.use_current();
        let current = stopped.start();
        assert_form(&db, CURRENT_FORM);
        let upgraded = read_keys(&db);
        assert_eq!(
            upgraded.generation, 1,
            "a form 9 database brought to form 10 starts at generation 1"
        );
        assert_eq!(
            upgraded.k1, initial.k1,
            "the form 9 key pair must be preserved by the upgrade"
        );
        assert_eq!(upgraded.k2, initial.k2);
        assert_eq!(table_rows(&db, "things"), rows_before);
        let after_upgrade_history = history(&db);
        assert_eq!(after_upgrade_history, history_before);
        assert_eq!(duplicate_ids(&after_upgrade_history), Vec::<i64>::new());

        let rotated = rotate_as_admin(&current.vm, APP, None);
        rotated.expect_status(200);
        assert_eq!(rotated.json(), json!({"application": APP, "generation": 2}));
        let after_rotation = read_keys(&db);
        assert_eq!(after_rotation.generation, 2);
        assert_ne!(after_rotation.k1, initial.k1);
        assert_ne!(after_rotation.k2, initial.k2);
        assert_eq!(table_rows(&db, "things"), rows_before);
        assert_eq!(history(&db), history_before);
        let records = rotated_records(&current.vm);
        assert_eq!(records.len(), 1, "{records:?}");
        assert_eq!(records[0]["application"], APP);
        assert_eq!(records[0]["by"], admin.id);
        assert_eq!(records[0]["generation"], 2);
        let (_, written) = current.one(
            &alice,
            APP,
            &own_execute("user", "UPDATE things SET size = 3 WHERE id = 8001"),
        );
        assert_ok(&written, "a write after the form 9 upgrade and rotation");
        let after_write = history(&db);
        assert_eq!(after_write.len(), history_before.len() + 1);
        assert_eq!(&after_write[..history_before.len()], &history_before[..]);
        assert_old_ctx_refused(&db, &old_ctx);
        assert_old_key_refused_in_new_write_transaction(&db, &initial);
    });
}

#[test]
fn a_new_read_only_transaction_cannot_use_a_retired_key_but_one_begun_before_keeps_working() {
    let t = Txs::start();
    let alice = alice();
    let initial = read_keys(&t.own);
    assert_eq!(initial.generation, 1, "generation starts at 1");
    let (response, answers, _) = in_open_read_transaction(&t, 1500, |t| {
        let rotated = rotate_as_admin(t.vm(), APP, None);
        rotated.expect_status(200);
        assert_eq!(rotated.json(), json!({"application": APP, "generation": 2}));
        let after = read_keys(&t.own);
        assert_eq!(after.generation, 2);
        assert_ne!(after.k1, initial.k1);
        assert_ne!(after.k2, initial.k2);
        assert!(
            !retired_history(&t.own).is_empty(),
            "expected the retired key pair retained while the earlier read-only transaction is open"
        );
        assert_old_key_refused_in_new_read_only_transaction(&t.own, &initial);
        Vec::new()
    });
    assert_read_transaction_verified_alice_after(&response, &answers, 1500);
    assert_old_key_refused_in_new_read_only_transaction(&t.own, &initial);
    let (reply, step_answers) = t.run(
        &alice,
        APP,
        &[
            begin(Target::Own("user"), "read", "r"),
            query_in("r", "SELECT user_id FROM vm.identity()"),
            commit("r"),
        ],
    );
    assert_eq!(reply.status, 200, "{}", reply.describe());
    assert_eq!(
        step_answers[1]["ok"]["rows"],
        json!([["alice"]]),
        "expected a new read-only transaction to verify with the current key: {}",
        step_answers[1]
    );
    assert_eq!(step_answers[2]["ok"], json!({}), "{}", step_answers[2]);
}

#[test]
fn runtime_use_after_an_unavailable_rotation_reconciles_without_another_rotation() {
    let own = Own::start();
    let db = own.install(APP, &history_standard());
    let alice = alice();
    let admin = administrator();
    let initial = read_keys(&db);
    let (_, seeded) = own.one(
        &alice,
        APP,
        &own_execute(
            "user",
            "INSERT INTO things (id, title, size) VALUES (9101, 'before unavailable rotation', 1)",
        ),
    );
    assert_ok(&seeded, "seeding a row before an unavailable rotation");
    let history_before = history(&db);
    refuse_own_database_connections(&db);
    let unavailable = rotate_as_admin(&own.vm, APP, None);
    restore_own_database_connections(&db);
    assert_api_error(&unavailable, 503, "unavailable");
    let after_refusal = read_keys(&db);
    assert_eq!(after_refusal.generation, initial.generation);
    assert_eq!(after_refusal.k1, initial.k1);
    assert_eq!(after_refusal.k2, initial.k2);
    assert!(
        rotated_records(&own.vm).is_empty(),
        "expected no audit record for an unavailable rotation"
    );
    assert_eq!(
        db.column("SELECT count(*)::text FROM vm.key_rotations"),
        vec!["0".to_owned()]
    );
    assert!(retired_history(&db).is_empty());

    let (_, resumed) = own.one(
        &alice,
        APP,
        &own_execute("user", "UPDATE things SET size = 2 WHERE id = 9101"),
    );
    assert_ok(
        &resumed,
        "a runtime write after the own database came back must reconcile the stale state",
    );
    let after_resume = read_keys(&db);
    assert_eq!(after_resume.generation, initial.generation);
    assert_eq!(after_resume.k1, initial.k1);
    assert_eq!(after_resume.k2, initial.k2);
    let history_after = history(&db);
    assert_eq!(history_after.len(), history_before.len() + 1);
    assert_eq!(&history_after[..history_before.len()], &history_before[..]);
    assert!(rotated_records(&own.vm).is_empty());
    assert_eq!(
        db.column("SELECT count(*)::text FROM vm.key_rotations"),
        vec!["0".to_owned()]
    );
    assert!(retired_history(&db).is_empty());

    let next = rotate_as_admin(&own.vm, APP, None);
    next.expect_status(200);
    assert_eq!(next.json(), json!({"application": APP, "generation": 2}));
    let after_rotation = read_keys(&db);
    assert_eq!(after_rotation.generation, 2);
    assert_ne!(after_rotation.k1, initial.k1);
    assert_ne!(after_rotation.k2, initial.k2);
    let records = rotated_records(&own.vm);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["application"], APP);
    assert_eq!(records[0]["by"], admin.id);
    assert_eq!(records[0]["generation"], 2);
}

#[test]
fn runtime_use_reconciles_a_rotation_pending_at_startup_while_the_own_database_was_unreachable() {
    let own = Own::start();
    let db = own.install(APP, &history_standard());
    let alice = alice();
    let admin = administrator();
    let initial = read_keys(&db);
    let (_, seeded) = own.one(
        &alice,
        APP,
        &own_execute(
            "user",
            "INSERT INTO things (id, title, size) VALUES (9201, 'before pending rotation', 1)",
        ),
    );
    assert_ok(&seeded, "seeding a row before a pending rotation");
    let old_ctx = current_ctx(&own, "user");
    let history_before = history(&db);
    let rotated_rows = db.rows(&format!(
        "SELECT generation::text, encode(k1, 'hex'), encode(k2, 'hex')
           FROM vm.rotate_keys({})",
        literal(&admin.id)
    ));
    assert_eq!(rotated_rows.len(), 1, "{rotated_rows:?}");
    let generation = rotated_rows[0][0]
        .as_deref()
        .and_then(|text| text.parse::<i64>().ok())
        .unwrap_or_else(|| panic!("expected a generation, got {rotated_rows:?}"));
    let rotated_keys = Keys {
        generation,
        k1: rotated_rows[0][1].clone().unwrap_or_default(),
        k2: rotated_rows[0][2].clone().unwrap_or_default(),
    };
    assert_eq!(rotated_keys.generation, 2);
    assert_eq!(
        from_hex(&rotated_keys.k1).map(|bytes| bytes.len()),
        Some(32)
    );
    assert_eq!(
        from_hex(&rotated_keys.k2).map(|bytes| bytes.len()),
        Some(32)
    );
    assert_ne!(rotated_keys.k1, initial.k1);
    assert_ne!(rotated_keys.k2, initial.k2);
    assert_eq!(
        db.superuser()
            .value("SELECT emitted::text FROM vm.key_rotations WHERE generation = 2")
            .as_deref(),
        Some("false"),
        "expected a pending durable audit row"
    );
    assert!(rotated_records(&own.vm).is_empty());

    let stopped = stop(own);
    refuse_own_database_connections(&db);
    let restarted = stopped.start();
    restore_own_database_connections(&db);
    let (_, written) = restarted.one(
        &alice,
        APP,
        &own_execute("user", "UPDATE things SET size = 2 WHERE id = 9201"),
    );
    assert_ok(
        &written,
        "a runtime write must reconcile the pending rotation once the own database is reachable",
    );
    let after = read_keys(&db);
    assert_eq!(after.generation, 2);
    assert_eq!(after.k1, rotated_keys.k1);
    assert_eq!(after.k2, rotated_keys.k2);
    let history_after = history(&db);
    assert_eq!(history_after.len(), history_before.len() + 1);
    assert_eq!(&history_after[..history_before.len()], &history_before[..]);
    let (emitted, records) = blackbox::wait::poll_until(
        Duration::from_secs(15),
        Duration::from_millis(50),
        || {
            (
                db.superuser()
                    .value("SELECT emitted::text FROM vm.key_rotations WHERE generation = 2"),
                rotated_records(&restarted.vm),
            )
        },
        |(emitted, records)| emitted.as_deref() == Some("true") && !records.is_empty(),
    );
    assert_eq!(
        emitted.as_deref(),
        Some("true"),
        "runtime reconciliation must mark the audit row emitted"
    );
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["application"], APP);
    assert_eq!(records[0]["by"], admin.id);
    assert_eq!(records[0]["generation"], 2);
    assert_old_ctx_refused(&db, &old_ctx);
    assert_old_key_refused_in_new_write_transaction(&db, &initial);

    let stopped_again = stop(restarted);
    let restarted_again = stopped_again.start();
    assert!(
        rotated_records(&restarted_again.vm).is_empty(),
        "an already emitted rotation must not be logged again after restart"
    );
    assert_eq!(
        db.superuser()
            .value("SELECT count(*)::text FROM vm.key_rotations"),
        Some("1".to_owned())
    );
}

#[test]
fn a_rotation_abandoned_while_its_commit_is_paused_stays_stale_and_reconciles_without_restart() {
    let postgres = HeldPostgres::start();
    let admin_pg = postgres.superuser();
    admin_pg.batch("ALTER ROLE CURRENT_USER SET synchronous_commit = off");
    admin_pg.batch("SET synchronous_commit = off");
    let name = format!("vm_platform_history_key_pause_{}", token());
    let platform = Platform::on(postgres.postgres(), &name);
    let own = Own::start_with(&VmOptions::new().platform(&platform));
    let alice = alice();
    let admin = administrator();
    own.create(APP);
    own.send_ok(APP, &history_standard());
    let state = Sql::connect(platform.url()).expect("the harness's platform connection");
    state.batch("SET synchronous_commit = off");
    let db_name = state
        .value(&format!(
            "SELECT datname FROM pg_database WHERE shobj_description(oid, 'pg_database') = {}",
            literal(&comment_of(APP))
        ))
        .expect("the Application's own database");
    let runtime_role = format!("{db_name}_runtime");
    let platform_role = format!("{db_name}_platform");
    admin_pg.batch(&format!(
        "ALTER DATABASE {} SET synchronous_commit = on",
        ident(&db_name)
    ));
    admin_pg.batch(&format!(
        "ALTER ROLE {} SET synchronous_commit = on",
        ident(&platform_role)
    ));
    let own_url = postgres.postgres().url(&db_name);
    let own_admin = Sql::connect(&own_url).expect("the harness's own database connection");
    own_admin.batch("SET synchronous_commit = off");
    let own = stop(own).start();

    let (_, seeded) = own.one(
        &alice,
        APP,
        &own_execute(
            "user",
            "INSERT INTO things (id, title, size) VALUES (9301, 'before abandoned rotation', 1)",
        ),
    );
    assert_ok(&seeded, "seeding a row before the abandoned rotation");
    let left = blackbox::wait::poll_until(
        Duration::from_secs(10),
        Duration::from_millis(50),
        || {
            own_admin
                .value("SELECT count(*)::text FROM vm.outbox")
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(-1)
        },
        |left| *left == 0,
    );
    assert_eq!(left, 0, "expected the initial history shipped");
    let history_before = state
        .value(&format!(
            "SELECT count(*)::text FROM change_history WHERE application = {}",
            literal(APP)
        ))
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or_else(|| panic!("expected a history count in {APP:?}"));
    let old_ctx = current_ctx(&own, "user");
    let initial = read_keys_via(&own_admin);
    assert_eq!(initial.generation, 1);

    postgres.hold();
    let rotation = rotate_request_without_body(&own.vm, APP).timeout(Duration::from_secs(2));
    let (waiting_seen, result) = std::thread::scope(|scope| {
        let sender = scope.spawn(move || rotation.try_send());
        let waiting_seen = blackbox::wait::poll_until(
            Duration::from_secs(8),
            Duration::from_millis(20),
            || postgres.waiting(),
            |waiting| *waiting >= 1,
        );
        let result = sender.join().expect("the rotation sender thread");
        (waiting_seen, result)
    });
    assert!(
        waiting_seen >= 1,
        "expected the rotation COMMIT to wait at SyncRep while paused, saw {waiting_seen} waiting"
    );
    assert!(
        result.is_err(),
        "expected the client to close before an answer while its rotation COMMIT was paused, got {:?}",
        result.map(|response| response.status)
    );
    assert!(
        postgres.waiting() >= 1,
        "the abandoned rotation's COMMIT must still be paused after the client closed"
    );

    let stale_title = "write while abandoned commit paused";
    let stale_call = own_execute(
        "user",
        &format!("INSERT INTO things (title) VALUES ('{stale_title}')"),
    );
    let stale = send_own_call(&own, &alice, APP, &stale_call, Duration::from_secs(20))
        .unwrap_or_else(|error| {
            panic!(
                "expected an unavailable answer for a runtime write while the abandoned commit is paused, got none: {error}"
            )
        });
    assert_own_call_unavailable(
        &stale,
        "a runtime write while an abandoned rotation commit is paused",
    );
    assert_eq!(
        own_admin
            .value(&format!(
                "SELECT count(*)::text FROM things WHERE title = {}",
                literal(stale_title)
            ))
            .as_deref(),
        Some("0"),
        "the old key must not write a row while the abandoned commit is paused"
    );
    let history_while_paused = state
        .value(&format!(
            "SELECT count(*)::text FROM change_history WHERE application = {}",
            literal(APP)
        ))
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or_else(|| panic!("expected a history count in {APP:?}"));
    assert_eq!(
        history_while_paused, history_before,
        "expected no history row while the abandoned commit is paused"
    );
    assert!(
        postgres.waiting() >= 1,
        "the rotation COMMIT must still be paused after refusing runtime work"
    );

    postgres.let_through();
    postgres.wait_until_none_waiting("after releasing the abandoned rotation's COMMIT");
    let rotated = blackbox::wait::poll_until(
        Duration::from_secs(10),
        Duration::from_millis(50),
        || read_keys_via(&own_admin),
        |keys| keys.generation == 2,
    );
    assert_eq!(
        rotated.generation, 2,
        "expected the abandoned COMMIT to land after the hold was released"
    );
    assert_ne!(rotated.k1, initial.k1);
    assert_ne!(rotated.k2, initial.k2);

    let title = "after abandoned commit";
    let call = own_execute(
        "user",
        &format!("INSERT INTO things (title) VALUES ('{title}')"),
    );
    let written = blackbox::wait::poll_until(
        Duration::from_secs(20),
        Duration::from_millis(200),
        || send_own_call(&own, &alice, APP, &call, Duration::from_secs(15)),
        |result| match result {
            Ok(response) => !response_is_unavailable(response),
            Err(_) => true,
        },
    );
    let written = written.unwrap_or_else(|error| {
        panic!("a runtime write after the abandoned commit got no answer: {error}")
    });
    assert_eq!(written.status, 200, "{}", written.describe());
    let body = written.json();
    assert!(
        body["answers"][0]["ok"].is_object(),
        "expected the runtime write after reconcile to run, got {body}"
    );
    assert_eq!(
        own_admin
            .value(&format!(
                "SELECT count(*)::text FROM things WHERE title = {}",
                literal(title)
            ))
            .as_deref(),
        Some("1"),
        "expected the reconciled write's row"
    );
    let left = blackbox::wait::poll_until(
        Duration::from_secs(10),
        Duration::from_millis(50),
        || {
            own_admin
                .value("SELECT count(*)::text FROM vm.outbox")
                .and_then(|value| value.parse::<i64>().ok())
                .unwrap_or(-1)
        },
        |left| *left == 0,
    );
    assert_eq!(left, 0, "expected the reconciled write's history shipped");
    let history_after = state
        .value(&format!(
            "SELECT count(*)::text FROM change_history WHERE application = {}",
            literal(APP)
        ))
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or_else(|| panic!("expected a history count in {APP:?}"));
    assert_eq!(
        history_after,
        history_before + 1,
        "expected exactly one new history row after the abandoned commit"
    );
    let newest_title = state.value(&format!(
        "SELECT new->>'title' FROM change_history
          WHERE application = {} ORDER BY id DESC LIMIT 1",
        literal(APP)
    ));
    assert_eq!(newest_title.as_deref(), Some(title));

    let (emitted, records) = blackbox::wait::poll_until(
        Duration::from_secs(15),
        Duration::from_millis(50),
        || {
            (
                own_admin.value("SELECT emitted::text FROM vm.key_rotations WHERE generation = 2"),
                rotated_records(&own.vm),
            )
        },
        |(emitted, records)| emitted.as_deref() == Some("true") && !records.is_empty(),
    );
    assert_eq!(
        emitted.as_deref(),
        Some("true"),
        "reconciliation must mark the abandoned rotation's audit row emitted"
    );
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0]["application"], APP);
    assert_eq!(records[0]["by"], admin.id);
    assert_eq!(records[0]["generation"], 2);
    assert_eq!(
        own_admin
            .value("SELECT count(*)::text FROM vm.key_rotations")
            .as_deref(),
        Some("1")
    );

    let runtime_sql = session_on(&own_url, Some(runtime_role.as_str()));
    assert_old_ctx_refused_on(&runtime_sql, &old_ctx);
    assert_old_key_refused_in_new_write_transaction_on(&runtime_sql, &initial);
}

#[test]
fn startup_drains_more_than_one_batch_of_pending_rotation_audits_in_one_turn() {
    let own = Own::start();
    let db = own.install(APP, &history_standard());
    let admin = administrator();
    direct_rotate_pending_audits(&db, &admin.id, 20);
    assert_eq!(read_keys(&db).generation, 21);
    let pending_rows = audit_rows_of(&db);
    assert_eq!(pending_rows.len(), 20, "{pending_rows:?}");
    for (generation, by, emitted) in &pending_rows {
        assert!((2..=21).contains(generation));
        assert_eq!(by, &admin.id);
        assert!(
            !emitted,
            "expected pending audit at generation {generation}"
        );
    }
    assert!(
        rotated_records(&own.vm).is_empty(),
        "the program must not know of direct database rotations yet"
    );

    let restarted = stop(own).start();
    let (records, rows, keys) = blackbox::wait::poll_until(
        Duration::from_secs(15),
        Duration::from_millis(50),
        || {
            (
                rotated_records(&restarted.vm),
                audit_rows_of(&db),
                read_keys(&db),
            )
        },
        |(records, rows, keys)| {
            records.len() >= 20
                && rows.iter().all(|(_, _, emitted)| *emitted)
                && keys.generation == 21
        },
    );
    assert_eq!(records.len(), 20, "{records:?}");
    assert_eq!(
        record_generations(&records),
        (2_i64..=21).collect::<Vec<_>>()
    );
    for record in &records {
        assert_eq!(record["application"], APP);
        assert_eq!(record["by"], admin.id);
    }
    assert_eq!(rows.len(), 20, "{rows:?}");
    assert_eq!(
        rows.iter()
            .map(|(generation, _, _)| *generation)
            .collect::<Vec<_>>(),
        (2_i64..=21).collect::<Vec<_>>()
    );
    assert!(
        rows.iter()
            .all(|(_, by, emitted)| *emitted && by == &admin.id)
    );
    assert!(pending_audit_generations(&db).is_empty());
    assert_eq!(keys.generation, 21);

    let restarted_again = stop(restarted).start();
    assert!(
        rotated_records(&restarted_again.vm).is_empty(),
        "already emitted rotation audits must not be logged again on restart"
    );
    assert!(audit_rows_of(&db).iter().all(|(_, _, emitted)| *emitted));
    assert_eq!(read_keys(&db).generation, 21);
}

#[test]
fn startup_drains_at_most_four_batches_per_turn_and_runtime_use_delivers_the_rest() {
    let own = Own::start();
    let db = own.install(APP, &history_standard());
    let alice = alice();
    let admin = administrator();
    direct_rotate_pending_audits(&db, &admin.id, 70);
    assert_eq!(read_keys(&db).generation, 71);
    let initial_rows = audit_rows_of(&db);
    assert_eq!(initial_rows.len(), 70, "{initial_rows:?}");
    assert!(initial_rows.iter().all(|(_, _, emitted)| !*emitted));

    let restarted = stop(own).start();
    let (records, rows, pending) = blackbox::wait::poll_until(
        Duration::from_secs(15),
        Duration::from_millis(50),
        || {
            (
                rotated_records(&restarted.vm),
                audit_rows_of(&db),
                pending_audit_generations(&db),
            )
        },
        |(records, rows, pending)| {
            records.len() >= 64
                && pending.len() <= 6
                && rows.iter().filter(|(_, _, emitted)| *emitted).count() >= 64
        },
    );
    assert_eq!(
        records.len(),
        64,
        "the first startup turn must stop at 64 audits (four batches of sixteen): {records:?}"
    );
    assert_eq!(
        record_generations(&records),
        (2_i64..=65).collect::<Vec<_>>()
    );
    for record in &records {
        assert_eq!(record["application"], APP);
        assert_eq!(record["by"], admin.id);
    }
    let emitted: Vec<i64> = rows
        .iter()
        .filter(|(_, _, emitted)| *emitted)
        .map(|(generation, _, _)| *generation)
        .collect();
    let not_emitted: Vec<i64> = rows
        .iter()
        .filter(|(_, _, emitted)| !*emitted)
        .map(|(generation, _, _)| *generation)
        .collect();
    assert_eq!(emitted, (2_i64..=65).collect::<Vec<_>>());
    assert_eq!(not_emitted, (66_i64..=71).collect::<Vec<_>>());
    assert_eq!(pending, (66_i64..=71).collect::<Vec<_>>());
    assert_eq!(rows.len(), 70);
    assert_eq!(read_keys(&db).generation, 71);

    let (_, written) = restarted.one(
        &alice,
        APP,
        &own_execute(
            "user",
            "INSERT INTO things (title) VALUES ('after backlog turn')",
        ),
    );
    assert_ok(
        &written,
        "a runtime write after the first backlog turn must use the current keys",
    );
    assert_eq!(
        db.column("SELECT count(*)::text FROM things WHERE title = 'after backlog turn'"),
        vec!["1".to_owned()]
    );

    let (records, rows) = blackbox::wait::poll_until(
        Duration::from_secs(15),
        Duration::from_millis(50),
        || (rotated_records(&restarted.vm), audit_rows_of(&db)),
        |(records, rows)| records.len() >= 70 && rows.iter().all(|(_, _, emitted)| *emitted),
    );
    assert_eq!(records.len(), 70, "{records:?}");
    assert_eq!(
        record_generations(&records),
        (2_i64..=71).collect::<Vec<_>>()
    );
    for record in &records {
        assert_eq!(record["application"], APP);
        assert_eq!(record["by"], admin.id);
    }
    assert_eq!(rows.len(), 70, "every rotation audit row must remain");
    assert_eq!(
        rows.iter()
            .map(|(generation, _, _)| *generation)
            .collect::<Vec<_>>(),
        (2_i64..=71).collect::<Vec<_>>()
    );
    assert!(
        rows.iter()
            .all(|(_, by, emitted)| *emitted && by == &admin.id)
    );
    assert!(pending_audit_generations(&db).is_empty());
    assert_eq!(read_keys(&db).generation, 71);

    let restarted_again = stop(restarted).start();
    assert!(
        rotated_records(&restarted_again.vm).is_empty(),
        "all emitted audits must not be logged again after restart"
    );
    assert!(audit_rows_of(&db).iter().all(|(_, _, emitted)| *emitted));
    let before_next = read_keys(&db);
    assert_eq!(before_next.generation, 71);
    let next = rotate_as_admin(&restarted_again.vm, APP, None);
    next.expect_status(200);
    assert_eq!(next.json(), json!({"application": APP, "generation": 72}));
    let next_records = blackbox::wait::poll_until(
        Duration::from_secs(15),
        Duration::from_millis(50),
        || rotated_records(&restarted_again.vm),
        |records| !records.is_empty(),
    );
    assert_eq!(next_records.len(), 1, "{next_records:?}");
    assert_eq!(next_records[0]["application"], APP);
    assert_eq!(next_records[0]["by"], admin.id);
    assert_eq!(next_records[0]["generation"], 72);
    let after_next = read_keys(&db);
    assert_eq!(after_next.generation, 72);
    assert_ne!(after_next.k1, before_next.k1);
    assert_ne!(after_next.k2, before_next.k2);
    let final_rows = audit_rows_of(&db);
    assert_eq!(final_rows.len(), 71);
    assert!(final_rows.iter().all(|(generation, by, emitted)| *emitted
        && by == &admin.id
        && (2..=72).contains(generation)));
}

#[test]
fn a_failed_audit_mark_stops_the_turn_and_the_next_turn_repeats_the_unmarked_record_without_omitting_any()
 {
    let own = Own::start();
    let db = own.install(APP, &history_standard());
    let alice = alice();
    let admin = administrator();
    direct_rotate_pending_audits(&db, &admin.id, 4);
    assert_eq!(read_keys(&db).generation, 5);
    let initial = audit_rows_of(&db);
    assert_eq!(initial.len(), 4);
    assert!(initial.iter().all(|(_, _, emitted)| !*emitted));

    db.superuser().batch(
        "CREATE FUNCTION public.reject_audit_mark() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF OLD.generation = 4 THEN
             RAISE EXCEPTION 'test blocks marking generation 4 emitted';
           END IF;
           RETURN NEW;
         END $$;
         CREATE TRIGGER reject_audit_mark BEFORE UPDATE ON vm.key_rotations
         FOR EACH ROW EXECUTE FUNCTION public.reject_audit_mark();",
    );
    let restarted = stop(own).start();
    let (records, rows) = blackbox::wait::poll_until(
        Duration::from_secs(15),
        Duration::from_millis(50),
        || (rotated_records(&restarted.vm), audit_rows_of(&db)),
        |(records, rows)| {
            records.len() >= 3 && rows.iter().filter(|(_, _, emitted)| *emitted).count() >= 2
        },
    );
    assert_eq!(record_generations(&records), vec![2, 3, 4], "{records:?}");
    assert_eq!(
        rows.iter()
            .map(|(generation, _, emitted)| (*generation, *emitted))
            .collect::<Vec<_>>(),
        vec![(2, true), (3, true), (4, false), (5, false)],
        "a failed mark stops the turn at generation 4"
    );
    assert_eq!(pending_audit_generations(&db), vec![4, 5]);
    assert_eq!(read_keys(&db).generation, 5);

    db.superuser().batch(
        "DROP TRIGGER reject_audit_mark ON vm.key_rotations;
         DROP FUNCTION public.reject_audit_mark();",
    );
    let (_, written) = restarted.one(
        &alice,
        APP,
        &own_execute(
            "user",
            "INSERT INTO things (title) VALUES ('after failed audit mark')",
        ),
    );
    assert_ok(
        &written,
        "a runtime write after removing the failing audit trigger",
    );
    let (records, rows) = blackbox::wait::poll_until(
        Duration::from_secs(15),
        Duration::from_millis(50),
        || (rotated_records(&restarted.vm), audit_rows_of(&db)),
        |(records, rows)| records.len() >= 5 && rows.iter().all(|(_, _, emitted)| *emitted),
    );
    assert_eq!(
        record_generations(&records),
        vec![2, 3, 4, 4, 5],
        "the next turn must repeat generation 4 and deliver generation 5"
    );
    for record in &records {
        assert_eq!(record["application"], APP);
        assert_eq!(record["by"], admin.id);
    }
    assert_eq!(rows.len(), 4);
    assert!(rows.iter().all(|(generation, by, emitted)| *emitted
        && by == &admin.id
        && (2..=5).contains(generation)));
    assert!(pending_audit_generations(&db).is_empty());

    let restarted_again = stop(restarted).start();
    assert!(
        rotated_records(&restarted_again.vm).is_empty(),
        "all emitted audits must not be logged again after restart"
    );
    assert!(audit_rows_of(&db).iter().all(|(_, _, emitted)| *emitted));
}

#[test]
fn retention_refuses_deleted_rotation_keeps_restored_keys_and_starts_reused_name_fresh() {
    let own = Own::start();
    let db = own.install(APP, &history_standard());
    let alice = alice();
    let admin = administrator();
    let (_, seeded) = own.one(
        &alice,
        APP,
        &own_execute(
            "user",
            "INSERT INTO things (id, title, size) VALUES (6001, 'before retention', 1)",
        ),
    );
    assert_ok(&seeded, "seeding a row before retention");
    let initial = read_keys(&db);
    assert_eq!(initial.generation, 1, "generation starts at 1");
    let rotated = rotate_as_admin(&own.vm, APP, None);
    rotated.expect_status(200);
    assert_eq!(rotated.json(), json!({"application": APP, "generation": 2}));
    let before_delete = read_keys(&db);
    assert_eq!(before_delete.generation, 2);
    assert_ne!(before_delete.k1, initial.k1);
    assert_ne!(before_delete.k2, initial.k2);
    let history_before = history(&db);
    assert_eq!(history_before.len(), 1, "{history_before:?}");
    let audit_before = audit_rows_of(&db);
    assert_eq!(audit_before.len(), 1, "{audit_before:?}");
    assert_eq!(audit_before[0].0, 2);
    assert_eq!(audit_before[0].1, admin.id);
    let retired_before = retired_history(&db);
    assert_eq!(retired_before.len(), 1, "{retired_before:?}");

    admin::delete(&own.api(), APP);
    let keys_while_deleted = read_keys(&db);
    let audit_while_deleted = audit_rows_of(&db);
    let retired_while_deleted = retired_history(&db);
    let history_while_deleted = history(&db);
    let records_while_deleted = rotated_records(&own.vm);
    let operation_log_while_deleted = own.log();
    let refused = rotate_as_admin(&own.vm, APP, None);
    assert_api_error(&refused, 404, "not-found");
    assert_no_key_material(
        &refused.text(),
        &keys_while_deleted,
        "rotation of a deleted Application",
    );
    let after_refusal = read_keys(&db);
    assert_eq!(after_refusal.generation, keys_while_deleted.generation);
    assert_eq!(after_refusal.k1, keys_while_deleted.k1);
    assert_eq!(after_refusal.k2, keys_while_deleted.k2);
    assert_eq!(audit_rows_of(&db), audit_while_deleted);
    assert_eq!(retired_history(&db), retired_while_deleted);
    assert_eq!(history(&db), history_while_deleted);
    assert_eq!(
        rotated_records(&own.vm),
        records_while_deleted,
        "a refused rotation of a deleted Application must write no rotation audit"
    );
    assert_eq!(
        own.log(),
        operation_log_while_deleted,
        "a refused rotation of a deleted Application must write no Operation log entry"
    );

    admin::restore(&own.vm, APP);
    let after_restore = read_keys(&db);
    assert_eq!(
        after_restore.generation, before_delete.generation,
        "restoration must keep the generation"
    );
    assert_eq!(
        after_restore.k1, before_delete.k1,
        "restoration must keep k1"
    );
    assert_eq!(
        after_restore.k2, before_delete.k2,
        "restoration must keep k2"
    );
    assert_eq!(audit_rows_of(&db), audit_before);
    assert_eq!(retired_history(&db), retired_before);
    assert_eq!(history(&db), history_before);

    let old_db_name = db.name.clone();
    let old_keys = read_keys(&db);
    admin::delete(&own.api(), APP);
    let vm = admin::restart_after_expiry(own.vm, APP);
    let fresh_own = Own { vm };
    admin::create_when_free(|| fresh_own.api().create_application(APP));
    fresh_own.send_ok(APP, &history_standard());
    let fresh_db = fresh_own.own_database(APP);
    assert_ne!(
        fresh_db.name, old_db_name,
        "the replacement must not reuse the expired own database"
    );
    let platform = admin::platform_sql(&fresh_own.vm);
    assert!(
        platform
            .value(&format!(
                "SELECT 1 FROM pg_database WHERE datname={}",
                literal(&old_db_name)
            ))
            .is_none(),
        "expiry must remove the old own database"
    );
    let fresh = read_keys(&fresh_db);
    assert_eq!(
        fresh.generation, 1,
        "a replacement starts with a fresh generation"
    );
    assert_ne!(fresh.k1, old_keys.k1, "the replacement reused old k1");
    assert_ne!(fresh.k2, old_keys.k2, "the replacement reused old k2");
    assert!(
        audit_rows_of(&fresh_db).is_empty(),
        "the replacement inherited rotation audit rows"
    );
    assert!(
        retired_history(&fresh_db).is_empty(),
        "the replacement inherited retired key pairs"
    );
    assert!(
        rotated_records(&fresh_own.vm).is_empty(),
        "expiry and name reuse must not re-emit old rotation audit"
    );
    assert_old_key_refused_in_new_write_transaction(&fresh_db, &old_keys);
}

#[test]
fn a_rotation_waiter_bound_refuses_excess_concurrent_rotations_immediately() {
    let postgres = HeldPostgres::start();
    let admin_pg = postgres.superuser();
    admin_pg.batch("ALTER ROLE CURRENT_USER SET synchronous_commit = off");
    admin_pg.batch("SET synchronous_commit = off");
    let name = format!("vm_platform_history_key_waiters_{}", token());
    let platform = Platform::on(postgres.postgres(), &name);
    let own = Own::start_with(&VmOptions::new().platform(&platform));
    own.create(APP);
    own.send_ok(APP, &history_standard());
    let admin = administrator();
    let state = Sql::connect(platform.url()).expect("the harness's platform connection");
    state.batch("SET synchronous_commit = off");
    let db_name = state
        .value(&format!(
            "SELECT datname FROM pg_database WHERE shobj_description(oid, 'pg_database') = {}",
            literal(&comment_of(APP))
        ))
        .expect("the Application's own database");
    let platform_role = format!("{db_name}_platform");
    admin_pg.batch(&format!(
        "ALTER DATABASE {} SET synchronous_commit = on",
        ident(&db_name)
    ));
    admin_pg.batch(&format!(
        "ALTER ROLE {} SET synchronous_commit = on",
        ident(&platform_role)
    ));
    let own_url = postgres.postgres().url(&db_name);
    let own_admin = Sql::connect(&own_url).expect("the harness's own database connection");
    own_admin.batch("SET synchronous_commit = off");
    let own = stop(own).start();
    assert_eq!(
        own_admin
            .value("SELECT generation::text FROM vm.keys")
            .as_deref(),
        Some("1")
    );
    assert_eq!(
        own_admin
            .value("SELECT count(*)::text FROM vm.key_rotations")
            .as_deref(),
        Some("0")
    );

    postgres.hold();
    let fast_rejections = AtomicUsize::new(0);
    let (waiting_seen, quick_rejections, first_result, extra_results) =
        std::thread::scope(|scope| {
            let first = scope.spawn(|| {
                rotate_request_without_body(&own.vm, APP)
                    .timeout(Duration::from_secs(60))
                    .try_send()
            });
            let waiting_seen = blackbox::wait::poll_until(
                Duration::from_secs(10),
                Duration::from_millis(20),
                || postgres.waiting(),
                |waiting| *waiting >= 1,
            );
            let mut handles = Vec::new();
            let mut quick_rejections = 0;
            if waiting_seen >= 1 {
                for _ in 0..66 {
                    let vm = &own.vm;
                    let fast = &fast_rejections;
                    handles.push(scope.spawn(move || {
                        let result = rotate_request_without_body(vm, APP)
                            .timeout(Duration::from_secs(60))
                            .try_send();
                        if result.as_ref().is_ok_and(|response| response.status == 503) {
                            fast.fetch_add(1, Ordering::SeqCst);
                        }
                        result
                    }));
                }
                quick_rejections = blackbox::wait::poll_until(
                    Duration::from_secs(5),
                    Duration::from_millis(20),
                    || fast_rejections.load(Ordering::SeqCst),
                    |count| *count >= 2,
                );
            }
            postgres.let_through();
            postgres.wait_until_none_waiting(
                "after releasing the paused rotation for the waiter-bound test",
            );
            let first_result = first
                .join()
                .unwrap_or_else(|_| panic!("the first rotation thread failed"));
            let extra_results: Vec<_> = handles
                .into_iter()
                .map(|handle| {
                    handle
                        .join()
                        .unwrap_or_else(|_| panic!("a rotation waiter thread failed"))
                })
                .collect();
            (waiting_seen, quick_rejections, first_result, extra_results)
        });
    assert!(
        waiting_seen >= 1,
        "expected the first rotation's COMMIT to pause at SyncRep before starting the waiters"
    );
    assert_eq!(
        quick_rejections, 2,
        "expected exactly two of the 66 extra rotations to be refused immediately while the first holds the exclusive gate"
    );
    assert_eq!(extra_results.len(), 66);
    let first = first_result.expect("the first rotation should answer after the hold was released");
    assert_eq!(first.status, 200, "{}", first.describe());
    let first_body = first.json();
    assert_eq!(first_body["application"], APP);
    let mut accepted_generations = Vec::new();
    accepted_generations.push(
        first_body["generation"]
            .as_i64()
            .unwrap_or_else(|| panic!("expected a generation in {first_body}")),
    );
    let mut rejected = 0_usize;
    for result in extra_results {
        let response = match result {
            Ok(response) => response,
            Err(error) => panic!("a rotation request got no answer: {error}"),
        };
        if response.status == 503 {
            assert_api_error(&response, 503, "unavailable");
            rejected += 1;
            continue;
        }
        assert_eq!(
            response.status,
            200,
            "expected only 200 or the admission bound's 503 unavailable, got {}",
            response.describe()
        );
        let body = response.json();
        assert_eq!(body["application"], APP);
        accepted_generations.push(
            body["generation"]
                .as_i64()
                .unwrap_or_else(|| panic!("expected a generation in {body}")),
        );
    }
    assert_eq!(
        rejected, 2,
        "expected exactly two rejected rotations, got {rejected}"
    );
    assert_eq!(
        accepted_generations.len(),
        65,
        "expected the first rotation and 64 queued rotations to succeed, got {}",
        accepted_generations.len()
    );
    accepted_generations.sort_unstable();
    assert_eq!(
        accepted_generations,
        (2_i64..=66).collect::<Vec<_>>(),
        "accepted rotations must produce generations 2..=66 with none repeated or missing"
    );

    assert_eq!(
        own_admin
            .value("SELECT generation::text FROM vm.keys")
            .as_deref(),
        Some("66"),
        "the own database's generation must be 66 after 65 accepted rotations"
    );
    let expected_audit: Vec<String> = (2_i64..=66)
        .map(|generation| generation.to_string())
        .collect();
    let expected_audit_text = expected_audit.join(",");
    let audit_generations = own_admin.value(
        "SELECT string_agg(generation::text, ',' ORDER BY generation) FROM vm.key_rotations",
    );
    assert_eq!(
        audit_generations.as_deref(),
        Some(expected_audit_text.as_str()),
        "expected one audit row per accepted rotation (65) and none for rejected requests"
    );
    let (log_records, emitted_audits) = blackbox::wait::poll_until(
        Duration::from_secs(15),
        Duration::from_millis(50),
        || {
            (
                rotated_records(&own.vm),
                own_admin.value("SELECT count(*)::text FROM vm.key_rotations WHERE emitted"),
            )
        },
        |(records, emitted)| {
            records.len() >= 65
                && emitted
                    .as_deref()
                    .and_then(|count| count.parse::<usize>().ok())
                    .is_some_and(|count| count >= 65)
        },
    );
    assert_eq!(
        log_records.len(),
        65,
        "expected 65 rotation audit log records"
    );
    assert!(
        log_records.iter().all(|record| {
            record["application"] == APP
                && record["by"] == admin.id
                && record["generation"]
                    .as_i64()
                    .is_some_and(|generation| (2..=66).contains(&generation))
        }),
        "unexpected audit log records: {log_records:?}"
    );
    assert_eq!(
        emitted_audits.as_deref(),
        Some("65"),
        "all 65 accepted rotations' audit rows must be marked emitted"
    );
}

#[test]
fn expiry_reports_a_pending_rotation_audit_backlog_before_releasing_the_name() {
    let own = Own::start();
    let db = own.install(APP, &history_standard());
    let admin = administrator();
    direct_rotate_pending_audits(&db, &admin.id, 70);
    let initial_rows = audit_rows_of(&db);
    assert_eq!(initial_rows.len(), 70, "{initial_rows:?}");
    assert!(
        initial_rows.iter().all(|(_, _, emitted)| !*emitted),
        "{initial_rows:?}"
    );
    assert!(
        rotated_records(&own.vm).is_empty(),
        "the program must not know of direct database rotations yet"
    );

    let restarted = stop(own).start();
    let (startup_records, rows, pending) = blackbox::wait::poll_until(
        Duration::from_secs(15),
        Duration::from_millis(50),
        || {
            (
                rotated_records(&restarted.vm),
                audit_rows_of(&db),
                pending_audit_generations(&db),
            )
        },
        |(records, rows, pending)| {
            records.len() >= 64
                && records.iter().any(|record| record["generation"] == 2)
                && rows
                    .iter()
                    .any(|(generation, _, emitted)| *generation == 2 && *emitted)
                && pending.len() <= 6
                && rows.iter().filter(|(_, _, emitted)| *emitted).count() >= 64
        },
    );
    assert_eq!(startup_records.len(), 64, "{startup_records:?}");
    assert_eq!(
        record_generations(&startup_records),
        (2_i64..=65).collect::<Vec<_>>()
    );
    for record in &startup_records {
        assert_eq!(record["application"], APP);
        assert_eq!(record["by"], admin.id);
    }
    assert_eq!(rows.len(), 70, "{rows:?}");
    assert_eq!(pending, (66_i64..=71).collect::<Vec<_>>());

    let application_row = format!("SELECT 1 FROM applications WHERE name={}", literal(APP));
    let old_database = format!(
        "SELECT 1 FROM pg_database WHERE datname={}",
        literal(&db.name)
    );
    admin::delete(&restarted.api(), APP);
    let guard = db.superuser();
    let vm = admin::restart_after_expiry(restarted.vm, APP);
    let platform = admin::platform_sql(&vm);
    let (expiry_records, expiry_rows) = blackbox::wait::poll_until(
        Duration::from_secs(30),
        Duration::from_millis(50),
        || (rotated_records(&vm), audit_rows_of(&db)),
        |(records, rows)| {
            let logged = record_generations(records);
            (66_i64..=71).all(|generation| logged.contains(&generation))
                && rows
                    .iter()
                    .filter(|(generation, _, emitted)| (66..=71).contains(generation) && *emitted)
                    .count()
                    == 6
        },
    );
    assert_eq!(expiry_records.len(), 6, "{expiry_records:?}");
    assert_eq!(
        record_generations(&expiry_records),
        (66_i64..=71).collect::<Vec<_>>()
    );
    for record in &expiry_records {
        assert_eq!(record["application"], APP);
        assert_eq!(record["by"], admin.id);
    }
    assert_eq!(expiry_rows.len(), 70, "{expiry_rows:?}");
    assert!(
        expiry_rows
            .iter()
            .all(|(_, by, emitted)| *emitted && by == &admin.id),
        "{expiry_rows:?}"
    );
    assert!(
        platform.value(&application_row).is_some(),
        "cleanup released the name while the guard kept the own database"
    );
    drop(guard);
    let (released, records_at_release) = blackbox::wait::poll_until(
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            let released = platform.value(&application_row).is_none()
                && platform.value(&old_database).is_none();
            (released, rotated_records(&vm))
        },
        |(released, _)| *released,
    );
    assert!(released, "the expired Application's name was not released");
    assert_eq!(records_at_release.len(), 6, "{records_at_release:?}");
    assert_eq!(
        record_generations(&records_at_release),
        (66_i64..=71).collect::<Vec<_>>()
    );
    for record in &records_at_release {
        assert_eq!(record["application"], APP);
        assert_eq!(record["by"], admin.id);
    }
    let all: Vec<i64> = record_generations(&startup_records)
        .into_iter()
        .chain(record_generations(&records_at_release))
        .collect();
    assert_eq!(all, (2_i64..=71).collect::<Vec<_>>());

    drop(platform);
    let restarted_again = vm.restart();
    assert!(
        rotated_records(&restarted_again).is_empty(),
        "every rotation audit was already emitted before release"
    );
}

#[test]
fn cleanup_audits_a_rotation_committed_after_the_first_drain_before_release() {
    let own = Own::start();
    let db = own.install(APP, &history_standard());
    let admin = administrator();
    direct_rotate_pending_audits(&db, &admin.id, 1);

    let writer = db.superuser();
    writer.batch("BEGIN");
    let late_generation = writer
        .value(&format!(
            "SELECT generation::text FROM vm.rotate_keys({})",
            literal(&admin.id)
        ))
        .unwrap_or_else(|| panic!("expected vm.rotate_keys to answer a generation"));
    assert_eq!(late_generation, "3");
    let visible = audit_rows_of(&db);
    assert_eq!(
        visible,
        vec![(2, admin.id.clone(), false)],
        "the late rotation must still be uncommitted: {visible:?}"
    );

    let application_row = format!("SELECT 1 FROM applications WHERE name={}", literal(APP));
    let old_database = format!(
        "SELECT 1 FROM pg_database WHERE datname={}",
        literal(&db.name)
    );
    admin::delete(&own.api(), APP);
    let vm = admin::restart_after_expiry(own.vm, APP);
    let platform = admin::platform_sql(&vm);
    let (first_drain, drained_rows) = blackbox::wait::poll_until(
        Duration::from_secs(15),
        Duration::from_millis(50),
        || (rotated_records(&vm), audit_rows_of(&db)),
        |(records, rows)| {
            records.iter().any(|record| record["generation"] == 2)
                && rows
                    .iter()
                    .any(|(generation, _, emitted)| *generation == 2 && *emitted)
        },
    );
    assert_eq!(record_generations(&first_drain), vec![2], "{first_drain:?}");
    assert_eq!(first_drain[0]["application"], APP);
    assert_eq!(first_drain[0]["by"], admin.id);
    assert_eq!(
        drained_rows,
        vec![(2, admin.id.clone(), true)],
        "the first cleanup drain must emit and mark generation 2 while generation 3 is uncommitted"
    );
    assert!(
        platform.value(&application_row).is_some(),
        "cleanup released the name while a late rotation was still open"
    );
    assert_api_error(
        &vm.api_as(&installer()).create_application(APP),
        409,
        "name-taken",
    );
    assert_api_error(
        &vm.api_as(&administrator())
            .post(&admin::restoration(APP), &json!({})),
        404,
        "not-found",
    );
    assert!(
        platform.value(&old_database).is_some(),
        "cleanup dropped the own database while a writer was still open"
    );

    writer.batch("COMMIT");
    drop(writer);
    let (released, records_at_release) = blackbox::wait::poll_until(
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            let released = platform.value(&application_row).is_none()
                && platform.value(&old_database).is_none();
            (released, rotated_records(&vm))
        },
        |(released, _)| *released,
    );
    assert!(released, "the expired Application's name was not released");
    assert_eq!(
        record_generations(&records_at_release),
        vec![2, 3],
        "{records_at_release:?}"
    );
    for record in &records_at_release {
        assert_eq!(record["application"], APP);
        assert_eq!(record["by"], admin.id);
    }
    drop(platform);
    let restarted_again = vm.restart();
    assert!(
        rotated_records(&restarted_again).is_empty(),
        "audits were already emitted before release"
    );
}

#[test]
fn a_failed_rotation_audit_mark_keeps_the_name_reserved_until_a_retry_succeeds() {
    let own = Own::start();
    let db = own.install(APP, &history_standard());
    let admin = administrator();
    direct_rotate_pending_audits(&db, &admin.id, 2);
    let application_row = format!("SELECT 1 FROM applications WHERE name={}", literal(APP));
    let old_database = format!(
        "SELECT 1 FROM pg_database WHERE datname={}",
        literal(&db.name)
    );
    let platform_role = platform_role(&db);
    db.superuser().batch(&format!(
        "CREATE SEQUENCE public.fixture_audit_mark_attempts;
         CREATE FUNCTION public.reject_audit_mark() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF OLD.generation = 2 THEN
             PERFORM nextval('public.fixture_audit_mark_attempts');
             RAISE EXCEPTION 'test blocks marking generation 2 emitted';
           END IF;
           RETURN NEW;
         END $$;
         CREATE TRIGGER reject_audit_mark BEFORE UPDATE ON vm.key_rotations
         FOR EACH ROW EXECUTE FUNCTION public.reject_audit_mark();
         GRANT USAGE ON SCHEMA public TO {};
         GRANT USAGE ON SEQUENCE public.fixture_audit_mark_attempts TO {};",
        ident(&platform_role),
        ident(&platform_role),
    ));
    let proof = db.superuser();
    proof.batch(&format!("SET ROLE {}", ident(&platform_role)));
    let proved_attempt = proof.value("SELECT nextval('public.fixture_audit_mark_attempts')::text");
    assert_eq!(
        proved_attempt.as_deref(),
        Some("1"),
        "the fixture's platform role must be able to run nextval for the trigger"
    );
    proof.batch(
        "RESET ROLE;
         ALTER SEQUENCE public.fixture_audit_mark_attempts RESTART;",
    );
    drop(proof);

    let guard = db.superuser();
    admin::delete(&own.api(), APP);
    let vm = admin::restart_after_expiry(own.vm, APP);
    let platform = admin::platform_sql(&vm);
    let observer = db.superuser();
    let (failed_records, failed_rows, failed_attempt) = blackbox::wait::poll_until(
        Duration::from_secs(15),
        Duration::from_millis(50),
        || {
            let attempted =
                observer.value("SELECT is_called::text FROM public.fixture_audit_mark_attempts");
            (rotated_records(&vm), audit_rows_of(&db), attempted)
        },
        |(records, rows, attempted)| {
            records.iter().any(|record| record["generation"] == 2)
                && rows
                    .iter()
                    .any(|(generation, _, emitted)| *generation == 2 && !*emitted)
                && attempted.as_deref() == Some("true")
        },
    );
    assert_eq!(
        failed_attempt.as_deref(),
        Some("true"),
        "the fixture must have attempted and rejected marking generation 2"
    );
    assert!(!failed_records.is_empty(), "{failed_records:?}");
    assert!(
        failed_records
            .iter()
            .all(|record| record["generation"] == 2),
        "a failed mark must stop the turn at generation 2: {failed_records:?}"
    );
    for record in &failed_records {
        assert_eq!(record["application"], APP);
        assert_eq!(record["by"], admin.id);
    }
    assert_eq!(
        failed_rows,
        vec![(2, admin.id.clone(), false), (3, admin.id.clone(), false)],
        "{failed_rows:?}"
    );
    assert!(
        platform.value(&application_row).is_some(),
        "a failed audit mark released the name"
    );
    assert_api_error(
        &vm.api_as(&installer()).create_application(APP),
        409,
        "name-taken",
    );
    assert_api_error(
        &vm.api_as(&administrator())
            .post(&admin::restoration(APP), &json!({})),
        404,
        "not-found",
    );
    assert!(
        platform.value(&old_database).is_some(),
        "a failed audit mark dropped the own database"
    );

    observer.batch(
        "DROP TRIGGER reject_audit_mark ON vm.key_rotations;
         DROP FUNCTION public.reject_audit_mark();
         DROP SEQUENCE public.fixture_audit_mark_attempts;",
    );
    drop(observer);
    let (retry_records, retry_rows) = blackbox::wait::poll_until(
        Duration::from_secs(30),
        Duration::from_millis(50),
        || (rotated_records(&vm), audit_rows_of(&db)),
        |(records, rows)| {
            records
                .iter()
                .filter(|record| record["generation"] == 2)
                .count()
                >= 2
                && records.iter().any(|record| record["generation"] == 3)
                && rows
                    .iter()
                    .any(|(generation, _, emitted)| *generation == 2 && *emitted)
                && rows
                    .iter()
                    .any(|(generation, _, emitted)| *generation == 3 && *emitted)
        },
    );
    assert_eq!(
        retry_rows,
        vec![(2, admin.id.clone(), true), (3, admin.id.clone(), true)],
        "{retry_rows:?}"
    );
    let retry_generations = record_generations(&retry_records);
    assert!(
        retry_generations.len() >= 3,
        "the retried turn must repeat generation 2 and then report generation 3: {retry_records:?}"
    );
    assert_eq!(retry_generations.first().copied(), Some(2));
    assert_eq!(retry_generations.last().copied(), Some(3));
    assert!(
        retry_generations.windows(2).all(|pair| pair[0] <= pair[1]),
        "cleanup must report pending generations in generation order: {retry_generations:?}"
    );
    for record in &retry_records {
        assert_eq!(record["application"], APP);
        assert_eq!(record["by"], admin.id);
    }

    drop(guard);
    let (released, records_at_release) = blackbox::wait::poll_until(
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            let released = platform.value(&application_row).is_none()
                && platform.value(&old_database).is_none();
            (released, rotated_records(&vm))
        },
        |(released, _)| *released,
    );
    assert!(released, "the expired Application's name was not released");
    let generations = record_generations(&records_at_release);
    assert!(
        generations.len() >= 3,
        "the retried turn must repeat generation 2 and then report generation 3: {records_at_release:?}"
    );
    assert_eq!(generations.first().copied(), Some(2));
    assert_eq!(generations.last().copied(), Some(3));
    assert!(
        generations.windows(2).all(|pair| pair[0] <= pair[1]),
        "cleanup must report pending generations in generation order: {generations:?}"
    );
    assert!(generations.contains(&2));
    assert!(generations.contains(&3));
    for record in &records_at_release {
        assert_eq!(record["application"], APP);
        assert_eq!(record["by"], admin.id);
    }
    drop(platform);
    let restarted_again = vm.restart();
    assert!(
        rotated_records(&restarted_again).is_empty(),
        "every committed generation was already emitted before release"
    );
}

#[test]
fn unguarded_expiry_drains_a_backlog_beyond_one_turn_and_retries_a_failed_mark_until_released() {
    let own = Own::start();
    let db = own.install(APP, &history_standard());
    let admin = administrator();
    direct_rotate_pending_audits(&db, &admin.id, 70);
    assert_eq!(read_keys(&db).generation, 71);
    let initial_rows = audit_rows_of(&db);
    assert_eq!(initial_rows.len(), 70, "{initial_rows:?}");
    assert!(
        initial_rows
            .iter()
            .all(|(generation, by, emitted)| (2..=71).contains(generation)
                && by == &admin.id
                && !*emitted),
        "{initial_rows:?}"
    );
    assert!(
        rotated_records(&own.vm).is_empty(),
        "the program must not know of direct database rotations yet"
    );

    let platform_role = platform_role(&db);
    db.superuser().batch(&format!(
        "CREATE SEQUENCE public.fixture_audit_mark_attempts;
         CREATE FUNCTION public.reject_audit_mark() RETURNS trigger LANGUAGE plpgsql AS $$
         BEGIN
           IF OLD.generation >= 66 THEN
             PERFORM nextval('public.fixture_audit_mark_attempts');
             RAISE EXCEPTION 'test blocks marking generation 66 and later emitted';
           END IF;
           RETURN NEW;
         END $$;
         CREATE TRIGGER reject_audit_mark BEFORE UPDATE ON vm.key_rotations
         FOR EACH ROW EXECUTE FUNCTION public.reject_audit_mark();
         GRANT USAGE ON SCHEMA public TO {};
         GRANT USAGE ON SEQUENCE public.fixture_audit_mark_attempts TO {};",
        ident(&platform_role),
        ident(&platform_role),
    ));
    let proof = db.superuser();
    proof.batch(&format!("SET ROLE {}", ident(&platform_role)));
    let proved_attempt = proof.value("SELECT nextval('public.fixture_audit_mark_attempts')::text");
    assert_eq!(
        proved_attempt.as_deref(),
        Some("1"),
        "the fixture's platform role must be able to run nextval for the trigger"
    );
    proof.batch(
        "RESET ROLE;
         ALTER SEQUENCE public.fixture_audit_mark_attempts RESTART;",
    );
    drop(proof);

    let application_row = format!("SELECT 1 FROM applications WHERE name={}", literal(APP));
    let old_database = format!(
        "SELECT 1 FROM pg_database WHERE datname={}",
        literal(&db.name)
    );
    admin::delete(&own.api(), APP);
    let vm = admin::restart_after_expiry(own.vm, APP);
    let platform = admin::platform_sql(&vm);
    // No guard is held: only the failed audit mark keeps the Application row,
    // its name reservation and its own database.
    let (rows, attempts, records) = blackbox::wait::poll_until(
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            (
                audit_rows_of(&db),
                fixture_audit_mark_attempts(&db),
                rotated_records(&vm),
            )
        },
        |(rows, attempts, records)| {
            *attempts >= 1
                && rows
                    .iter()
                    .filter(|(generation, _, emitted)| (2..=65).contains(generation) && *emitted)
                    .count()
                    == 64
                && rows
                    .iter()
                    .filter(|(generation, _, emitted)| (66..=71).contains(generation) && !*emitted)
                    .count()
                    == 6
                && record_generations(records).contains(&66)
        },
    );
    assert!(attempts >= 1, "{attempts}");
    assert_eq!(rows.len(), 70, "{rows:?}");
    assert_eq!(
        rows.iter()
            .filter(|(_, _, emitted)| *emitted)
            .map(|(generation, _, _)| *generation)
            .collect::<Vec<_>>(),
        (2_i64..=65).collect::<Vec<_>>(),
        "the first turn must mark the first 64 pending generations: {rows:?}"
    );
    assert_eq!(
        rows.iter()
            .filter(|(_, _, emitted)| !*emitted)
            .map(|(generation, _, _)| *generation)
            .collect::<Vec<_>>(),
        (66_i64..=71).collect::<Vec<_>>(),
        "{rows:?}"
    );
    assert_eq!(
        pending_audit_generations(&db),
        (66_i64..=71).collect::<Vec<_>>()
    );
    let generations = record_generations(&records);
    assert_eq!(
        &generations[..64],
        &(2_i64..=65).collect::<Vec<_>>()[..],
        "the first 64 logged generations must be in order: {records:?}"
    );
    assert!(
        generations[64..].iter().all(|generation| *generation == 66),
        "nothing past the failed mark may be logged: {records:?}"
    );
    for record in &records {
        assert_eq!(record["application"], APP);
        assert_eq!(record["by"], admin.id);
    }
    assert_no_harness_own_database_sessions(&db, "after the first failed audit mark");
    assert!(
        platform.value(&application_row).is_some(),
        "the failed audit mark released the Application row"
    );
    assert!(
        platform.value(&old_database).is_some(),
        "the failed audit mark dropped the own database"
    );
    assert_api_error(
        &vm.api_as(&installer()).create_application(APP),
        409,
        "name-taken",
    );
    assert_api_error(
        &vm.api_as(&administrator())
            .post(&admin::restoration(APP), &json!({})),
        404,
        "not-found",
    );

    let attempts_before = attempts;
    let gen66_before = generations
        .iter()
        .filter(|generation| **generation == 66)
        .count();
    let (rows, attempts, records) = blackbox::wait::poll_until(
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            (
                audit_rows_of(&db),
                fixture_audit_mark_attempts(&db),
                rotated_records(&vm),
            )
        },
        |(rows, attempts, records)| {
            *attempts > attempts_before
                && record_generations(records)
                    .iter()
                    .filter(|generation| **generation == 66)
                    .count()
                    > gen66_before
                && rows
                    .iter()
                    .filter(|(generation, _, emitted)| (2..=65).contains(generation) && *emitted)
                    .count()
                    == 64
        },
    );
    assert!(
        attempts > attempts_before,
        "cleanup must repeat the failed audit mark: {attempts} attempts after {attempts_before}"
    );
    assert_eq!(rows.len(), 70, "{rows:?}");
    assert_eq!(
        rows.iter()
            .filter(|(_, _, emitted)| *emitted)
            .map(|(generation, _, _)| *generation)
            .collect::<Vec<_>>(),
        (2_i64..=65).collect::<Vec<_>>(),
        "{rows:?}"
    );
    assert_eq!(
        rows.iter()
            .filter(|(_, _, emitted)| !*emitted)
            .map(|(generation, _, _)| *generation)
            .collect::<Vec<_>>(),
        (66_i64..=71).collect::<Vec<_>>(),
        "{rows:?}"
    );
    let generations = record_generations(&records);
    assert_eq!(
        &generations[..64],
        &(2_i64..=65).collect::<Vec<_>>()[..],
        "{records:?}"
    );
    assert!(
        generations[64..].iter().all(|generation| *generation == 66),
        "{records:?}"
    );
    assert!(
        generations
            .iter()
            .filter(|generation| **generation == 66)
            .count()
            > gen66_before,
        "cleanup must repeat generation 66's audit record: {records:?}"
    );
    for record in &records {
        assert_eq!(record["application"], APP);
        assert_eq!(record["by"], admin.id);
    }
    assert_no_harness_own_database_sessions(&db, "after a repeated failed audit mark");
    assert!(
        platform.value(&application_row).is_some(),
        "a repeated failed audit mark released the Application row"
    );
    assert!(
        platform.value(&old_database).is_some(),
        "a repeated failed audit mark dropped the own database"
    );
    assert_api_error(
        &vm.api_as(&installer()).create_application(APP),
        409,
        "name-taken",
    );
    assert_api_error(
        &vm.api_as(&administrator())
            .post(&admin::restoration(APP), &json!({})),
        404,
        "not-found",
    );

    let failed_attempts = fixture_audit_mark_attempts(&db);
    db.superuser().batch(
        "DROP TRIGGER reject_audit_mark ON vm.key_rotations;
         DROP FUNCTION public.reject_audit_mark();
         DROP SEQUENCE public.fixture_audit_mark_attempts;",
    );
    assert!(
        failed_attempts >= 2,
        "expected at least two failed attempts before the retry, got {failed_attempts}"
    );
    let failed = usize::try_from(failed_attempts).unwrap();
    let (released, records_at_release) = blackbox::wait::poll_until(
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            let released = platform.value(&application_row).is_none()
                && platform.value(&old_database).is_none();
            (released, rotated_records(&vm))
        },
        |(released, records)| {
            *released && {
                let generations = record_generations(records);
                (2_i64..=71).all(|generation| generations.contains(&generation))
            }
        },
    );
    assert!(
        released,
        "the expired Application's name and own database were not released after the retry"
    );
    let generations = record_generations(&records_at_release);
    assert!(
        generations.windows(2).all(|pair| pair[0] <= pair[1]),
        "cleanup must deliver every generation in nondecreasing order: {records_at_release:?}"
    );
    assert_eq!(
        generations.len(),
        70 + failed,
        "expected every generation once plus one repeat for each failed attempt: {records_at_release:?}"
    );
    for generation in (2_i64..=71).filter(|generation| *generation != 66) {
        assert_eq!(
            generations
                .iter()
                .filter(|seen| **seen == generation)
                .count(),
            1,
            "generation {generation} must be delivered once: {records_at_release:?}"
        );
    }
    assert_eq!(
        generations
            .iter()
            .filter(|generation| **generation == 66)
            .count(),
        failed + 1,
        "generation 66 must repeat for each failed attempt and once on success: {records_at_release:?}"
    );
    for record in &records_at_release {
        assert_eq!(record["application"], APP);
        assert_eq!(record["by"], admin.id);
    }
    drop(platform);
    let restarted = vm.restart();
    assert!(
        rotated_records(&restarted).is_empty(),
        "every committed generation was already emitted before release"
    );
    admin::create_when_free(|| restarted.api_as(&installer()).create_application(APP));
}

#[test]
fn pre_form_ten_expired_database_without_rotation_table_retires_and_frees_the_name() {
    let own = Own::start();
    let db = own.install(APP, &history_standard());
    assert_form(&db, CURRENT_FORM);
    let old_db_name = db.name.clone();
    let platform = admin::platform_sql(&own.vm);
    admin::delete(&own.api(), APP);
    let stopped = admin::stop_and_expire(own.vm, APP);
    assert_eq!(
        platform
            .value("UPDATE own_databases SET form = 9 WHERE ready RETURNING form")
            .as_deref(),
        Some("9"),
        "the fixture must mark the expired own database as an earlier form"
    );
    db.superuser().batch("DROP TABLE vm.key_rotations");
    assert_eq!(
        db.superuser()
            .value("SELECT to_regclass('vm.key_rotations')::text"),
        None,
        "the earlier database fixture must have no rotation audit table"
    );
    let vm = stopped.start();
    let application_row = format!("SELECT 1 FROM applications WHERE name={}", literal(APP));
    let old_database = format!(
        "SELECT 1 FROM pg_database WHERE datname={}",
        literal(&old_db_name)
    );
    let (released, records) = blackbox::wait::poll_until(
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            let released = platform.value(&application_row).is_none()
                && platform.value(&old_database).is_none();
            (released, rotated_records(&vm))
        },
        |(released, _)| *released,
    );
    assert!(
        released,
        "an earlier-form expired own database without rotation audit must retire and release its name"
    );
    assert!(
        records.is_empty(),
        "an earlier database has no rotation audits to report: {records:?}"
    );
    drop(platform);
    let restarted = vm.restart();
    assert!(
        rotated_records(&restarted).is_empty(),
        "retiring an earlier database must not report rotation audits after restart"
    );
    admin::create_when_free(|| restarted.api_as(&installer()).create_application(APP));
}

#[test]
fn form_ten_expired_database_missing_rotation_table_keeps_the_name_and_database_reserved() {
    let own = Own::start();
    let db = own.install(APP, &history_standard());
    assert_form(&db, CURRENT_FORM);
    let platform = admin::platform_sql(&own.vm);
    admin::delete(&own.api(), APP);
    let stopped = admin::stop_and_expire(own.vm, APP);
    db.superuser().batch("DROP TABLE vm.key_rotations");
    assert_eq!(
        db.superuser()
            .value("SELECT to_regclass('vm.key_rotations')::text"),
        None,
        "the form 10 fixture must have no rotation audit table"
    );
    assert_eq!(
        platform
            .value("SELECT form::text FROM own_databases WHERE ready")
            .as_deref(),
        Some("10"),
        "the fixture must still be a ready form 10 database"
    );
    let vm = stopped.start();
    let application_row = format!("SELECT 1 FROM applications WHERE name={}", literal(APP));
    let old_database = format!(
        "SELECT 1 FROM pg_database WHERE datname={}",
        literal(&db.name)
    );
    blackbox::wait::rounds(8, Duration::from_millis(250), |round| {
        assert_no_harness_own_database_sessions(&db, &format!("round {round}"));
        assert!(
            platform.value(&application_row).is_some(),
            "round {round}: a missing rotation audit table released the Application row"
        );
        assert!(
            platform.value(&old_database).is_some(),
            "round {round}: a missing rotation audit table dropped the own database"
        );
        assert_api_error(
            &vm.api_as(&installer()).create_application(APP),
            409,
            "name-taken",
        );
        assert_api_error(
            &vm.api_as(&administrator())
                .post(&admin::restoration(APP), &json!({})),
            404,
            "not-found",
        );
    });
    assert!(
        rotated_records(&vm).is_empty(),
        "a missing rotation audit table must not report rotation audits"
    );
    drop(platform);
}

#[test]
fn retirement_turn_drains_49_pending_rotation_audits_with_at_most_four_batch_reads() {
    let postgres = PrivatePostgres::start().expect("a Postgres of the test's own");
    let name = format!("vm_retire_bound_{}", token());
    let platform = Platform::on(&postgres, &name);
    let own = Own::start_with(&VmOptions::new().platform(&platform));
    own.create(APP);
    own.send_ok(APP, &history_standard());
    let admin = administrator();
    let state = Sql::connect(platform.url()).expect("the harness's platform connection");
    let login_role = state
        .value("SELECT current_user::text")
        .expect("the harness's platform login");
    let db_name = state
        .value(&format!(
            "SELECT datname FROM pg_database WHERE shobj_description(oid, 'pg_database') = {}",
            literal(&comment_of(APP))
        ))
        .expect("the Application's own database");

    admin::delete(&own.api(), APP);
    let stopped = admin::stop_and_expire(own.vm, APP);

    let own_sql = Sql::connect(&postgres.url(&db_name))
        .unwrap_or_else(|error| panic!("cannot reach the stopped own database: {error}"));
    direct_rotate_pending_audits_on(&own_sql, &admin.id, 49);
    assert_eq!(
        own_sql
            .value("SELECT generation::text FROM vm.keys")
            .as_deref(),
        Some("50")
    );
    let pending = own_sql
        .value("SELECT count(*)::text FROM vm.key_rotations WHERE NOT emitted")
        .unwrap_or_else(|| panic!("expected a pending rotation audit count"));
    assert_eq!(pending, "49", "expected 49 pending rotation audits");
    drop(own_sql);
    let sessions = blackbox::wait::poll_until(
        Duration::from_secs(5),
        Duration::from_millis(25),
        || {
            state.value(&format!(
                "SELECT count(*)::text FROM pg_stat_activity
                  WHERE datname = {} AND pid <> pg_backend_pid()",
                literal(&db_name)
            ))
        },
        |count| count.as_deref() == Some("0"),
    );
    assert_eq!(
        sessions.as_deref(),
        Some("0"),
        "expected no harness session open on the stopped own database"
    );

    log_everything(&postgres);
    let vm = stopped.start();
    let (released, records, drop_seen) = blackbox::wait::poll_until(
        Duration::from_secs(30),
        Duration::from_millis(50),
        || {
            let released = state
                .value(&format!(
                    "SELECT 1 FROM applications WHERE name = {}",
                    literal(APP)
                ))
                .is_none()
                && state
                    .value(&format!(
                        "SELECT 1 FROM pg_database WHERE datname = {}",
                        literal(&db_name)
                    ))
                    .is_none();
            let records = rotated_records(&vm);
            let drop_seen = entries(&postgres)
                .iter()
                .any(|entry| is_drop_database_of(entry, &db_name));
            (released, records, drop_seen)
        },
        |(released, records, drop_seen)| *released && records.len() >= 49 && *drop_seen,
    );
    assert!(released, "the expired Application's name was not released");
    assert!(
        drop_seen,
        "expected a DROP DATABASE statement for the retired own database in the server log"
    );
    assert_eq!(records.len(), 49, "{records:?}");
    assert_eq!(
        record_generations(&records),
        (2_i64..=50).collect::<Vec<_>>()
    );
    for record in &records {
        assert_eq!(record["application"], APP);
        assert_eq!(record["by"], admin.id);
    }

    let all_entries = entries(&postgres);
    let drop_positions: Vec<usize> = all_entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| is_drop_database_of(entry, &db_name))
        .map(|(position, _)| position)
        .collect();
    assert_eq!(
        drop_positions.len(),
        1,
        "expected exactly one DROP DATABASE statement for {db_name} in the server log"
    );
    let drop_at = drop_positions[0];
    // The retirement connection authenticates as the installation login and
    // only sets role to the own database's platform role, so the server log's
    // `user=` prefix names the login.
    let sent = sent_by(&all_entries[..drop_at], &db_name, &login_role);
    let batch_reads: Vec<_> = sent
        .iter()
        .filter(|statement| is_rotation_audit_batch(&statement.sql))
        .collect();
    // 49 pending records require four reads of at most 16; an ordinary startup
    // drain (four reads) plus the retirement turn (at least one read) would
    // exceed the contract's four-read bound.
    assert_eq!(
        batch_reads.len(),
        4,
        "expected exactly 4 rotation audit batch SELECTs in the one retirement turn for 49 pending records as login {login_role} on {db_name}, got {}: {batch_reads:#?}",
        batch_reads.len()
    );
}
