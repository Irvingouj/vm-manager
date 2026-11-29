//! A client that goes away while the code runs does not end the code
//! (CONTRACT.md, "What an Application is handed": "**A client that goes
//! away while the code runs does not end the code.**"). The request runs on
//! to its own end as if the client were there: what it prints has its
//! `printed` records, its operations happen and have their `host-call`
//! records, a write it makes after the client left is kept, and its
//! transactions end with it.
//!
//! Each test sends a request of `fixtures/client-leaves.js` on a raw
//! connection, closes the connection 200 ms later (the code is then in a
//! one-second timer) and looks at the program's log and the Application's
//! own database for up to 10 seconds. Nothing is asserted about the
//! `request` record or the request's log entry of the request whose client
//! left: the contract promises neither. Worst case of each test: a few
//! seconds and a handful of small rows.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: a failed expectation is a failing test"
)]

use std::time::{Duration, Instant};

use blackbox::body::{Framing, Raw};
use blackbox::own_database::{
    Own, OwnDatabase, first_tables, own_args, version_body_with_migrations,
};
use blackbox::records::{event, request_of};
use blackbox::shared_database::token;
use blackbox::transactions::{in_transaction, wait_for_none};
use blackbox::{User, Vm, fixture_bundle};
use serde_json::{Value, json};

const APP: &str = "leaver";

/// How long the test looks for what the code does after its client left.
const WITHIN: Duration = Duration::from_secs(10);

struct Leaver {
    own: Own,
    database: OwnDatabase,
}

fn start() -> Leaver {
    let own = Own::start();
    own.create(APP);
    let body =
        version_body_with_migrations(&fixture_bundle("client-leaves.js"), &[], &[first_tables()]);
    let sent = own.send_body(APP, &body);
    if sent.status != 201 {
        own.vm.fail(&format!(
            "expected `201` sending client-leaves.js as a Version of {APP:?}, got\n{}",
            sent.describe()
        ));
    }
    let database = OwnDatabase::find(own.vm.platform(), APP)
        .unwrap_or_else(|| own.vm.fail("expected an own database for the Application"));
    Leaver { own, database }
}

impl Leaver {
    fn vm(&self) -> &Vm {
        &self.own.vm
    }

    /// Sends `steps` as `user` on a connection of its own and closes the
    /// connection 200 ms later, never reading the answer.
    fn send_and_leave(&self, user: &User, steps: &[Value]) {
        let body = json!({ "steps": steps }).to_string();
        let mut raw = Raw::connect(self.vm().address());
        raw.send_head(
            "POST",
            "/",
            &self.vm().host_of(APP),
            Some(user),
            Framing::Length(u64::try_from(body.len()).unwrap()),
            &[("content-type", "application/json")],
        );
        raw.write(body.as_bytes()).unwrap();
        std::thread::sleep(Duration::from_millis(200));
        raw.go_away();
    }

    /// A normal request as `user` with these steps; fails unless `200`.
    fn run(&self, user: &User, steps: &[Value]) -> Value {
        let response = self
            .vm()
            .request(APP, "/")
            .as_user(user)
            .method("POST")
            .json(&json!({ "steps": steps }))
            .timeout(Duration::from_secs(30))
            .send();
        if response.status != 200 {
            self.vm().fail(&format!(
                "expected `200` after a client went away, got\n{}",
                response.describe()
            ));
        }
        response.json()
    }

    /// The rows of `items` titled `marker`, as the harness counts them.
    fn rows_with(&self, marker: &str) -> i64 {
        self.database
            .superuser()
            .value(&format!(
                "SELECT count(*) FROM items WHERE title = '{marker}'"
            ))
            .and_then(|n| n.parse().ok())
            .unwrap_or(-1)
    }

    /// The rows of `items` titled `marker`, as a normal request counts them.
    fn rows_seen_by_a_request(&self, marker: &str) -> Value {
        let answers = self.run(
            &User::new("carol"),
            &[json!({ "op": "query", "args": own_args(
                "application",
                &format!("select count(*)::int4 as n from items where title = '{marker}'"),
            ) })],
        );
        answers["answers"][0]["ok"]["rows"][0][0].clone()
    }

    /// Waits up to [`WITHIN`] until the log holds a `printed` record
    /// `before-<marker>`, then until `done` is satisfied by the records of
    /// that request; returns them (or what there was at the end).
    fn records_of_the_request_that(
        &self,
        marker: &str,
        done: impl Fn(&[Value]) -> bool,
    ) -> Vec<Value> {
        let before = format!("before-{marker}");
        let began = Instant::now();
        loop {
            let all = self.vm().records();
            let id = all
                .iter()
                .find(|r| event(r) == "printed" && r["message"] == before.as_str())
                .and_then(|r| request_of(r).map(str::to_owned));
            let mine: Vec<Value> = match &id {
                Some(id) => all
                    .into_iter()
                    .filter(|r| request_of(r) == Some(id.as_str()))
                    .collect(),
                None => Vec::new(),
            };
            if (id.is_some() && done(&mine)) || began.elapsed() > WITHIN {
                return mine;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

fn printed_messages(records: &[Value]) -> Vec<String> {
    records
        .iter()
        .filter(|r| event(r) == "printed")
        .filter_map(|r| r["message"].as_str().map(str::to_owned))
        .collect()
}

fn allowed_host_calls(records: &[Value], operation: &str) -> usize {
    records
        .iter()
        .filter(|r| {
            event(r) == "host-call" && r["operation"] == operation && r["outcome"] == "allowed"
        })
        .count()
}

fn insert(marker: &str) -> Value {
    json!({ "op": "execute", "args": own_args(
        "application",
        &format!("insert into items (title) values ('{marker}')"),
    ) })
}

fn print(text: &str) -> Value {
    json!({ "print": text })
}

fn sleep_one_second() -> Value {
    json!({ "sleep": 1000 })
}

fn begin() -> Value {
    let mut args = own_args("application", "select 1");
    args = json!({ "own": true, "as": args["as"].clone(), "access": "write" });
    json!({ "op": "tx.begin", "args": args, "save": "t" })
}

fn in_t(statement: &str) -> Value {
    json!({ "op": "execute", "args": { "tx": { "$ref": "t" }, "sql": statement } })
}

fn end_of(operation: &str) -> Value {
    json!({ "op": operation, "args": { "tx": { "$ref": "t" } } })
}

fn the_next_request_is_answered(l: &Leaver, context: &str) {
    let answers = l.run(
        &User::new("dave"),
        &[print(&format!("next after {context}"))],
    );
    assert_eq!(
        answers["answers"][0]["printed"], true,
        "{context}: expected the next request answered, got {answers}"
    );
}

#[test]
fn code_that_waits_then_writes_runs_on_after_its_client_left_and_the_write_is_kept() {
    let l = start();
    let marker = format!("left-{}", token());
    l.send_and_leave(
        &User::new("alice"),
        &[
            print(&format!("before-{marker}")),
            sleep_one_second(),
            print(&format!("after-{marker}")),
            insert(&marker),
            print(&format!("written-{marker}")),
        ],
    );
    let wanted = [
        format!("before-{marker}"),
        format!("after-{marker}"),
        format!("written-{marker}"),
    ];
    let records = l.records_of_the_request_that(&marker, |records| {
        printed_messages(records) == wanted && allowed_host_calls(records, "execute") >= 1
    });
    assert_eq!(
        printed_messages(&records),
        wanted,
        "expected the three `printed` records of the request whose client left, in order, got {records:?}"
    );
    assert_eq!(
        allowed_host_calls(&records, "execute"),
        1,
        "expected the write's `host-call` record (`allowed`), got {records:?}"
    );
    assert_eq!(
        l.rows_seen_by_a_request(&marker),
        json!(1),
        "expected a second request to read the row the code wrote after its client left"
    );
    assert_eq!(l.rows_with(&marker), 1, "the harness's own count");
    the_next_request_is_answered(&l, "a write after the wait");
}

#[test]
fn a_transaction_committed_after_the_wait_is_kept_when_the_client_left_before() {
    let l = start();
    let marker = format!("committed-{}", token());
    l.send_and_leave(
        &User::new("alice"),
        &[
            print(&format!("before-{marker}")),
            begin(),
            in_t(&format!("insert into items (title) values ('{marker}')")),
            sleep_one_second(),
            print(&format!("after-{marker}")),
            end_of("tx.commit"),
            print(&format!("written-{marker}")),
        ],
    );
    let wanted = [
        format!("before-{marker}"),
        format!("after-{marker}"),
        format!("written-{marker}"),
    ];
    let records = l.records_of_the_request_that(&marker, |records| {
        printed_messages(records) == wanted && allowed_host_calls(records, "tx.commit") >= 1
    });
    assert_eq!(printed_messages(&records), wanted, "{records:?}");
    for operation in ["tx.begin", "execute", "tx.commit"] {
        assert_eq!(
            allowed_host_calls(&records, operation),
            1,
            "expected one `allowed` `host-call` record of {operation}, got {records:?}"
        );
    }
    assert_eq!(
        l.rows_seen_by_a_request(&marker),
        json!(1),
        "expected the row of the transaction committed after the client left"
    );
    assert_eq!(l.rows_with(&marker), 1, "the harness's own count");
    the_next_request_is_answered(&l, "a commit after the wait");
}

#[test]
fn a_transaction_never_committed_ends_with_the_request_and_keeps_nothing_after_the_client_left() {
    let l = start();
    let marker = format!("open-{}", token());
    l.send_and_leave(
        &User::new("alice"),
        &[
            print(&format!("before-{marker}")),
            begin(),
            in_t(&format!("insert into items (title) values ('{marker}')")),
            sleep_one_second(),
            print(&format!("after-{marker}")),
            print(&format!("written-{marker}")),
        ],
    );
    let wanted = [
        format!("before-{marker}"),
        format!("after-{marker}"),
        format!("written-{marker}"),
    ];
    let records =
        l.records_of_the_request_that(&marker, |records| printed_messages(records) == wanted);
    assert_eq!(printed_messages(&records), wanted, "{records:?}");
    // The transaction ended with the request: no session of the Application
    // is left in a transaction, and the row is not there.
    let left = wait_for_none(WITHIN, || {
        in_transaction(
            &l.database.superuser(),
            &l.database.name,
            std::slice::from_ref(&l.database.runtime),
        )
    });
    assert!(
        left.is_empty(),
        "expected the transaction to have ended with the request, Postgres still shows {left:?}"
    );
    assert_eq!(
        l.rows_seen_by_a_request(&marker),
        json!(0),
        "expected the row of a transaction never committed not to be there for a later request"
    );
    assert_eq!(l.rows_with(&marker), 0, "the harness's own count");
    the_next_request_is_answered(&l, "a transaction never committed");
}
