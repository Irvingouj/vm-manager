//! Operation log checks for one request's gateway operations
//! (CONTRACT.md, "The Operation log"; "Operations on the own database: In
//! the Operation log"; "Transactions: Identity, the Operation log and the
//! Change history").
//!
//! A request through `fixtures/operations.js` reports each call and what
//! the host answered. [`assert_entries_for_answers`] checks the entries of
//! one request against those calls and answers; the spread helpers check
//! many requests against one full reading of the Operation log.

use serde_json::Value;

use crate::http::{Response, User};
use crate::scenario::{Expected, absent_or_null, assert_entry};

/// One request through `fixtures/operations.js`: its calls and their
/// answers, its answer, and the attribution the Operation log should carry.
#[derive(Clone, Copy, Debug)]
pub struct RequestLog<'a> {
    pub response: &'a Response,
    pub user: &'a str,
    pub application: &'a str,
    pub version: u64,
    pub calls: &'a [Value],
    pub answers: &'a [Value],
}

impl<'a> RequestLog<'a> {
    /// The request log shape for one call and its answer.
    pub fn one(
        response: &'a Response,
        user: &'a str,
        application: &'a str,
        version: u64,
        call: &'a Value,
        answer: &'a Value,
    ) -> Self {
        Self {
            response,
            user,
            application,
            version,
            calls: std::slice::from_ref(call),
            answers: std::slice::from_ref(answer),
        }
    }
}

/// Fails unless `log` holds exactly one Operation log entry for each gateway
/// operation of this request (`query`, `execute` or `history`), attributed
/// and with the result documented for its call and answer, and no entry for
/// a call the contract gives none (`whoami`, malformed arguments, an unknown
/// transaction).
pub fn assert_entries_for_answers(log: &[Value], request: &RequestLog<'_>) {
    assert_eq!(
        request.calls.len(),
        request.answers.len(),
        "request {}: expected one answer for each call, got {} calls and {} answers",
        request.response.request_id(),
        request.calls.len(),
        request.answers.len()
    );
    let id = request.response.request_id();
    let mut remaining: Vec<&Value> = log
        .iter()
        .filter(|entry| entry["request"].as_str() == Some(id.as_str()))
        .collect();
    for (index, (call, answer)) in request.calls.iter().zip(request.answers).enumerate() {
        let operation = call["operation"].as_str().unwrap_or_else(|| {
            panic!(
                "request {id} of {} as {}: call {index} has no operation: {call}",
                request.application, request.user
            )
        });
        let context = format!(
            "request {id} of {} as {} ({operation} call {index})",
            request.application, request.user
        );
        if operation == "whoami" {
            continue;
        }
        if let Some(kind) = answer["error"]["kind"].as_str()
            && matches!(kind, "malformed" | "no-transaction")
        {
            continue;
        }
        let want = expected_for_answer(&id, request, operation, call, answer, &context);
        let Some(at) = remaining
            .iter()
            .position(|entry| matches_entry(entry, &want))
        else {
            panic!(
                "{context}: expected one Operation log entry matching {want:?}, but none of the {} remaining entries did:\n{}\nanswer: {answer}",
                remaining.len(),
                shown(&remaining)
            );
        };
        let entry = remaining.remove(at);
        assert_entry(entry, &want, &context);
    }
    if !remaining.is_empty() {
        panic!(
            "request {id}: expected no other Operation log entry for the request, but found {}:\n{}",
            remaining.len(),
            shown(&remaining)
        );
    }
}

/// Fails unless `log` holds exactly the expected entries for every `request`
/// in `responses`, all checked against the same full reading of the
/// Operation log. Returns the number of entries checked.
pub fn assert_requests_for_calls(
    log: &[Value],
    requests: &[(User, &str)],
    calls: &[Value],
    responses: &[(Response, Vec<Value>)],
    version: u64,
    context: &str,
) -> usize {
    assert_eq!(
        requests.len(),
        responses.len(),
        "{context}: expected one response for each of the {} requests, got {}",
        requests.len(),
        responses.len()
    );
    for ((user, application), (response, answers)) in requests.iter().zip(responses) {
        assert_entries_for_answers(
            log,
            &RequestLog {
                response,
                user: &user.id,
                application,
                version,
                calls,
                answers,
            },
        );
    }
    requests.len() * calls.len()
}

/// As [`assert_requests_for_calls`] for a spread that sends `call`
/// `per_request` times in each request. Returns the number of entries
/// checked.
pub fn assert_spread_entries(
    log: &[Value],
    requests: &[(User, &str)],
    call: &Value,
    per_request: usize,
    responses: &[(Response, Vec<Value>)],
    version: u64,
    context: &str,
) -> usize {
    let calls = vec![call.clone(); per_request];
    assert_requests_for_calls(log, requests, &calls, responses, version, context)
}

/// The entry `call` and `answer` must have in the Operation log, for one
/// operation that entered the gateway.
fn expected_for_answer<'a>(
    id: &'a str,
    request: &RequestLog<'a>,
    operation: &'a str,
    call: &'a Value,
    answer: &'a Value,
    context: &str,
) -> Expected<'a> {
    let args = &call["arguments"];
    let own_database = args["own"].as_bool() == Some(true);
    let resource = if own_database {
        None
    } else {
        args["resource"].as_str()
    };
    let actor = args["as"].as_str().unwrap_or("user");
    let base = Expected {
        request: Some(id),
        user: Some(request.user),
        application: request.application,
        version: request.version,
        resource,
        actor: Some(actor),
        own_database: Some(own_database),
        operation,
        statement: None,
        outcome: "allowed",
        reason: None,
        error: None,
        ran: Some(true),
        rows: None,
    };
    if answer["ok"].is_object() {
        let rows = match operation {
            "query" => answer["ok"]["row_count"].as_u64().unwrap_or_else(|| {
                panic!("{context}: expected a query answer with a numeric row_count, got {answer}")
            }),
            "execute" => answer["ok"]["rows_affected"]
                .as_u64()
                .unwrap_or_else(|| {
                    panic!(
                        "{context}: expected an execute answer with a numeric rows_affected, got {answer}"
                    )
                }),
            "history" => answer["ok"]["changes"]
                .as_array()
                .map(|changes| u64::try_from(changes.len()).unwrap_or(u64::MAX))
                .unwrap_or_else(|| {
                    panic!(
                        "{context}: expected a history answer with a changes array, got {answer}"
                    )
                }),
            other => panic!(
                "{context}: unsupported allowed operation {other:?}: expected query, execute or history"
            ),
        };
        Expected {
            rows: Some(rows),
            ..base
        }
    } else if answer["refused"].is_object() {
        let reason = answer["refused"]["refusal"]["reason"]
            .as_str()
            .unwrap_or_else(|| panic!("{context}: expected a refusal with a reason, got {answer}"));
        Expected {
            outcome: "refused",
            reason: Some(reason),
            ran: Some(false),
            rows: None,
            ..base
        }
    } else if answer["error"].is_object() {
        let kind = answer["error"]["kind"]
            .as_str()
            .unwrap_or_else(|| panic!("{context}: expected an error with a kind, got {answer}"));
        let (error, ran): (&'a str, Option<bool>) = match kind {
            "statement" => ("statement", Some(false)),
            "read-only-resource" => ("read-only-resource", Some(false)),
            "database" => (
                answer["error"]["code"].as_str().unwrap_or_else(|| {
                    panic!("{context}: expected a database error with a code, got {answer}")
                }),
                None,
            ),
            "limit" => (
                answer["error"]["limit"].as_str().unwrap_or_else(|| {
                    panic!("{context}: expected a limit error with a limit, got {answer}")
                }),
                None,
            ),
            other => (other, None),
        };
        Expected {
            outcome: "failed",
            error: Some(error),
            ran,
            rows: None,
            ..base
        }
    } else {
        panic!("{context}: expected an ok, refused or error answer, got {answer}")
    }
}

/// Whether `entry` says all that `want` says (without checking the entry's
/// time, which [`assert_entry`] checks after a match).
fn matches_entry(entry: &Value, want: &Expected<'_>) -> bool {
    if !entry["id"].is_u64() {
        return false;
    }
    if entry["request"].as_str() != want.request
        || entry["user"].as_str() != want.user
        || entry["application"].as_str() != Some(want.application)
        || entry["version"].as_u64() != Some(want.version)
        || entry["operation"].as_str() != Some(want.operation)
        || !entry["statement"].is_string()
        || entry["outcome"].as_str() != Some(want.outcome)
    {
        return false;
    }
    match want.resource {
        Some(resource) if entry["resource"].as_str() != Some(resource) => return false,
        None if !absent_or_null(entry, "resource") => return false,
        _ => {}
    }
    if let Some(actor) = want.actor
        && entry["actor"].as_str() != Some(actor)
    {
        return false;
    }
    if let Some(own) = want.own_database
        && entry["own_database"].as_bool() != Some(own)
    {
        return false;
    }
    match want.reason {
        Some(reason) if entry["reason"].as_str() != Some(reason) => return false,
        None if !absent_or_null(entry, "reason") => return false,
        _ => {}
    }
    match want.error {
        Some(error) if entry["error"].as_str() != Some(error) => return false,
        None if !absent_or_null(entry, "error") => return false,
        _ => {}
    }
    if want.ran == Some(true) {
        if !entry["duration_ms"].is_u64() {
            return false;
        }
        match want.rows {
            Some(rows) if entry["rows"].as_u64() != Some(rows) => return false,
            None if !(entry["rows"].is_u64() || entry["rows"].is_null()) => return false,
            _ => {}
        }
    } else if want.ran == Some(false)
        && (!entry["rows"].is_null() || !entry["duration_ms"].is_null())
    {
        return false;
    }
    true
}

/// The borrowed entries one per line, for failure messages.
fn shown(entries: &[&Value]) -> String {
    let mut text = String::new();
    for entry in entries {
        text.push_str("  ");
        text.push_str(&entry.to_string());
        text.push('\n');
    }
    if text.is_empty() {
        text.push_str("  (none)\n");
    }
    text
}
