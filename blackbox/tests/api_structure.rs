//! `GET /v1/resources/<name>/structure` (CONTRACT.md, "Pulling a Resource's
//! structure": "The structure login", "On the platform's API", "What is in
//! the structure"; ticket "Pull a Resource's structure as a typed Drizzle
//! definition": a Builder whose Grant is structure-only can pull, one with
//! no Grant is refused with a message that names whom to ask and says not
//! to build against the Resource; a Resource can be registered with an
//! optional structure login; a column type the puller cannot express is
//! reported, not silently dropped).
//!
//! The answer's fields, who may pull, the refusals and failures with what
//! each says, the Operation log entry of every pull, the structure login
//! kept out of every answer and log record, and the limits.

use std::time::{Duration, Instant};

use blackbox::holders::{Holder, through_key};
use blackbox::http::keys_of;
use blackbox::people::{administrator, nora, rita, sam, will};
use blackbox::postgres::{Platform, PrivatePostgres};
use blackbox::scenario::{CONTACT, READERS, Scenario, resource_body};
use blackbox::sql::Sql;
use blackbox::structure::{
    FIRST_LINE, STOCK, Stock, UNSUPPORTED, assert_fingerprint, assert_no_grant_error,
    body_with_structure, pull, second_line, structure_login,
};
use blackbox::wait;
use blackbox::{Response, User, VmOptions, assert_api_error};
use serde_json::{Value, json};

/// The statements the shared database received from these roles.
fn statements_from(stock: &Stock, roles: &[&str]) -> Vec<String> {
    stock
        .db()
        .statements_by_login()
        .into_iter()
        .filter(|(by, _)| roles.contains(&by.as_str()))
        .map(|(_, entry)| entry)
        .collect()
}

/// The Operation log entries of the request this answers.
fn entries_of(scenario: &Scenario, response: &Response) -> Vec<Value> {
    scenario.entries_of(response)
}

/// Fails unless `entry` is the Operation log entry of a pull CONTRACT.md
/// describes: `operation` `structure`, `application` and `version` null,
/// `request` and `user` the request's, `resource`, `statement` and `rows`
/// null, this outcome, reason and error.
fn assert_pull_entry(
    entry: &Value,
    response: &Response,
    user: &User,
    resource: &str,
    outcome: &str,
    reason: Option<&str>,
    error: Option<&str>,
) {
    let context = format!("the Operation log entry of the pull {}", response.request());
    assert!(
        entry["id"].is_u64(),
        "{context}: expected a numeric `id`, got {entry}"
    );
    blackbox::api::assert_recent_rfc3339(&entry["time"], 120, &context);
    let want = json!({
        "operation": "structure",
        "application": null,
        "version": null,
        "request": response.request_id(),
        "user": user.id,
        "resource": resource,
        "statement": null,
        "outcome": outcome,
        "reason": reason,
        "error": error,
        "rows": null,
    });
    for (key, value) in want.as_object().unwrap() {
        let got = entry.get(key).unwrap_or(&Value::Null);
        assert_eq!(
            got, value,
            "{context}: expected `{key}` {value}, got the entry {entry}"
        );
    }
}

#[test]
fn the_answer_holds_the_resource_its_fingerprint_the_users_access_the_definition_and_what_is_unsupported()
 {
    let stock = Stock::ready();
    let answer = stock.pull_ok(&rita().in_groups(&[READERS]), STOCK);
    assert_eq!(
        keys_of(&answer),
        [
            "contact",
            "fingerprint",
            "hidden",
            "kind",
            "resource",
            "schema_ts",
            "standin_sql",
            "unsupported",
            "your_access"
        ],
        "expected exactly the fields of CONTRACT.md (with `standin_sql` and `contact` since the ticket on the local loop, and `kind` since Storage), got {answer}"
    );
    assert_eq!(answer["resource"], json!(STOCK));
    assert_eq!(answer["your_access"], json!("read"));
    assert_fingerprint(&answer["fingerprint"], "the pull's fingerprint");
    let schema_ts = answer["schema_ts"].as_str().unwrap();
    let mut lines = schema_ts.lines();
    assert_eq!(lines.next(), Some(FIRST_LINE), "{schema_ts}");
    assert_eq!(
        lines.next().map(str::to_owned),
        Some(second_line(STOCK, answer["fingerprint"].as_str().unwrap())),
        "expected the second line to name the Resource and the fingerprint answered, got\n{schema_ts}"
    );

    let unsupported = answer["unsupported"].as_array().unwrap();
    for column in unsupported {
        assert_eq!(
            keys_of(column),
            ["column", "schema", "table", "type"],
            "expected each unsupported column as {{ schema, table, column, type }}, got {column}"
        );
    }
    let mut got: Vec<(String, String, String)> = unsupported
        .iter()
        .map(|c| {
            (
                c["schema"].as_str().unwrap_or_default().to_owned(),
                c["table"].as_str().unwrap_or_default().to_owned(),
                c["column"].as_str().unwrap_or_default().to_owned(),
            )
        })
        .collect();
    got.sort();
    let want: Vec<(String, String, String)> = UNSUPPORTED
        .iter()
        .map(|(s, t, c, _)| ((*s).to_owned(), (*t).to_owned(), (*c).to_owned()))
        .collect();
    assert_eq!(
        got, want,
        "expected exactly the columns of a type the puller cannot express to be listed, got {}",
        answer["unsupported"]
    );
    for (_, table, column, type_word) in UNSUPPORTED {
        let listed = unsupported
            .iter()
            .find(|c| c["table"] == json!(table) && c["column"] == json!(column))
            .unwrap();
        assert!(
            listed["type"].as_str() == Some(type_word),
            "expected the type of {table}.{column} as Postgres prints it with nothing on the search path ({type_word}), got {listed}"
        );
        assert!(
            schema_ts.contains(&format!("\"{column}\"")),
            "expected the unsupported column {table}.{column} in the definition all the same, not dropped:\n{schema_ts}"
        );
    }
}

#[test]
fn a_grant_at_any_level_allows_the_pull_and_says_the_level() {
    let stock = Stock::start();
    stock.register(STOCK);
    for (group, level) in [
        ("viewers", "structure"),
        ("readers", "read"),
        ("writers", "write"),
    ] {
        stock.scenario.grant(STOCK, group, level);
    }
    let mut seen: Vec<Value> = Vec::new();
    for (user, level) in [
        (sam().in_groups(&["viewers"]), "structure"),
        (rita().in_groups(&["readers"]), "read"),
        (will().in_groups(&["writers", "viewers"]), "write"),
    ] {
        let answer = stock.pull_ok(&user, STOCK);
        assert_eq!(
            answer["your_access"],
            json!(level),
            "expected `your_access` to be {:?}'s highest level, got {answer}",
            user.id
        );
        seen.push(answer);
    }
    for answer in &seen[1..] {
        assert_eq!(answer["fingerprint"], seen[0]["fingerprint"]);
        assert_eq!(
            answer["schema_ts"], seen[0]["schema_ts"],
            "expected the same definition whatever the level"
        );
    }
}

#[test]
fn without_a_grant_the_pull_is_refused_with_whom_to_ask_and_nothing_is_sent() {
    let stock = Stock::start();
    stock.register(STOCK);
    stock.scenario.grant(STOCK, READERS, "read");
    // What the registration made the shared database see: the connections
    // and the probe of `pg_catalog`, and nothing else.
    let roles = [
        stock.structure.role.as_str(),
        stock.db().reader.role.as_str(),
        stock.db().writer.role.as_str(),
    ];
    let registered = statements_from(&stock, &roles);
    for statement in &registered {
        for table in ["incidents", "kinds", "notes", "staff_only"] {
            assert!(
                !statement.contains(table),
                "expected the registration to send only the probe, found {table:?} in {statement}"
            );
        }
    }
    let refused = stock.pull(&nora().in_groups(&["elsewhere"]), STOCK);
    assert_api_error(&refused, 403, "no-grant");
    let body = refused.json();
    assert_no_grant_error(&body, STOCK, "a pull with no Grant");
    assert_eq!(
        keys_of(&body["error"]),
        ["contact", "message", "reason", "resource"],
        "expected `resource` and `contact` beside `reason` and `message`, got {body}"
    );
    std::thread::sleep(Duration::from_millis(300));
    let sent = statements_from(&stock, &roles);
    assert_eq!(
        sent,
        registered,
        "expected nothing more sent to the shared database for a refused pull than the registration's own, but its server log shows:\n{}",
        sent.join("\n")
    );
}

#[test]
fn a_resource_that_does_not_exist_is_not_found() {
    let stock = Stock::ready();
    assert_api_error(
        &stock.pull(&rita().in_groups(&[READERS]), "nothing_here"),
        404,
        "not-found",
    );
    assert_api_error(
        &stock.pull(&administrator(), "nothing_here"),
        404,
        "not-found",
    );
}

#[test]
fn a_database_that_cannot_be_reached_or_refuses_the_login_is_structure_unavailable() {
    let stock = Stock::start();
    let db = stock.db();
    // Registered while they connect (a registration whose login cannot
    // connect is `422`), then made unusable at the shared database: a
    // database dropped, a password changed.
    let admin = stock.scenario.admin();
    let gone = blackbox::shared_database::SharedDatabase::create();
    let gone_structure = blackbox::resources::login_holding_nothing(&gone);
    admin
        .create_resource(&body_with_structure("nodb", &gone, &gone_structure))
        .expect_status(201);
    let missing_database = gone.name().to_owned();
    let gone_too = blackbox::shared_database::SharedDatabase::create();
    let gone_too_structure = blackbox::resources::login_holding_nothing(&gone_too);
    admin
        .create_resource(&body_with_structure(
            "closed",
            &gone_too,
            &gone_too_structure,
        ))
        .expect_status(201);
    let structure = blackbox::resources::login_holding_nothing(db);
    admin
        .create_resource(&body_with_structure("wrongpw", db, &structure))
        .expect_status(201);
    let own = blackbox::resources::reader_of_its_own(db);
    admin
        .create_resource(&blackbox::resources::body(
            "wrongread",
            &blackbox::resources::connection(db, &own, None, None),
        ))
        .expect_status(201);
    blackbox::resources::drop_database(&gone);
    blackbox::resources::drop_database(&gone_too);
    blackbox::resources::change_password(db, &structure);
    blackbox::resources::change_password(db, &own);
    let wrong_password = structure.password().to_owned();
    for name in ["nodb", "wrongpw", "wrongread", "closed"] {
        stock.scenario.grant(name, READERS, "structure");
    }
    let mut markers = stock.markers();
    markers.push(("a database that does not exist", missing_database));
    markers.push(("a wrong password", wrong_password));
    for name in ["nodb", "wrongpw", "wrongread", "closed"] {
        let answer = stock.pull(&rita().in_groups(&[READERS]), name);
        assert_api_error(&answer, 503, "structure-unavailable");
        let text = answer.describe();
        for (what, marker) in &markers {
            assert!(
                !text.contains(marker.as_str()),
                "expected nothing about the connection in the answer for {name:?}, found {what}:\n{text}"
            );
        }
        assert!(
            !blackbox::shared_database::find_port(&text, db.port()),
            "expected the port in no answer, got\n{text}"
        );
        let entries = entries_of(&stock.scenario, &answer);
        assert_eq!(entries.len(), 1, "{entries:?}");
        assert_pull_entry(
            &entries[0],
            &answer,
            &rita().in_groups(&[READERS]),
            name,
            "failed",
            None,
            Some("unavailable"),
        );
    }
}

#[test]
fn every_pull_allowed_refused_or_failed_has_one_operation_log_entry() {
    let stock = Stock::ready();
    blackbox::resources::register_gone(&stock.scenario, "gone");
    stock.scenario.grant("gone", READERS, "read");

    let allowed = stock.pull(&rita().in_groups(&[READERS]), STOCK);
    allowed.expect_status(200);
    let refused = stock.pull(&nora().in_groups(&["elsewhere"]), STOCK);
    assert_api_error(&refused, 403, "no-grant");
    let failed = stock.pull(&rita().in_groups(&[READERS]), "gone");
    assert_api_error(&failed, 503, "structure-unavailable");

    for (response, user, resource, outcome, reason, error) in [
        (
            &allowed,
            rita().in_groups(&[READERS]),
            STOCK,
            "allowed",
            None,
            None,
        ),
        (
            &refused,
            nora().in_groups(&["elsewhere"]),
            STOCK,
            "refused",
            Some("no-grant"),
            None,
        ),
        (
            &failed,
            rita().in_groups(&[READERS]),
            "gone",
            "failed",
            None,
            Some("unavailable"),
        ),
    ] {
        let entries = entries_of(&stock.scenario, response);
        assert_eq!(
            entries.len(),
            1,
            "expected exactly one Operation log entry for the {outcome} pull, got {entries:?}"
        );
        assert_pull_entry(
            &entries[0],
            response,
            &user,
            resource,
            outcome,
            reason,
            error,
        );
    }
    // A pull of a Resource that does not exist is no operation on one.
    let none = stock.pull(&rita().in_groups(&[READERS]), "nothing_here");
    assert_api_error(&none, 404, "not-found");
}

#[test]
fn the_structure_login_is_in_no_answer_and_no_log_record() {
    let stock = Stock::start();
    let admin = stock.scenario.admin();
    let mut answers: Vec<Response> = Vec::new();
    answers.push(admin.create_resource(&body_with_structure(STOCK, stock.db(), &stock.structure)));
    answers[0].expect_status(201);
    stock.scenario.grant(STOCK, READERS, "structure");
    // A structure login registered while it works, whose password is then
    // changed at the shared database (a wrong one is `422` now).
    let wrong_login = blackbox::resources::login_holding_nothing(stock.db());
    answers.push(admin.create_resource(&body_with_structure("wrongpw", stock.db(), &wrong_login)));
    answers[1].expect_status(201);
    blackbox::resources::change_password(stock.db(), &wrong_login);
    stock.scenario.grant("wrongpw", READERS, "structure");
    // Refused bodies with the structure login in them.
    answers.push(admin.create_resource(&body_with_structure(STOCK, stock.db(), &stock.structure)));
    answers.push(
        stock
            .scenario
            .vm
            .api_as(&rita().in_groups(&[READERS]))
            .create_resource(&body_with_structure("other", stock.db(), &stock.structure)),
    );
    let mut bad = body_with_structure("bad", stock.db(), &stock.structure);
    bad["connection"]["structure"]["password"] = json!(42);
    answers.push(admin.create_resource(&bad));
    answers.push(admin.get_resource(STOCK));
    answers.push(admin.list_resources());
    answers.push(stock.pull(&rita().in_groups(&[READERS]), STOCK));
    answers.push(stock.pull(&rita().in_groups(&[READERS]), "wrongpw"));
    answers.push(stock.pull(&nora().in_groups(&["elsewhere"]), STOCK));
    answers.push(admin.operation_log(None));
    answers[7].expect_status(200);

    let mut texts: Vec<(String, String)> = answers
        .iter()
        .map(|a| (format!("the answer to {}", a.request()), a.describe()))
        .collect();
    texts.extend(
        stock
            .scenario
            .vm
            .lines()
            .into_iter()
            .map(|l| ("the program's log".to_owned(), l.raw)),
    );
    let mut found = Vec::new();
    let mut markers = stock.markers();
    markers.push((
        "the password of a structure login",
        wrong_login.password().to_owned(),
    ));
    for (whence, text) in &texts {
        for (what, marker) in &markers {
            if text.contains(marker.as_str()) {
                found.push(format!("{what} in {whence}:\n    {text}"));
            }
        }
    }
    assert!(
        found.is_empty(),
        "expected no answer and no log record to hold any part of a Resource's connection, the structure login included, but:\n{}",
        found.join("\n")
    );
}

#[test]
fn a_structure_login_of_the_wrong_shape_is_malformed() {
    let stock = Stock::start();
    let admin = stock.scenario.admin();
    for (name, structure) in [
        ("text", json!("not a login")),
        ("norole", json!({ "password": "x" })),
        ("nopassword", json!({ "role": "x" })),
        ("numbers", json!({ "role": 1, "password": 2 })),
    ] {
        let mut body = body_with_structure(name, stock.db(), &stock.structure);
        body["connection"]["structure"] = structure.clone();
        assert_api_error(&admin.create_resource(&body), 400, "malformed");
        assert_api_error(&admin.get_resource(name), 404, "not-found");
    }
    // It is optional: a Resource without one is registered as before.
    stock.register_without_structure("plain");
    // And `null` is the same as none.
    let mut body = body_with_structure("nulled", stock.db(), &stock.structure);
    body["connection"]["structure"] = Value::Null;
    admin.create_resource(&body).expect_status(201);
}

#[test]
fn when_the_entry_cannot_be_written_the_pull_is_unavailable_and_nothing_is_sent() {
    let mut platform_postgres = PrivatePostgres::start().unwrap();
    let platform = Platform::on(&platform_postgres, "vm_platform_pull_log_unavailable");
    let scenario = Scenario::start_with(&VmOptions::new().platform(&platform));
    let structure = blackbox::structure::build_stock(&scenario.db, &blackbox::structure::IN_ORDER);
    scenario.register_body(STOCK, &body_with_structure(STOCK, &scenario.db, &structure));
    scenario.grant(STOCK, READERS, "read");
    let sent_by = |scenario: &Scenario| -> Vec<String> {
        scenario
            .db
            .statements_by_login()
            .into_iter()
            .filter(|(by, _)| {
                [
                    &structure.role,
                    &scenario.db.reader.role,
                    &scenario.db.writer.role,
                ]
                .contains(&by)
            })
            .map(|(_, e)| e)
            .collect()
    };
    // The registration's own: the connections and the probe.
    let registered = sent_by(&scenario);
    platform_postgres.stop();
    let answer = pull(&scenario.vm.api_as(&rita().in_groups(&[READERS])), STOCK);
    assert_api_error(&answer, 503, "unavailable");
    std::thread::sleep(Duration::from_millis(300));
    let sent = sent_by(&scenario);
    assert_eq!(
        sent,
        registered,
        "expected nothing more sent to the shared database when the Operation log entry cannot be written, but:\n{}",
        sent.join("\n")
    );
}

#[test]
fn a_structure_larger_than_4_mib_is_structure_too_large() {
    let stock = Stock::start();
    // 48 tables of 1600 columns with names of 60 characters: more than
    // 4 MiB of catalogs, and of definition, whichever is measured; the read
    // login holds a privilege on each, or they would not be listed.
    let superuser = stock.db().superuser();
    for t in 0..48 {
        let columns: Vec<String> = (0..1600)
            .map(|c| format!("c{c:04}_{}", "x".repeat(54)))
            .map(|name| format!("{name} text"))
            .collect();
        superuser.batch(&format!(
            "CREATE TABLE wide_{t:02}_{name} ({columns}); GRANT SELECT ON wide_{t:02}_{name} TO {reader}",
            name = "w".repeat(40),
            columns = columns.join(", "),
            reader = stock.db().reader.role
        ));
    }
    stock.register(STOCK);
    stock.scenario.grant(STOCK, READERS, "structure");
    let answer = stock.pull(&rita().in_groups(&[READERS]), STOCK);
    assert_api_error(&answer, 422, "structure-too-large");
    let entries = entries_of(&stock.scenario, &answer);
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_pull_entry(
        &entries[0],
        &answer,
        &rita().in_groups(&[READERS]),
        STOCK,
        "failed",
        None,
        Some("bytes"),
    );
}

#[test]
fn a_pull_that_does_not_answer_within_10_seconds_is_structure_unavailable() {
    let stock = Stock::ready();
    // The harness's superuser holds the catalog of constraints locked: a
    // pull that reads keys waits.
    let holder = Sql::connect(&stock.db().server().url(stock.db().name())).unwrap();
    holder.batch("BEGIN; LOCK TABLE pg_catalog.pg_constraint IN ACCESS EXCLUSIVE MODE");
    let began = Instant::now();
    let answer = stock.pull(&rita().in_groups(&[READERS]), STOCK);
    let took = began.elapsed();
    holder.batch("ROLLBACK");
    assert_api_error(&answer, 503, "structure-unavailable");
    assert!(
        took >= Duration::from_secs(9) && took < Duration::from_secs(20),
        "expected the pull to be ended at its 10 seconds, it took {took:?}"
    );
    let entries = entries_of(&stock.scenario, &answer);
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_pull_entry(
        &entries[0],
        &answer,
        &rita().in_groups(&[READERS]),
        STOCK,
        "failed",
        None,
        Some("time"),
    );
    // Once the lock is gone, the next pull answers.
    stock.pull_ok(&rita().in_groups(&[READERS]), STOCK);
}

#[test]
fn every_kind_of_relation_of_every_schema_but_postgress_own_is_in_the_structure() {
    let stock = Stock::ready();
    let answer = stock.pull_ok(&rita().in_groups(&[READERS]), STOCK);
    let ts = answer["schema_ts"].as_str().unwrap();
    for (what, needle) in [
        ("an ordinary table", "pgTable(\"sites\""),
        ("a table of another schema", "crmSchema.table(\"accounts\""),
        ("a partitioned table", "pgTable(\"readings\""),
        ("a view", "pgView(\"open_items\""),
        ("a materialized view", "pgMaterializedView(\"site_totals\""),
        ("the other schema", "pgSchema(\"crm\")"),
        ("an enum", "pgEnum(\"status\""),
        ("an enum of another schema", "crmSchema.enum(\"tier\""),
        (
            "a table of the shared database's own setup",
            "pgTable(\"incidents\"",
        ),
    ] {
        assert!(
            ts.contains(needle),
            "expected {what} in the definition ({needle}), got\n{ts}"
        );
    }
    for (what, needle) in [
        (
            "a table no login of the Resource reaches (counted in `hidden`)",
            "restricted",
        ),
        ("a partition", "readings_2025"),
        ("a partition", "readings_2026"),
        ("Postgres's own schema", "pg_catalog"),
        ("Postgres's own schema", "information_schema"),
        ("a table of Postgres's own", "pg_class"),
        ("a value from a row", "North depot"),
        ("a value from a row", stock.db().row_marker.as_str()),
        ("whom to ask", CONTACT),
    ] {
        assert!(
            !ts.contains(needle),
            "expected no {what} ({needle}) in the definition, got\n{ts}"
        );
    }
    assert_eq!(
        answer["hidden"],
        json!(1),
        "expected `hidden` to count `restricted`, which neither the read nor the write login holds a privilege on, and nothing else (partitions are not counted), got {answer}"
    );
    let views = ts.matches(".existing()").count();
    assert!(
        views >= 2,
        "expected the view and the materialized view as `.existing()`, got\n{ts}"
    );
}

#[test]
fn a_resource_registered_with_a_structure_login_of_its_own_answers_its_registration() {
    // The registration's answer is the same object as before: nothing of
    // the structure login in it.
    let scenario = Scenario::start();
    let login = structure_login(&scenario.db);
    let body = body_with_structure(STOCK, &scenario.db, &login);
    let created = scenario.register_body(STOCK, &body);
    assert_eq!(
        keys_of(&created),
        [
            "contact",
            "created_at",
            "created_by",
            "description",
            "kind",
            "name",
            "owner",
            "warnings"
        ],
        "{created}"
    );
}

/// The sessions of `role` connected to `database` as (all, waiting on a
/// lock), seen from a connection to the instance's `postgres` database
/// (opened before the lock: a new connection to the locked database would
/// wait on it too).
fn sessions(observer: &Sql, database: &str, role: &str) -> (usize, usize) {
    let row = observer.batch(&format!(
        "SELECT count(*), count(*) FILTER (WHERE wait_event_type = 'Lock') FROM pg_stat_activity
          WHERE datname = '{database}' AND usename = '{role}'"
    ));
    let n = |i: usize| {
        row.first()
            .and_then(|r| r.get(i).cloned().flatten())
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
    };
    (n(0), n(1))
}

const VIEWERS: &str = "viewers";

#[test]
fn disconnected_pulls_settle_their_started_entries_and_both_places_can_be_used_again() {
    use blackbox::body::{Framing, Raw};

    let stock = Stock::start();
    stock.register_without_structure(STOCK);
    stock.scenario.grant(STOCK, READERS, "read");
    let user = rita().in_groups(&[READERS]);
    let vm = &stock.scenario.vm;
    let db = stock.db();
    let observer = Sql::connect(&db.server().url("postgres")).unwrap();
    let holder = Sql::connect(&db.server().url(db.name())).unwrap();
    let waiting = || sessions(&observer, db.name(), &db.reader.role).1;
    let begin = || {
        let mut client = Raw::connect(vm.address());
        client.send_head(
            "GET",
            &format!("/v1/resources/{STOCK}/structure"),
            &vm.api_host(),
            Some(&user),
            Framing::None,
            &[],
        );
        client
    };
    let pulls = || {
        stock
            .scenario
            .log()
            .into_iter()
            .filter(|e| e["operation"] == "structure" && e["resource"] == STOCK)
            .collect::<Vec<_>>()
    };
    // At most two stalled pulls and one lock. A panic drops the lock
    // connection. The lock makes admission observable before the reset;
    // it cannot pause the later CPU-only definition build.
    holder.batch("BEGIN; LOCK TABLE pg_catalog.pg_constraint IN ACCESS EXCLUSIVE MODE");
    let submitted = Instant::now();
    let clients = [begin(), begin()];
    assert!(wait::eventually(Duration::from_secs(6), || waiting() == 2));
    let started = pulls();
    assert_eq!(started.len(), 2, "{started:?}");
    assert_ne!(started[0]["request"], started[1]["request"]);
    for entry in &started {
        assert_eq!(entry["outcome"], "unfinished");
        assert_eq!(entry["user"], user.id);
    }
    let busy = stock.pull(&user, STOCK);
    assert_api_error(&busy, 503, "structure-unavailable");
    assert_eq!(stock.scenario.entry_of(&busy)["error"], "busy");
    assert_eq!(waiting(), 2, "both pulls must still be blocked at reset");
    let disconnected = Instant::now();
    for client in clients {
        client.reset();
    }
    // Keep the lock through settlement and retry admission. Even a slow
    // setup must not let the normal ten-second pull timeout pass this check.
    let deadline = (disconnected + Duration::from_secs(5)).min(submitted + Duration::from_secs(9));
    let settled = wait::eventually_every(wait::left(deadline), Duration::from_millis(20), || {
        if waiting() != 0 {
            return false;
        }
        let entries = pulls();
        entries.len() == 3
            && started.iter().all(|old| {
                entries.iter().any(|e| {
                    e["id"] == old["id"]
                        && e["request"] == old["request"]
                        && e["outcome"] == "failed"
                })
            })
    });
    let observed = Instant::now();
    let took = observed.duration_since(disconnected);
    eprintln!("disconnected pulls: settlement check took {took:?} (settled={settled})");
    assert!(
        settled && observed < deadline,
        "expected cancellation before the pull timeout; after {took:?}, {} waiting, entries: {:?}",
        waiting(),
        pulls()
    );

    let mut retry = [begin(), begin()];
    assert!(
        wait::eventually(Duration::from_secs(6), || waiting() == 2),
        "a disconnected pull kept a place"
    );
    holder.batch("ROLLBACK");
    for client in &mut retry {
        assert_eq!(client.read_head(Duration::from_secs(12)).status, 200);
    }
}

fn check_full_pulls(stock: &Stock, viewer: &User) {
    let reader = stock.db().reader.role.as_str();
    let writer = stock.db().writer.role.as_str();
    let sent = || statements_from(stock, &[reader, writer]);
    let before = sent();
    assert!(!before.is_empty());
    // A third: answered at once, busy, and nothing sent.
    let began = Instant::now();
    let third = stock.pull(&rita().in_groups(&[READERS]), STOCK);
    let took = began.elapsed();
    eprintln!(
        "third pull busy check: HTTP {} after {took:?}",
        third.status
    );
    assert_api_error(&third, 503, "structure-unavailable");
    assert!(
        took < Duration::from_millis(900),
        "expected the third pull answered at once, it took {took:?}"
    );
    let message = third.json()["error"]["message"]
        .as_str()
        .unwrap_or_default()
        .to_lowercase();
    assert!(
        message.contains("again"),
        "expected the message to say to try again shortly, got {message:?}"
    );
    let entries = entries_of(&stock.scenario, &third);
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert_pull_entry(
        &entries[0],
        &third,
        &rita().in_groups(&[READERS]),
        STOCK,
        "failed",
        None,
        Some("busy"),
    );
    assert_eq!(
        through_key(&entries[0], "busy pull"),
        Some(Holder::group(READERS).key())
    );

    // One pull is already running through this Grant. Only later
    // requests are refused, even though both places are still taken.
    blackbox::resources::revoke(&stock.scenario.admin(), STOCK, VIEWERS).expect_status(200);
    let refused = stock.pull(viewer, STOCK);
    assert_api_error(&refused, 403, "no-grant");
    assert_no_grant_error(&refused.json(), STOCK, "after revocation while full");
    let entries = entries_of(&stock.scenario, &refused);
    assert_eq!(entries.len(), 1);
    assert_pull_entry(
        &entries[0],
        &refused,
        viewer,
        STOCK,
        "refused",
        Some("no-grant"),
        None,
    );
    assert_eq!(entries[0].get("through"), Some(&Value::Null));
    assert_eq!(sent(), before, "busy or refused pull sent a statement");
}

#[test]
fn at_most_two_pulls_of_one_resource_run_at_once_and_its_applications_are_served_meanwhile() {
    // The Resource has no structure login: pulls share the read login
    // with the Application's operations.
    let stock = Stock::start();
    stock.register_without_structure(STOCK);
    stock.scenario.grant(STOCK, VIEWERS, "structure");
    stock.scenario.grant(STOCK, READERS, "read");
    stock
        .scenario
        .install("board", "query.js", &[(STOCK, "read")]);
    // Another Resource, over another database: its pulls are not counted.
    let other = blackbox::shared_database::SharedDatabase::create();
    stock.scenario.register_body(
        "elsewhere",
        &resource_body("elsewhere", &other, &other.reader),
    );
    stock.scenario.grant("elsewhere", READERS, "structure");
    let db = stock.db();
    let reader = db.reader.role.clone();

    let query = || {
        stock.scenario.query(
            &rita().in_groups(&[READERS]),
            "board",
            &blackbox::scenario::sql_on(STOCK, "select 'served-while-pulling' as probe"),
        )
    };
    // The Application has queried once already, as it would have.
    let (_, warm) = query();
    blackbox::scenario::assert_rows(
        &warm,
        &["probe"],
        &json!([["served-while-pulling"]]),
        "before",
    );
    let observer = Sql::connect(&db.server().url("postgres")).unwrap();
    let holder = Sql::connect(&db.server().url(db.name())).unwrap();
    holder.batch("BEGIN; LOCK TABLE pg_catalog.pg_constraint IN ACCESS EXCLUSIVE MODE");
    let api = stock.scenario.vm.api_as(&rita().in_groups(&[READERS]));
    let viewer = sam().in_groups(&[VIEWERS]);
    std::thread::scope(|scope| {
        let first = scope.spawn(|| pull(&api, STOCK));
        let second = scope.spawn(|| stock.pull(&viewer, STOCK));
        // Both waiting on the lock, well within their 10 seconds.
        wait::within(Duration::from_secs(6), Duration::from_millis(50), || {
            let seen = sessions(&observer, db.name(), &reader);
            if seen.1 < 2 { Err(seen) } else { Ok(()) }
        })
        .unwrap_or_else(|seen| {
            panic!(
                "the harness's own check: expected two pulls waiting on the lock, got (sessions, waiting) {seen:?}"
            )
        });
        let (sessions_before, _) = sessions(&observer, db.name(), &reader);

        check_full_pulls(&stock, &viewer);
        std::thread::sleep(Duration::from_millis(300));
        let (sessions_after, waiting_after) = sessions(&observer, db.name(), &reader);
        assert_eq!(
            (sessions_after, waiting_after),
            (sessions_before, 2),
            "expected no third session of the read login for the refused pull"
        );

        // A pull of another Resource is not counted.
        let elsewhere = pull(&api, "elsewhere");
        assert_eq!(
            elsewhere.status,
            200,
            "expected a pull of another Resource allowed while two of this one run, got\n{}",
            elsewhere.describe()
        );

        // The Application's operations on the Resource are served.
        let (_, answer) = query();
        blackbox::scenario::assert_rows(
            &answer,
            &["probe"],
            &json!([["served-while-pulling"]]),
            "a query of the Application while two pulls run",
        );

        holder.batch("ROLLBACK");
        for (which, handle, level, group) in [
            ("first", first, "read", READERS),
            ("second", second, "structure", VIEWERS),
        ] {
            let answer = handle.join().unwrap();
            assert_eq!(
                answer.status,
                200,
                "expected the {which} pull to finish as usual once the lock is gone, got\n{}",
                answer.describe()
            );
            assert_eq!(answer.json()["your_access"], level);
            let entries = entries_of(&stock.scenario, &answer);
            assert_eq!(entries.len(), 1);
            assert_eq!(entries[0]["outcome"], "allowed");
            assert_eq!(
                through_key(&entries[0], which),
                Some(Holder::group(group).key())
            );
        }
    });
    // And a new pull is allowed.
    stock.pull_ok(&rita().in_groups(&[READERS]), STOCK);
}
