//! Rotating the Change history identity keys (CONTRACT.md, "Rotating the
//! Change history identity keys"; ADR 0051).

use std::time::Duration;

use blackbox::changed_outside::stop;
use blackbox::history::{
    APP, NO_IDENTITY, attempt, base64, from_hex, history, history_standard, identity_now,
    session_as, table_rows,
};
use blackbox::out_of_reach::capture_triggers;
use blackbox::own_database::{Own, OwnDatabase, assert_ok, ident, literal, own_execute, own_query};
use blackbox::people::{administrator, alice};
use blackbox::transactions::{Target, Txs, begin, commit, execute_in, insert_marker, sleep, step};
use blackbox::{Response, Vm, assert_api_error};
use serde_json::{Value, json};

struct Keys {
    generation: i64,
    k1: String,
    k2: String,
}

fn read_keys(db: &OwnDatabase) -> Keys {
    let rows = db.rows(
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

fn rotate_as_admin(vm: &Vm, application: &str, body: Option<&str>) -> Response {
    let api = vm.api_as(&administrator());
    let path = format!("/v1/applications/{application}/history-keys/rotate");
    match body {
        Some(body) => api.post_raw(&path, body),
        None => api.request(&path).method("POST").send(),
    }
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

fn assert_old_ctx_refused(db: &OwnDatabase, ctx: &str) {
    let sql = session_as(db, Some(&db.runtime));
    sql.batch("BEGIN");
    let set = attempt(
        &sql,
        &format!("SELECT set_config('vm.ctx', {}, true)", literal(ctx)),
    );
    assert!(
        set.is_ok(),
        "expected setting old vm.ctx to succeed, got {set:?}"
    );
    let identity = identity_now(&sql);
    assert!(
        matches!(&identity, Err(error) if error.code == NO_IDENTITY),
        "expected old vm.ctx in a new transaction to fail with {NO_IDENTITY}, got {identity:?}"
    );
    let write = attempt(&sql, "INSERT INTO things (title) VALUES ('old ctx replay')");
    assert!(
        matches!(&write, Err(error) if error.code == NO_IDENTITY),
        "expected a write with old vm.ctx to fail with {NO_IDENTITY}, got {write:?}"
    );
    sql.batch("ROLLBACK");
}

fn rotation_in_open_transaction(
    t: &Txs,
    rotations: usize,
    before: &str,
    after: &str,
) -> (Response, Vec<Value>, Vec<Value>) {
    let steps = [
        begin(Target::Own("user"), "write", "t"),
        execute_in("t", &insert_marker(Target::Own("user"), before)),
        sleep(1500),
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
        let still_open = own_sql.value(&idle).unwrap_or_default();
        assert_eq!(
            still_open, "1",
            "rotation must finish while the transaction is still open"
        );
        let (response, answers) = handle
            .join()
            .unwrap_or_else(|_| panic!("the transaction request thread failed"));
        (response, answers, rotated)
    })
}

fn assert_transaction_committed(
    t: &Txs,
    response: &Response,
    answers: &[Value],
    markers: [&str; 2],
) {
    assert_eq!(answers.len(), 5, "{answers:?}");
    for index in [0, 1, 3, 4] {
        assert!(
            answers[index]["ok"].is_object(),
            "expected step {index} to run, got {}",
            answers[index]
        );
    }
    assert_eq!(answers[2]["slept"], json!(1500), "{}", answers[2]);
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
    for (response, context) in forbidden {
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
