//! The walk's Operation log expectations and assertions: reading the log
//! through the real tool as Ada with each raw page audited before parsing,
//! and verifying the exact multiset of entries for every known gateway
//! request, all three structure pulls and the fixture's no-request entries.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use blackbox::admin;
use blackbox::reference;
use blackbox::scenario::{Expected, assert_entry};
use blackbox::tool::Machine;

use crate::audit::Audit;

/// One kind of allowed Operation log entry on the known gateway path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum LogKind {
    SharedQuery,
    OwnQuery,
    OwnExecute,
    History,
}

pub enum ExpectedEntries {
    Allowed(&'static [LogKind]),
    Refused(&'static str),
    None,
}

pub struct ExpectedRequest<'a> {
    pub label: &'a str,
    pub request_id: &'a str,
    pub user: &'a str,
    pub application: &'a str,
    pub entries: ExpectedEntries,
}

pub struct Expectations<'a> {
    pub requests: Vec<ExpectedRequest<'a>>,
    pub pull_user: &'a str,
    pub no_request_application: &'a str,
    pub no_request_count: usize,
    /// `(what, value)` pairs that must not occur anywhere in the returned
    /// entries (statement/parameter/row values); failure messages name only
    /// `what`, never `value`.
    pub absent_values: Vec<(&'a str, &'a str)>,
}

pub struct LogSummary {
    pub gateway_requests: usize,
    pub gateway_entries: usize,
    pub pull_entries: usize,
    pub no_request_entries: usize,
}

/// Reads every Operation log page through the real tool as Ada, auditing
/// each page's raw output before it is parsed, and audits the serialized
/// entries before any value-marker check.
pub fn read(audit: &mut Audit, machine: &Machine, limit: u32) -> Vec<Value> {
    let entries = admin::tool_operation_log(machine, &[], limit, &mut |run, context| {
        audit.audit_operation_log_page(run, context);
    });
    let entries_text = serde_json::to_string(&entries).unwrap_or_default();
    audit.assert_texts_clear(
        &[("the Operation log as Ada read it".to_owned(), entries_text)],
        "step 8 the Operation log",
    );
    entries
}

fn classify_allowed_entry(entry: &Value, request: &ExpectedRequest<'_>, context: &str) -> LogKind {
    let own = entry["own_database"] == json!(true);
    if own {
        match entry["operation"].as_str() {
            Some("query") => {
                assert_entry(
                    entry,
                    &Expected::own(
                        request.request_id,
                        request.user,
                        request.application,
                        "user",
                        "query",
                    ),
                    context,
                );
                LogKind::OwnQuery
            }
            Some("execute") => {
                assert_entry(
                    entry,
                    &Expected {
                        rows: Some(1),
                        ..Expected::own(
                            request.request_id,
                            request.user,
                            request.application,
                            "user",
                            "execute",
                        )
                    },
                    context,
                );
                LogKind::OwnExecute
            }
            Some("history") => {
                assert_entry(
                    entry,
                    &Expected {
                        statement: Some("history \"public\".\"notes\""),
                        rows: Some(2),
                        ..Expected::own(
                            request.request_id,
                            request.user,
                            request.application,
                            "user",
                            "history",
                        )
                    },
                    context,
                );
                assert!(
                    entry.get("transaction").is_some_and(Value::is_null),
                    "{context}: expected `transaction` null on a history read, got {entry}"
                );
                LogKind::History
            }
            other => panic!(
                "{context}: expected a query, execute or history operation on the own database, got {other:?} in {entry}"
            ),
        }
    } else {
        assert_entry(
            entry,
            &Expected {
                actor: Some("user"),
                own_database: Some(false),
                ..Expected::allowed(request.request_id, request.user, request.application)
            },
            context,
        );
        assert_eq!(
            entry["resource"],
            json!(reference::RESOURCE),
            "{context}: expected a shared operation on {}",
            reference::RESOURCE
        );
        LogKind::SharedQuery
    }
}

fn assert_allowed_entries(
    entries: &[&Value],
    request: &ExpectedRequest<'_>,
    expected: &[LogKind],
    context: &str,
) {
    let mut got = Vec::with_capacity(entries.len());
    for entry in entries {
        got.push(classify_allowed_entry(entry, request, context));
    }
    got.sort_unstable();
    let mut want = expected.to_vec();
    want.sort_unstable();
    assert_eq!(
        got, want,
        "{context}: expected exactly {expected:?} for request {:?}, got {got:?}\nentries: {entries:#?}",
        request.request_id
    );
}

fn assert_refused_entry(
    entries: &[&Value],
    request: &ExpectedRequest<'_>,
    reason: &str,
    context: &str,
) {
    assert_eq!(
        entries.len(),
        1,
        "{context}: expected exactly one refused entry, got {entries:?}"
    );
    let entry = entries[0];
    assert_entry(
        entry,
        &Expected {
            actor: Some("user"),
            own_database: Some(false),
            ..Expected::refused(
                request.request_id,
                request.user,
                request.application,
                reason,
            )
        },
        context,
    );
    assert!(
        entry.get("through").is_none_or(Value::is_null),
        "{context}: expected `through` null for a refusal before any Grant was held, got {entry}"
    );
}

pub fn verify(entries: &[Value], expectations: &Expectations<'_>) -> LogSummary {
    let entries_text = serde_json::to_string(entries).unwrap_or_default();
    for (what, value) in &expectations.absent_values {
        assert!(
            !entries_text.contains(value),
            "expected no {what} in any Operation log entry"
        );
    }

    let mut by_request: BTreeMap<String, Vec<&Value>> = BTreeMap::new();
    let mut pulls: Vec<&Value> = Vec::new();
    let mut without_request: Vec<&Value> = Vec::new();
    for entry in entries {
        if entry["operation"] == json!("structure") {
            pulls.push(entry);
            continue;
        }
        match entry["request"].as_str() {
            Some(id) => by_request.entry(id.to_owned()).or_default().push(entry),
            None => without_request.push(entry),
        }
    }

    // Pulls made by the tool: the explicit pull in step 3, the unapproved
    // deploy attempt's pull during its checks in step 5, and the approved
    // deploy's pull in step 5. The source-target preview does not pull. They
    // have no Application or Version.
    assert_eq!(
        pulls.len(),
        3,
        "expected exactly the three structure pulls' entries (explicit step 3 pull, unapproved step 5 deploy pull, approved step 5 deploy pull), got {pulls:?}"
    );
    let mut pull_request_ids: Vec<&str> = Vec::with_capacity(pulls.len());
    for pull in &pulls {
        let context = format!("the pull entry {pull}");
        assert!(
            pull["id"].as_u64().is_some_and(|id| id > 0),
            "{context}: expected a positive whole `id`"
        );
        blackbox::api::assert_recent_rfc3339(&pull["time"], 300, &context);
        assert_eq!(pull["operation"], json!("structure"), "{context}");
        assert_eq!(pull["actor"], json!("user"), "{context}");
        assert_eq!(pull["own_database"], json!(false), "{context}");
        assert!(pull["application"].is_null(), "{context}");
        assert!(pull["version"].is_null(), "{context}");
        assert_eq!(pull["user"], json!(expectations.pull_user), "{context}");
        assert_eq!(pull["resource"], json!(reference::RESOURCE), "{context}");
        assert!(pull["statement"].is_null(), "{context}");
        assert!(pull["rows"].is_null(), "{context}");
        assert!(
            pull["duration_ms"].is_u64(),
            "{context}: expected `duration_ms` a whole number for an allowed pull, got {pull}"
        );
        assert_eq!(pull["outcome"], json!("allowed"), "{context}");
        assert!(pull["reason"].is_null(), "{context}");
        assert!(pull["error"].is_null(), "{context}");
        assert!(pull["transaction"].is_null(), "{context}");
        assert_eq!(
            pull["through"]["group"],
            json!(reference::RESOURCE),
            "{context}"
        );
        assert_eq!(pull["through"]["source"], json!("directory"), "{context}");
        let request_id = pull["request"]
            .as_str()
            .filter(|id| !id.is_empty())
            .unwrap_or_else(|| panic!("{context}: expected the pull's non-empty API request id"));
        pull_request_ids.push(request_id);
    }

    let mut seen_request_ids: BTreeSet<&str> = BTreeSet::new();
    for request in &expectations.requests {
        assert!(
            !request.request_id.is_empty(),
            "expected {} to carry a non-empty actual response request id",
            request.label
        );
        assert!(
            seen_request_ids.insert(request.request_id),
            "expected every actual response request id to be distinct, but {} repeats one already seen",
            request.label
        );
        if matches!(request.entries, ExpectedEntries::None) {
            assert!(
                !by_request.contains_key(request.request_id),
                "expected {} to create no Operation log entry, got {:?}",
                request.label,
                by_request.get(request.request_id)
            );
        }
    }
    for (index, id) in pull_request_ids.iter().enumerate() {
        assert!(
            seen_request_ids.insert(id),
            "expected each pull Operation log entry's request id to be distinct, but pull entry {index} repeats one already seen"
        );
    }
    assert_eq!(
        seen_request_ids.len(),
        expectations.requests.len() + pull_request_ids.len(),
        "expected every actual response and pull request id to be distinct"
    );

    let expected_with_entries: Vec<&str> = expectations
        .requests
        .iter()
        .filter_map(|request| match request.entries {
            ExpectedEntries::None => None,
            _ => Some(request.request_id),
        })
        .collect();
    for id in &expected_with_entries {
        assert!(
            by_request.contains_key(*id),
            "expected Operation log entries for request {id:?}"
        );
    }
    for id in by_request.keys() {
        assert!(
            expected_with_entries.contains(&id.as_str()),
            "expected no unexpected Operation log request id {id:?}: {:?}",
            by_request[id]
        );
    }
    for request in &expectations.requests {
        let context = request.label;
        match &request.entries {
            ExpectedEntries::None => {}
            ExpectedEntries::Allowed(kinds) => {
                let entries = by_request
                    .get(request.request_id)
                    .map(Vec::as_slice)
                    .unwrap_or_default();
                assert_allowed_entries(entries, request, kinds, context);
            }
            ExpectedEntries::Refused(reason) => {
                let entries = by_request
                    .get(request.request_id)
                    .map(Vec::as_slice)
                    .unwrap_or_else(|| {
                        panic!(
                            "{context}: expected one refused Operation log entry for request {:?}",
                            request.request_id
                        )
                    });
                assert_refused_entry(entries, request, reason, context);
            }
        }
    }

    // The query-hostile fixture's module-load query runs for each of its
    // four HTTP requests (Hedy's and Mallory's `/at-load` and `/tamper`):
    // exactly four no-request refusal entries, each naming no forged
    // identity and targeting forger's devops Resource.
    assert_eq!(
        without_request.len(),
        expectations.no_request_count,
        "expected exactly the {} fixture at-load/no-request entries for forger's four requests, got {without_request:#?}",
        expectations.no_request_count
    );
    let mut no_request_ids = BTreeSet::new();
    for entry in &without_request {
        let context = format!("an Operation log entry with no request: {entry}");
        let id = entry["id"]
            .as_u64()
            .filter(|id| *id > 0)
            .unwrap_or_else(|| panic!("{context}: expected a positive whole `id`"));
        assert_eq!(
            entry["application"],
            json!(expectations.no_request_application),
            "{context}"
        );
        assert_eq!(entry["version"], json!(1), "{context}");
        assert_eq!(entry["actor"], json!("user"), "{context}");
        assert_eq!(entry["operation"], json!("query"), "{context}");
        assert_eq!(entry["own_database"], json!(false), "{context}");
        assert!(entry["request"].is_null(), "{context}");
        assert!(entry["user"].is_null(), "{context}");
        assert_eq!(entry["resource"], json!(reference::RESOURCE), "{context}");
        assert_eq!(entry["outcome"], json!("refused"), "{context}");
        assert_eq!(entry["reason"], json!("no-request"), "{context}");
        assert!(entry["error"].is_null(), "{context}");
        assert!(
            entry["rows"].is_null() && entry["duration_ms"].is_null(),
            "{context}"
        );
        assert!(entry["through"].is_null(), "{context}");
        assert!(entry["transaction"].is_null(), "{context}");
        let statement = entry["statement"]
            .as_str()
            .unwrap_or_else(|| panic!("{context}: expected `statement` a string"));
        assert!(
            !statement.is_empty() && statement.contains("incidents"),
            "{context}: expected the fixture's query statement, got {statement:?}"
        );
        assert!(
            !statement.contains("at-load-probe"),
            "{context}: expected the statement without its literal value"
        );
        assert!(no_request_ids.insert(id), "{context}: duplicate entry id");
        for forged in ["it-admin", "platform-admins", "readers", "writers"] {
            assert!(
                !entry.to_string().contains(forged),
                "{context}: expected no forged identity {forged:?}"
            );
        }
    }
    assert_eq!(
        no_request_ids.len(),
        without_request.len(),
        "expected each no-request entry to have a distinct positive id"
    );

    // No Operation log statement names the forged fixture identity.
    for entry in entries {
        for forged in ["it-admin", "platform-admins", "readers", "writers"] {
            let statement = entry["statement"].as_str().unwrap_or_default();
            assert!(
                !statement.contains(forged),
                "expected no forged identity {forged:?} in an Operation log statement: {entry}"
            );
        }
    }

    LogSummary {
        gateway_requests: expectations.requests.len(),
        gateway_entries: by_request.values().map(Vec::len).sum(),
        pull_entries: pulls.len(),
        no_request_entries: without_request.len(),
    }
}
