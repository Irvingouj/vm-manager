//! The operation `sql` and the strict reading of an operation's arguments
//! (CONTRACT.md, "The operation `sql`", "Operations on a shared database"
//! and "The SDK: What Application code is given"; ADR 0031).
//!
//! The SDK sends every statement as `sql`; the host classifies it by its
//! first statement as a read (decided and logged as a `query`) or a write
//! (an `execute`). The Operation log says `query` or `execute`; the
//! program's log says `sql` in the `host-call` record. An argument member
//! an operation does not take is refused `malformed` and reaches no
//! database. These tests call the raw interface through
//! `fixtures/operations.js`, which passes each call's operation name and
//! arguments exactly as sent.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: a failed expectation is a failing test"
)]

use blackbox::User;
use blackbox::scenario::{
    Expected, READERS, RESOURCE, Scenario, WRITERS, assert_entry, assert_malformed, assert_refusal,
    lines, op, sql_on,
};
use blackbox::shared_database::token;
use serde_json::json;

fn wanda() -> User {
    User::new("wanda").in_groups(&[WRITERS])
}

fn rita() -> User {
    User::new("rita").in_groups(&[READERS])
}

#[test]
fn sql_is_decided_by_its_first_statement_and_logged_as_query_or_execute() {
    let s = Scenario::writable();
    let marker = format!("sql-{}", token());
    let calls = [
        // A read: a SELECT, with WITH, a VALUES list and a TABLE statement.
        ("select id from incidents where id = 1", "query"),
        ("with a as (select 1 as n) select n from a", "query"),
        ("values (1), (2)", "query"),
        ("table incidents", "query"),
        // A write.
        (
            &*format!("insert into notes (body) values ('{marker}') returning id"),
            "execute",
        ),
    ];
    let body = json!({ "calls": calls.iter().map(|(sql, _)| op("sql", &sql_on(RESOURCE, sql))).collect::<Vec<_>>() });
    let (response, answers) = s.run(&wanda(), "board", &body);
    for ((sql, _), answer) in calls.iter().zip(&answers) {
        assert!(
            answer.get("ok").is_some(),
            "expected `sql` to run {sql:?}, got {answer}"
        );
    }
    let entries = s.entries_of(&response);
    assert_eq!(
        entries.len(),
        calls.len(),
        "expected one Operation log entry for each statement, got:\n{}",
        lines(&entries)
    );
    let id = response.request_id();
    for (entry, (sql, operation)) in entries.iter().zip(&calls) {
        assert_entry(
            entry,
            &Expected {
                operation,
                statement: None,
                rows: None,
                ..Expected::allowed(&id, "wanda", "board")
            },
            &format!("the entry of {sql:?} sent as `sql`: `{operation}`, never `sql`"),
        );
    }
    // The program's log: one `host-call` record for each, named `sql`.
    let records = s.vm.records_of(&response);
    let named: Vec<&str> = records
        .host_calls()
        .iter()
        .map(|r| r["operation"].as_str().unwrap_or_default())
        .collect();
    assert_eq!(
        named,
        vec!["sql"; calls.len()],
        "expected each `host-call` record to name the operation `sql`, got {:?}",
        records.all
    );
}

#[test]
fn sql_holds_a_write_to_the_level_an_execute_needs() {
    let s = Scenario::writable();
    let before = s.db.fingerprint();
    let marker = format!("sql-denied-{}", token());
    let insert = format!("insert into notes (body) values ('{marker}') returning id");
    // `viewer` declares the Resource at `read`: a write sent as `sql` is
    // refused as an `execute` would be, and a read goes through.
    let (response, answers) = s.run(
        &wanda(),
        "viewer",
        &json!({ "calls": [
            op("sql", &sql_on(RESOURCE, &insert)),
            op("sql", &sql_on(RESOURCE, "select count(*)::int4 as n from incidents")),
        ] }),
    );
    assert_refusal(
        &answers[0],
        "declared-lower",
        &json!({ "resource": RESOURCE, "declared": "read", "needed": "write" }),
        "a write sent as `sql` through an Application declared at `read`",
    );
    assert!(answers[1].get("ok").is_some(), "{}", answers[1]);
    // A User holding only `read`, in an Application declaring `write`.
    let (second, refused) = s.run(
        &rita(),
        "board",
        &json!({ "calls": [op("sql", &sql_on(RESOURCE, &insert))] }),
    );
    assert_eq!(
        refused[0]["refused"]["refusal"]["reason"], "no-grant",
        "{}",
        refused[0]
    );
    let id = response.request_id();
    let entries = s.entries_of(&response);
    assert_entry(
        &entries[0],
        &Expected {
            operation: "execute",
            statement: None,
            ..Expected::refused(&id, "wanda", "viewer", "declared-lower")
        },
        "the refused write sent as `sql` is an `execute` in the Operation log",
    );
    assert_eq!(entries[1]["operation"], "query", "{}", lines(&entries));
    assert_eq!(
        s.entry_of(&second)["operation"],
        "execute",
        "a write of a reader is refused as an `execute`"
    );
    s.db.assert_not_received(&marker, "a write refused as `sql`");
    assert_eq!(s.db.fingerprint(), before, "nothing was written");
}

#[test]
fn an_argument_member_an_operation_does_not_take_is_malformed_and_reaches_no_database() {
    let s = Scenario::writable();
    let marker = format!("sql-extra-{}", token());
    let select = format!("select '{marker}' as probe from incidents");
    let write = format!("insert into notes (body) values ('{marker}') returning id");
    let extra = |mut args: serde_json::Value| {
        args["unexpected"] = json!(1);
        args
    };
    let calls = [
        op("query", &extra(sql_on(RESOURCE, &select))),
        op("execute", &extra(sql_on(RESOURCE, &write))),
        op("sql", &extra(sql_on(RESOURCE, &select))),
        op("sql", &extra(sql_on(RESOURCE, &write))),
        op(
            "tx.begin",
            &json!({ "resource": RESOURCE, "access": "read", "unexpected": 1 }),
        ),
        op("tx.commit", &json!({ "tx": "t", "unexpected": 1 })),
        op("tx.rollback", &json!({ "tx": "t", "unexpected": 1 })),
        op(
            "history",
            &json!({ "own": true, "table": "notes", "unexpected": 1 }),
        ),
    ];
    let (response, answers) = s.run(&wanda(), "board", &json!({ "calls": calls }));
    for (call, answer) in calls.iter().zip(&answers) {
        assert_malformed(answer, &format!("{call}"));
    }
    let entries = s.entries_of(&response);
    assert!(
        entries.is_empty(),
        "expected no Operation log entry for a malformed operation, got:\n{}",
        lines(&entries)
    );
    let records = s.vm.records_of(&response);
    for record in records.host_calls() {
        assert!(
            record["outcome"] == "refused" && record["reason"] == "malformed",
            "expected each call recorded as `refused` with reason `malformed`, got {record}"
        );
    }
    s.db.assert_not_received(
        &marker,
        "calls with an argument member the operation does not take",
    );
}
