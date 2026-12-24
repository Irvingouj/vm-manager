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
use crate::scenario::{Expected, absent_or_null};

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

/// How an Operation log entry's `time` is checked.
#[derive(Clone, Copy, Debug)]
enum EntryTime {
    /// Within [`crate::scenario::assert_entry`]'s recent-time window.
    Recent,
    /// Recorded during a request whose wall-clock window (in whole seconds)
    /// was recorded around the request, with a one-second tolerance for the
    /// epoch seconds' truncation.
    Between { from: i64, to: i64 },
}

/// One request's own answer, calls and answers, retained as independent
/// evidence for checking its entries in the Operation log: the expected
/// request id comes from the response, never from the log entry.
#[derive(Debug)]
pub struct RequestEvidence {
    pub response: Response,
    pub calls: Vec<Value>,
    pub answers: Vec<Value>,
    time: EntryTime,
}

impl RequestEvidence {
    pub fn new(response: Response, calls: Vec<Value>, answers: Vec<Value>) -> Self {
        Self {
            response,
            calls,
            answers,
            time: EntryTime::Recent,
        }
    }

    /// Records the wall-clock seconds around the request, so that a later
    /// check of the stored Operation log entries can prove each entry's
    /// `time` was recorded during the request without requiring it to still
    /// fall inside [`crate::scenario::assert_entry`]'s recent-time window.
    #[must_use]
    pub fn recorded_between(mut self, from: i64, to: i64) -> Self {
        self.time = EntryTime::Between { from, to };
        self
    }

    /// Checks this request's entries in `log` as `user` in `application` at
    /// `version`, returning how many entries matched.
    pub fn assert_in_log(
        &self,
        log: &[Value],
        user: &str,
        application: &str,
        version: u64,
    ) -> usize {
        assert_entries_for_answers_with_time(
            log,
            &RequestLog {
                response: &self.response,
                user,
                application,
                version,
                calls: &self.calls,
                answers: &self.answers,
            },
            self.time,
        )
    }
}

/// Fails unless `log` holds exactly one Operation log entry for each gateway
/// operation of this request (`query`, `execute` or `history`), attributed
/// and with the result documented for its call and answer, and no entry for
/// a call the contract gives none (`whoami`, malformed arguments, an unknown
/// transaction). Returns the number of entries matched.
pub fn assert_entries_for_answers(log: &[Value], request: &RequestLog<'_>) -> usize {
    assert_entries_for_answers_with_time(log, request, EntryTime::Recent)
}

fn assert_entries_for_answers_with_time(
    log: &[Value],
    request: &RequestLog<'_>,
    time: EntryTime,
) -> usize {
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
    let mut matched = 0;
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
        if call_unlogged(operation, answer) {
            continue;
        }
        let want = expected_for_answer(&id, request, operation, call, answer, &context);
        let Some(at) = remaining
            .iter()
            .position(|entry| check_fields(entry, &want).is_ok())
        else {
            panic!(
                "{context}: expected one Operation log entry matching {want:?}, but none of the {} remaining entries did:\n{}\nanswer: {answer}",
                remaining.len(),
                shown(&remaining)
            );
        };
        let entry = remaining.remove(at);
        assert_entry_time(entry, time, &context);
        matched += 1;
    }
    if !remaining.is_empty() {
        panic!(
            "request {id}: expected no other Operation log entry for the request, but found {}:\n{}",
            remaining.len(),
            shown(&remaining)
        );
    }
    matched
}

/// Fails unless `entry`'s `time` is what `time` asks for, parsing an RFC
/// 3339 time once; the entry's other fields were already checked when it
/// was matched.
fn assert_entry_time(entry: &Value, time: EntryTime, context: &str) {
    let value = &entry["time"];
    let time_context = format!("{context}, the entry's `time`");
    match time {
        EntryTime::Recent => crate::api::assert_recent_rfc3339(value, 120, &time_context),
        EntryTime::Between { from, to } => {
            let text = value.as_str().unwrap_or_else(|| {
                panic!("{time_context}: expected an RFC 3339 time as a string, got {value}")
            });
            let seconds = crate::api::parse_rfc3339(text).unwrap_or_else(|| {
                panic!("{time_context}: expected an RFC 3339 time, got {text:?}")
            });
            assert!(
                (from - 1..=to + 1).contains(&seconds),
                "{time_context}: expected a time recorded during the request ({from}..={to} s), got {text:?}"
            );
        }
    }
}

/// Whether `answer` is one the contract gives no Operation log entry for:
/// a malformed call or an unknown transaction.
pub fn answer_unlogged(answer: &Value) -> bool {
    answer["error"]["kind"]
        .as_str()
        .is_some_and(|kind| matches!(kind, "malformed" | "no-transaction"))
}

/// Whether `operation` with `answer` is a call the contract gives no
/// Operation log entry for: `whoami` itself, a malformed call, or an
/// unknown transaction.
pub fn call_unlogged(operation: &str, answer: &Value) -> bool {
    operation == "whoami" || answer_unlogged(answer)
}

/// How an answer ended the Operation log entry of an operation that entered
/// the gateway. The shared mapping from an answer to the fields
/// `outcome`, `reason`, `error` and `ran`.
#[derive(Clone, Copy, Debug)]
pub enum LogEnding<'a> {
    Allowed,
    Refused { reason: &'a str },
    Failed { error: &'a str, ran: Option<bool> },
}

impl<'a> LogEnding<'a> {
    /// Classifies `answer`, failing with `context` when it is neither an
    /// `ok`, a refusal nor an error.
    pub fn of(answer: &'a Value, context: &str) -> Self {
        if answer["ok"].is_object() {
            Self::Allowed
        } else if answer["refused"].is_object() {
            let reason = answer["refused"]["refusal"]["reason"]
                .as_str()
                .unwrap_or_else(|| {
                    panic!("{context}: expected a refusal with a reason, got {answer}")
                });
            Self::Refused { reason }
        } else if answer["error"].is_object() {
            let error = &answer["error"];
            let kind = error["kind"].as_str().unwrap_or_else(|| {
                panic!("{context}: expected an error with a kind, got {answer}")
            });
            let (error, ran): (&'a str, Option<bool>) = match kind {
                "statement" => ("statement", Some(false)),
                "read-only-resource" => ("read-only-resource", Some(false)),
                "database" => (
                    error["code"].as_str().unwrap_or_else(|| {
                        panic!("{context}: expected a database error with a code, got {answer}")
                    }),
                    None,
                ),
                "limit" => (
                    error["limit"].as_str().unwrap_or_else(|| {
                        panic!("{context}: expected a limit error with a limit, got {answer}")
                    }),
                    None,
                ),
                other => (other, None),
            };
            Self::Failed { error, ran }
        } else {
            panic!("{context}: expected an ok, refused or error answer, got {answer}")
        }
    }

    /// Builds the expected entry for `base`'s attribution and operation
    /// fields with this ending's `outcome`, `reason`, `error`, `ran` and
    /// null `rows`.
    pub fn apply<'b>(self, base: &Expected<'b>) -> Expected<'b>
    where
        'a: 'b,
    {
        let (outcome, reason, error, ran) = match self {
            Self::Allowed => ("allowed", None, None, Some(true)),
            Self::Refused { reason } => ("refused", Some(reason), None, Some(false)),
            Self::Failed { error, ran } => ("failed", None, Some(error), ran),
        };
        Expected {
            request: base.request,
            user: base.user,
            application: base.application,
            version: base.version,
            resource: base.resource,
            actor: base.actor,
            own_database: base.own_database,
            operation: base.operation,
            statement: base.statement,
            outcome,
            reason,
            error,
            ran,
            rows: None,
        }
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
    let mut matched = 0;
    for ((user, application), (response, answers)) in requests.iter().zip(responses) {
        matched += assert_entries_for_answers(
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
    matched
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
    match LogEnding::of(answer, context) {
        LogEnding::Allowed => {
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
        }
        ending => ending.apply(&base),
    }
}

/// Checks every field of `entry` that `want` fixes, except `time` which
/// [`assert_entry`] checks as recent RFC 3339. Returns the first field that
/// differs, in the same words as `assert_entry` fails with.
pub(super) fn check_fields(entry: &Value, want: &Expected<'_>) -> Result<(), String> {
    if !entry["id"].is_u64() {
        return Err("expected a numeric `id`".to_owned());
    }
    match want.request {
        Some(request) if entry["request"].as_str() != Some(request) => {
            return Err(
                "expected `request` to be the request's id (or null with no request)".to_owned(),
            );
        }
        None if !absent_or_null(entry, "request") => {
            return Err(
                "expected `request` to be the request's id (or null with no request)".to_owned(),
            );
        }
        _ => {}
    }
    match want.user {
        Some(user) if entry["user"].as_str() != Some(user) => {
            return Err("expected `user` to be the User's id (or null with no request)".to_owned());
        }
        None if !absent_or_null(entry, "user") => {
            return Err("expected `user` to be the User's id (or null with no request)".to_owned());
        }
        _ => {}
    }
    if entry["application"].as_str() != Some(want.application) {
        return Err("expected `application` to name the Application".to_owned());
    }
    if entry["version"].as_u64() != Some(want.version) {
        return Err("expected `version` to be the Version's number".to_owned());
    }
    match want.resource {
        Some(resource) if entry["resource"].as_str() != Some(resource) => {
            return Err("expected `resource` to name the Resource asked for".to_owned());
        }
        None if !absent_or_null(entry, "resource") => {
            return Err("expected `resource` null for the own database".to_owned());
        }
        _ => {}
    }
    if let Some(actor) = want.actor
        && entry["actor"].as_str() != Some(actor)
    {
        return Err(format!("expected `actor` {actor:?}"));
    }
    if let Some(own) = want.own_database
        && entry["own_database"].as_bool() != Some(own)
    {
        return Err(format!("expected `own_database` {own}"));
    }
    if entry["operation"].as_str() != Some(want.operation) {
        return Err(format!("expected `operation` {:?}", want.operation));
    }
    match want.statement {
        Some(statement) if entry["statement"].as_str() != Some(statement) => {
            return Err(format!("expected `statement` {statement:?}"));
        }
        _ if !entry["statement"].is_string() => {
            return Err("expected `statement` as a string".to_owned());
        }
        _ => {}
    }
    if entry["outcome"].as_str() != Some(want.outcome) {
        return Err(format!("expected `outcome` {:?}", want.outcome));
    }
    match want.reason {
        Some(reason) if entry["reason"].as_str() != Some(reason) => {
            return Err(format!("expected `reason` {reason:?}"));
        }
        None if !absent_or_null(entry, "reason") => {
            return Err("expected no `reason` unless refused".to_owned());
        }
        _ => {}
    }
    match want.error {
        Some(error) if entry["error"].as_str() != Some(error) => {
            return Err(format!("expected `error` {error:?}"));
        }
        None if !absent_or_null(entry, "error") => {
            return Err("expected no `error` unless failed".to_owned());
        }
        _ => {}
    }
    if want.ran == Some(true) {
        if !entry["duration_ms"].is_u64() {
            return Err(
                "expected `duration_ms`, a whole number of milliseconds, for a statement that ran"
                    .to_owned(),
            );
        }
        match want.rows {
            Some(rows) if entry["rows"].as_u64() != Some(rows) => {
                return Err(format!("expected `rows` {rows}"));
            }
            None if !(entry["rows"].is_u64() || entry["rows"].is_null()) => {
                return Err("expected `rows` to be a number or null".to_owned());
            }
            _ => {}
        }
    } else if want.ran == Some(false)
        && (!entry["rows"].is_null() || !entry["duration_ms"].is_null())
    {
        return Err(
            "expected `rows` and `duration_ms` null for a statement that did not run".to_owned(),
        );
    }
    Ok(())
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
