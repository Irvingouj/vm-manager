//! What the tests of "What Platform administrators see and stop" share
//! (CONTRACT.md, that section): a program with the stand-in sign-in and a
//! Platform administrators' Group, the list of every Application read a
//! page at a time, disabling and enabling, what a disabled Application
//! answers (a page, or one plain sentence), usage counted and placed on
//! past days in `application_usage` as the Postgres administrator, the
//! Operation log read with its filters and paged by `before`, and the
//! fixture that holds a request in its code as long as it is asked
//! (`fixtures/waits.js`).

use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::api::{
    Api, assert_api_error, assert_json_content_type, assert_recent_rfc3339, parse_rfc3339,
};
use crate::http::{Response, User};
use crate::logs::encode;
use crate::people::administrator;
use crate::records::event;
use crate::sql::Sql;
use crate::tool::{Machine, Run};
use crate::vm::{Vm, VmOptions};
use crate::wait::poll_until;

/// The list of every Application.
pub const LIST: &str = "/v1/admin/applications";

/// The Operation log.
pub const OPERATION_LOG: &str = "/v1/operation-log";

/// The fixture that holds its request in its code: `GET /?ms=<n>` prints
/// `waits: began <path>`, waits, prints `waits: done`, calls `whoami` and
/// answers. Any path; `/now` answers at once (it waits 0 ms).
pub const WAITS: &str = "waits.js";

/// The members of each Application of [`LIST`], sorted.
pub const LISTED_KEYS: [&str; 13] = [
    "address",
    "contributors",
    "created_at",
    "created_by",
    "declared_access",
    "declared_more",
    "description",
    "disabled",
    "latest_version",
    "name",
    "serving_version",
    "shared_with",
    "usage",
];

/// [`LISTED_KEYS`] as a list.
pub fn listed_keys() -> Vec<&'static str> {
    LISTED_KEYS.to_vec()
}

/// How a command of the tool is asked to print what it did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Printed {
    /// In words, for a person.
    Words,
    /// With `--json`.
    Json,
}

impl Printed {
    /// Both, words first.
    pub const BOTH: [Self; 2] = [Self::Words, Self::Json];

    /// What it adds to a command line as a test's message shows it:
    /// `" --json"`, or nothing.
    pub fn flag(self) -> &'static str {
        match self {
            Self::Words => "",
            Self::Json => " --json",
        }
    }
}

/// `vibe admin <args>`, printed as asked.
pub fn admin_run(machine: &Machine, args: &[&str], printed: Printed) -> Run {
    let mut all = vec!["admin"];
    all.extend_from_slice(args);
    if printed == Printed::Json {
        all.push("--json");
    }
    machine.run(&all)
}

/// `vibe admin <args> --json`.
pub fn json_run(machine: &Machine, args: &[&str]) -> Run {
    admin_run(machine, args, Printed::Json)
}

/// `vibe admin <args>` in words.
pub fn words_run(machine: &Machine, args: &[&str]) -> Run {
    admin_run(machine, args, Printed::Words)
}

/// The most pages [`tool_operation_log`] follows before failing: a bound on
/// a page loop that follows only `earlier`.
pub const OPERATION_LOG_MAX_PAGES: usize = 200;

/// Runs `vibe admin operation-log <filters> --limit <limit> [--before
/// <before>] --json` on `machine` as a Platform administrator and returns
/// the run; the caller audits its output before parsing it.
pub fn operation_log_run(
    machine: &Machine,
    filters: &[&str],
    before: Option<u64>,
    limit: u32,
) -> Run {
    assert!(
        (1..=1000).contains(&limit),
        "the Operation log limit must be 1 to 1000, got {limit}"
    );
    let mut args = vec!["operation-log"];
    args.extend_from_slice(filters);
    args.push("--limit");
    let limit_text = limit.to_string();
    args.push(&limit_text);
    let before_text = before.map(|id| id.to_string());
    if let Some(text) = &before_text {
        args.push("--before");
        args.push(text);
    }
    json_run(machine, &args)
}

/// Parses one page of `vibe admin operation-log --json` after its output has
/// been audited, taking its entries and `earlier` out of the parsed object
/// without copying them. Fails unless the page is exactly `{ "entries":
/// [ ... ], "earlier": <id> | null }`, every entry has a positive id and
/// entries are oldest first with strictly increasing ids; with `before`,
/// every id is strictly below it; and a non-null `earlier` equals the first
/// entry id of the page.
fn parse_operation_log_page(
    run: &Run,
    before: Option<u64>,
    limit: u32,
    context: &str,
) -> (Vec<Value>, Option<u64>) {
    let mut body = run.ok_json();
    let object = body.as_object_mut().unwrap_or_else(|| {
        panic!(
            "{context}: expected one JSON object from `vibe admin operation-log`\n{}",
            run.describe()
        )
    });
    let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["earlier", "entries"],
        "{context}: expected exactly `entries` and `earlier`\n{}",
        run.describe()
    );
    let earlier_value = object.remove("earlier").unwrap_or_else(|| {
        panic!(
            "{context}: expected an `earlier` member\n{}",
            run.describe()
        )
    });
    let entries_value = object.remove("entries").unwrap_or_else(|| {
        panic!(
            "{context}: expected an `entries` member\n{}",
            run.describe()
        )
    });
    let entries = match entries_value {
        Value::Array(entries) => entries,
        other => panic!(
            "{context}: expected `entries` an array, got {other}\n{}",
            run.describe()
        ),
    };
    let earlier = match earlier_value {
        Value::Null => None,
        Value::Number(number) => match number.as_u64() {
            Some(id) if id > 0 => Some(id),
            _ => panic!(
                "{context}: expected `earlier` a positive whole id or null, got {number}\n{}",
                run.describe()
            ),
        },
        other => panic!(
            "{context}: expected `earlier` a positive whole id or null, got {other}\n{}",
            run.describe()
        ),
    };
    assert!(
        entries.len() <= usize::try_from(limit).unwrap_or(usize::MAX),
        "{context}: expected at most {limit} entries in one page, got {}\n{}",
        entries.len(),
        run.describe()
    );
    let mut ids = Vec::with_capacity(entries.len());
    for entry in &entries {
        let id = entry
            .get("id")
            .and_then(Value::as_u64)
            .filter(|id| *id > 0)
            .unwrap_or_else(|| {
                panic!(
                    "{context}: expected each entry to have a positive whole `id`, got {entry}\n{}",
                    run.describe()
                )
            });
        ids.push(id);
    }
    assert!(
        ids.windows(2).all(|pair| pair[0] < pair[1]),
        "{context}: expected entries oldest first with strictly increasing ids, got {ids:?}\n{}",
        run.describe()
    );
    if let Some(before_id) = before {
        assert!(
            ids.iter().all(|id| *id < before_id),
            "{context}: expected every id below `before` {before_id}, got {ids:?}\n{}",
            run.describe()
        );
    }
    if let Some(earlier_id) = earlier {
        let first = ids.first().copied().unwrap_or_else(|| {
            panic!(
                "{context}: expected no `earlier` on an empty page, got {earlier_id}\n{}",
                run.describe()
            )
        });
        assert_eq!(
            earlier_id,
            first,
            "{context}: expected `earlier` to equal the first entry id of this page, got {earlier_id} with ids {ids:?}\n{}",
            run.describe()
        );
    }
    (entries, earlier)
}

/// Every Operation log entry the signed-in machine can read through `vibe
/// admin operation-log <filters> --json`, paged by `--before` in pages of at
/// most `limit` (1 to 1000), as the API answers them: oldest first.
/// `audit` is called with each page's raw `Run` and a safe label before the
/// output is parsed or any assertion can show it.
pub fn tool_operation_log(
    machine: &Machine,
    filters: &[&str],
    limit: u32,
    audit: &mut dyn FnMut(&Run, &str),
) -> Vec<Value> {
    let mut pages: Vec<Vec<Value>> = Vec::new();
    let mut before: Option<u64> = None;
    let mut finished = false;
    for page_number in 1..=OPERATION_LOG_MAX_PAGES {
        let run = operation_log_run(machine, filters, before, limit);
        let context = format!(
            "page {page_number} of `vibe admin operation-log {} --json`",
            filters.join(" ")
        );
        audit(&run, &context);
        let (entries, earlier) = parse_operation_log_page(&run, before, limit, &context);
        pages.push(entries);
        before = earlier;
        if before.is_none() {
            finished = true;
            break;
        }
    }
    assert!(
        finished,
        "expected the Operation log to reach its oldest matching entry within {OPERATION_LOG_MAX_PAGES} pages of {limit} entries"
    );
    pages.reverse();
    let all: Vec<Value> = pages.into_iter().flatten().collect();
    let mut ids = Vec::with_capacity(all.len());
    for entry in &all {
        let id = entry
            .get("id")
            .and_then(Value::as_u64)
            .filter(|id| *id > 0)
            .unwrap_or_else(|| {
                panic!(
                    "expected each Operation log entry to have a positive whole `id`, got {entry}"
                )
            });
        ids.push(id);
    }
    assert!(
        ids.windows(2).all(|pair| pair[0] < pair[1]),
        "expected the pages oldest first to give every Operation log entry once in increasing id order, got {ids:?}"
    );
    all
}

/// How long the contract gives a counted request to show in `usage`.
pub const USAGE_PROMISED: Duration = Duration::from_secs(15);

/// How long a test waits for usage before it fails: the promise and some
/// slack for a loaded machine, so that a late count is told apart from one
/// that never comes.
pub const USAGE_WAIT: Duration = Duration::from_secs(25);

/// What the tests allow it on a loaded machine (the gate runs many
/// programs at once): the promise and one second more.
pub const IN_FLIGHT_ALLOWED: Duration = Duration::from_secs(2);

/// The options of every program of these tests: the stand-in, the
/// administrators' Group, and `--public-scheme http` (the Dashboard's
/// address is then `http://dashboard.<domain>:<port>`).
pub fn options() -> VmOptions {
    crate::dashboard::stand_in_options()
}

/// A program with [`options`].
pub fn start() -> Vm {
    Vm::start(&options())
}

/// A program with [`options`]; alice owns `board`, with one Version
/// (`fixtures/which-version.js` marked `one`).
pub fn start_with_board() -> Vm {
    let vm = start();
    vm.api_as(&crate::people::alice())
        .create_with_bundle("board", &crate::api::marked_bundle("one"));
    vm
}

/// `POST /v1/applications/<name>/disable` with `{}`.
pub fn disable(vm: &Vm, user: &User, name: &str) -> Response {
    vm.api_as(user)
        .post(&format!("/v1/applications/{name}/disable"), &json!({}))
}

/// `POST /v1/applications/<name>/enable` with `{}`.
pub fn enable(vm: &Vm, user: &User, name: &str) -> Response {
    vm.api_as(user)
        .post(&format!("/v1/applications/{name}/enable"), &json!({}))
}

/// Disables `name` as [`administrator`], failing the test with the
/// program's log unless it is `200`; returns the answer.
pub fn disable_ok(vm: &Vm, name: &str) -> Value {
    let answer = disable(vm, &administrator(), name);
    if answer.status != 200 {
        vm.fail(&format!(
            "expected `200` disabling {name:?} as a Platform administrator, got\n{}",
            answer.describe()
        ));
    }
    answer.json()
}

/// Enables `name` as [`administrator`], failing unless it is `200`.
pub fn enable_ok(vm: &Vm, name: &str) -> Value {
    let answer = enable(vm, &administrator(), name);
    if answer.status != 200 {
        vm.fail(&format!(
            "expected `200` enabling {name:?} as a Platform administrator, got\n{}",
            answer.describe()
        ));
    }
    answer.json()
}

/// Fails unless `disabled` is `{ "since": <a recent RFC 3339 time>, "by":
/// by }` and nothing else; returns `since`.
pub fn assert_disabled_member(disabled: &Value, by: &str, context: &str) -> String {
    let mut keys: Vec<&str> = disabled
        .as_object()
        .map(|o| o.keys().map(String::as_str).collect())
        .unwrap_or_default();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["by", "since"],
        "{context}: expected `disabled` to be {{ since, by }}, got {disabled}"
    );
    assert_eq!(
        disabled["by"].as_str(),
        Some(by),
        "{context}: expected `disabled.by` to be the Platform administrator who disabled it, got {disabled}"
    );
    assert_recent_rfc3339(
        &disabled["since"],
        300,
        &format!("{context}: disabled.since"),
    );
    disabled["since"].as_str().unwrap_or_default().to_owned()
}

/// `GET /v1/admin/applications<query>` as this User; `query` is empty or
/// begins with `?`.
pub fn list(vm: &Vm, user: &User, query: &str) -> Response {
    vm.api_as(user).get(&format!("{LIST}{query}"))
}

/// One page of [`LIST`] as [`administrator`], which must be `200`, JSON,
/// exactly `{ applications, next }`, each Application with exactly the
/// members of [`listed_keys`].
pub fn list_page(vm: &Vm, query: &str) -> Value {
    let answer = list(vm, &administrator(), query);
    if answer.status != 200 {
        vm.fail(&format!(
            "expected `200` reading {LIST}{query} as a Platform administrator, got\n{}",
            answer.describe()
        ));
    }
    assert_json_content_type(&answer);
    let body = answer.json();
    let mut keys: Vec<&str> = body
        .as_object()
        .map(|o| o.keys().map(String::as_str).collect())
        .unwrap_or_default();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["applications", "next"],
        "expected exactly {{ applications, next }} from {LIST}{query}, got {body}"
    );
    assert!(
        body["next"].is_null() || body["next"].is_string(),
        "expected `next` a name or null, got {body}"
    );
    let applications = body["applications"]
        .as_array()
        .unwrap_or_else(|| panic!("expected `applications` an array, got {body}"));
    for application in applications {
        let mut keys: Vec<&str> = application
            .as_object()
            .map(|o| o.keys().map(String::as_str).collect())
            .unwrap_or_default();
        keys.sort_unstable();
        assert_eq!(
            keys,
            listed_keys(),
            "expected each Application of {LIST} to have exactly the contract's members, got {application}"
        );
    }
    body
}

/// Every Application of [`LIST`], read with `?limit=<limit>` and then
/// `after=<next>` until `next` is null; also the pages, as names.
pub fn every_application(vm: &Vm, limit: usize) -> (Vec<Value>, Vec<Vec<String>>) {
    let mut all = Vec::new();
    let mut pages = Vec::new();
    let mut query = format!("?limit={limit}");
    for _ in 0..10_000 {
        let page = list_page(vm, &query);
        let applications = page["applications"].as_array().cloned().unwrap_or_default();
        pages.push(names(&applications));
        all.extend(applications);
        match page["next"].as_str() {
            Some(next) => query = format!("?limit={limit}&after={}", encode(next)),
            None => return (all, pages),
        }
    }
    panic!("the harness's own bound: more than 10,000 pages of {LIST}");
}

/// The `name` of each Application.
pub fn names(applications: &[Value]) -> Vec<String> {
    applications
        .iter()
        .map(|a| a["name"].as_str().unwrap_or_default().to_owned())
        .collect()
}

/// The Application `name` as [`LIST`] has it; fails unless it is there
/// exactly once.
pub fn listed(vm: &Vm, name: &str) -> Value {
    let (all, _) = every_application(vm, 100);
    let found: Vec<&Value> = all.iter().filter(|a| a["name"] == name).collect();
    match found.as_slice() {
        [one] => (*one).clone(),
        _ => vm.fail(&format!(
            "expected {name:?} exactly once in {LIST}, found it {} times",
            found.len()
        )),
    }
}

/// The `usage` of `name` in [`LIST`].
pub fn usage_of(vm: &Vm, name: &str) -> Value {
    listed(vm, name)["usage"].clone()
}

/// Polls [`usage_of`] until `requests` and `users` are these, at most
/// [`USAGE_WAIT`]; returns the usage and how long it took. Fails, with the
/// last usage read, when it never comes.
pub fn wait_for_usage(vm: &Vm, name: &str, requests: u64, users: u64) -> (Value, Duration) {
    let began = Instant::now();
    let is_these = |usage: &Value| {
        usage["requests"].as_u64() == Some(requests) && usage["users"].as_u64() == Some(users)
    };
    let usage = poll_until(
        USAGE_WAIT,
        Duration::from_millis(250),
        || usage_of(vm, name),
        is_these,
    );
    if !is_these(&usage) {
        vm.fail(&format!(
            "expected the usage of {name:?} to be {requests} requests by {users} Users within {USAGE_WAIT:?} (the contract promises {USAGE_PROMISED:?}), it is {usage}"
        ));
    }
    (usage, began.elapsed())
}

/// The harness's superuser on this program's platform database.
pub fn platform_sql(vm: &Vm) -> Sql {
    Sql::connect(vm.platform().url()).unwrap_or_else(|e| {
        panic!(
            "the harness cannot reach the platform database {:?}: {e}",
            vm.platform()
        )
    })
}

/// Retention routes and clock for disposable installations.
pub fn deletion(name: &str) -> String {
    format!("/v1/applications/{name}/delete")
}

pub fn restoration(name: &str) -> String {
    format!("/v1/admin/applications/{name}/restore")
}

pub fn thirty_days_from_now() -> i64 {
    crate::clock::unix_seconds() + 30 * 86_400
}

pub fn check_deadline(answer: &Value, name: &str, earliest: i64) {
    let expires = answer["expires_at"].as_str().unwrap();
    assert_eq!(answer, &json!({"application":name,"expires_at":expires}));
    let seconds = parse_rfc3339(expires).unwrap();
    assert!(
        (earliest..=thirty_days_from_now()).contains(&seconds),
        "{answer}"
    );
}

pub fn delete(api: &Api<'_>, name: &str) -> Value {
    let earliest = thirty_days_from_now();
    let answer = api
        .post(&deletion(name), &json!({"confirm":name}))
        .expect_status(200)
        .json();
    check_deadline(&answer, name, earliest);
    answer
}

pub fn restore(vm: &Vm, name: &str) {
    let response = vm
        .api_as(&administrator())
        .post(&restoration(name), &json!({}));
    assert_eq!(
        response.expect_status(200).json(),
        json!({"application":name})
    );
}

pub fn expire_and_restart(vm: Vm, name: &str) -> Vm {
    stop_and_expire(vm, name).start()
}

pub fn stop_and_expire(vm: Vm, name: &str) -> crate::storage::Stopped {
    let sql = platform_sql(&vm);
    let stopped = crate::storage::kill(vm);
    set_expiry_in_past(&sql, name, 1);
    stopped
}

pub fn set_expiry_in_past(sql: &Sql, name: &str, days_ago: u32) {
    // A schema keeping both instants may enforce their order or distance.
    let deletion_time = if sql
        .value(
            "SELECT 1 FROM information_schema.columns
        WHERE table_name='applications' AND column_name='deleted_at'",
        )
        .is_some()
    {
        format!("deleted_at = now() - interval '{} days',", days_ago + 30)
    } else {
        String::new()
    };
    let changed = sql.batch(&format!(
        "UPDATE applications SET {deletion_time}
         expires_at = now() - interval '{days_ago} days'
         WHERE name={} AND expires_at > now() RETURNING 1",
        literal(name)
    ));
    assert_eq!(changed.len(), 1);
}

pub fn expire(sql: &Sql, name: &str) {
    set_expiry_in_past(sql, name, 1);
}

/// Wait for the running installation to release Alice's expired board.
pub fn expire_board(vm: &Vm, sql: &Sql) {
    delete(&vm.api_as(&crate::people::alice()), "board");
    expire(sql, "board");
    crate::wait::until(
        "release of board",
        Duration::from_secs(30),
        Duration::from_millis(20),
        || sql.value("SELECT 1 WHERE NOT EXISTS (SELECT FROM applications WHERE name='board')"),
    );
}

pub fn restart_after_expiry(vm: Vm, name: &str) -> Vm {
    let vm = expire_and_restart(vm, name);
    let admin = vm.api_as(&administrator());
    assert_api_error(
        &admin.post(&restoration(name), &json!({})),
        404,
        "not-found",
    );
    vm
}

pub fn create_when_free(create: impl Fn() -> Response) {
    crate::wait::until(
        "expired Application name released",
        Duration::from_secs(30),
        Duration::from_millis(150),
        || {
            let created = create();
            if created.status == 201 {
                return Some(());
            }
            assert_api_error(&created, 409, "name-taken");
            None
        },
    );
}

/// Undo the private Storage root binding step (32) on a stopped,
/// disposable installation.
pub fn revert_private_storage_step(sql: &Sql) {
    sql.batch(
        "BEGIN;
         DROP TABLE private_storage_root;
         DELETE FROM structure_steps WHERE number=32;
         COMMIT",
    );
    assert_eq!(
        sql.value("SELECT max(number) FROM structure_steps")
            .as_deref(),
        Some("31")
    );
}

/// Undo the retention period setting step (31), together with the
/// private Storage root binding step above it, on a stopped, disposable
/// installation.
pub fn revert_retention_setting_step(sql: &Sql) {
    revert_private_storage_step(sql);
    sql.batch(
        "BEGIN;
         DROP TABLE retention;
         DELETE FROM structure_steps WHERE number=31;
         COMMIT",
    );
    assert_eq!(
        sql.value("SELECT max(number) FROM structure_steps")
            .as_deref(),
        Some("30")
    );
}

/// Undo hosted Git on a stopped, disposable installation with no pushes,
/// together with the newer retention period setting step above it.
pub fn revert_hosted_git_step(sql: &Sql) {
    revert_retention_setting_step(sql);
    sql.batch(
        "BEGIN;
         ALTER TABLE versions DROP COLUMN hosted_receipt;
         DROP TABLE external_git_bindings;
         DROP TABLE hosted_git_pushes;
         DROP TABLE hosted_git_store;
         DELETE FROM structure_steps WHERE number=30;
         COMMIT",
    );
    assert_eq!(
        sql.value("SELECT max(number) FROM structure_steps")
            .as_deref(),
        Some("29")
    );
}

/// Return a stopped, disposable installation with no deleted Applications
/// to the schema before retention. Both upgrade fixtures start from here.
pub fn revert_retention_step(sql: &Sql) {
    revert_hosted_git_step(sql);
    sql.batch(
        "BEGIN;
         DROP INDEX application_sessions_by_name;
         DROP INDEX session_codes_by_name;
         ALTER TABLE session_codes DROP COLUMN application_id;
         ALTER TABLE jobs DROP COLUMN application_id,
            ADD CONSTRAINT jobs_application_fkey FOREIGN KEY (application)
                REFERENCES applications(name);
         ALTER TABLE applications DROP COLUMN IF EXISTS deleted_at,
            DROP COLUMN expires_at, DROP COLUMN retiring, DROP COLUMN private_by_id;
         DELETE FROM structure_steps WHERE number=29;
         COMMIT",
    );
    assert_eq!(
        sql.value("SELECT max(number) FROM structure_steps")
            .as_deref(),
        Some("28")
    );
}

/// Puts `new` in every text cell of the platform database's own tables
/// (schema `public`) that holds exactly `current`, as the harness's
/// superuser: a stored name made to break today's rule, which no write of
/// the program can make. Answers how many cells it changed. The program
/// holds some of what it stores in memory: start it again on the same
/// platform database afterwards.
pub fn rewrite_stored_text(vm: &Vm, current: &str, new: &str) -> usize {
    let platform = platform_sql(vm);
    let cells: Vec<(String, String)> = platform
        .batch(
            "SELECT table_name, column_name FROM information_schema.columns
             WHERE table_schema = 'public' AND data_type IN ('text', 'character varying')",
        )
        .into_iter()
        .filter_map(|row| {
            let mut row = row.into_iter();
            Some((row.next()??, row.next()??))
        })
        .collect();
    let was = crate::body::hex(current.as_bytes());
    let now = crate::body::hex(new.as_bytes());
    let mut changed = 0;
    for (table, column) in cells {
        let rows = platform
            .value(&format!(
                "WITH c AS (UPDATE \"{table}\" SET \"{column}\" = convert_from(decode('{now}', 'hex'), 'UTF8')
                 WHERE \"{column}\" = convert_from(decode('{was}', 'hex'), 'UTF8') RETURNING 1)
                 SELECT count(*)::text FROM c"
            ))
            .and_then(|n| n.parse::<usize>().ok())
            .unwrap_or(0);
        changed += rows;
    }
    changed
}

/// Writes `text` into `column` (`description`, `owner` or `contact`) of the
/// Resource `name`'s row at the platform database, as the harness's
/// superuser, as a Resource registered before the bounds on a Resource's
/// text would hold it. The program serves Resources from memory: stop it
/// and start it again on the same platform database to have it hold the row.
pub fn set_resource_text_by_hand(vm: &Vm, name: &str, column: &str, text: &str) {
    assert!(
        matches!(column, "description" | "owner" | "contact"),
        "the harness's own check: {column:?} is not a text column of a Resource"
    );
    let hex = crate::body::hex(text.as_bytes());
    let platform = platform_sql(vm);
    platform.batch(&format!(
        "UPDATE resources SET {column} = convert_from(decode('{hex}', 'hex'), 'UTF8') WHERE name = '{name}'"
    ));
    assert_eq!(
        platform.value(&format!(
            "SELECT count(*)::text FROM resources WHERE name = '{name}' AND {column} = convert_from(decode('{hex}', 'hex'), 'UTF8')"
        )),
        Some("1".to_owned()),
        "the harness's own check: the row of {name:?} holds the text written by hand"
    );
}

/// The UTC day `days_ago` days before today's, as `YYYY-MM-DD`, as the
/// platform database's clock says it.
pub fn utc_day(sql: &Sql, days_ago: u32) -> String {
    sql.value(&format!(
        "SELECT ((now() AT TIME ZONE 'UTC')::date - {days_ago})::text"
    ))
    .unwrap_or_else(|| panic!("the harness's own check: no date from the platform database"))
}

/// Places `requests` counted requests of `user` on `application`, on the
/// UTC day `days_ago` days before today, in `application_usage`, as the
/// Postgres administrator (CONTRACT.md: "the tests read and write this
/// table").
pub fn place_usage(vm: &Vm, application: &str, days_ago: u32, user: &str, requests: u64) {
    let sql = platform_sql(vm);
    let day = utc_day(&sql, days_ago);
    sql.batch(&format!(
        "INSERT INTO application_usage (application, day, user_id, requests) VALUES ({}, DATE {}, {}, {requests})",
        literal(application),
        literal(&day),
        literal(user)
    ));
}

/// The rows of `application_usage` for `application` as (day, user,
/// requests), by day and user.
pub fn usage_rows(vm: &Vm, application: &str) -> Vec<(String, String, u64)> {
    platform_sql(vm)
        .batch(&format!(
            "SELECT day::text, user_id, requests::text FROM application_usage WHERE application = {} ORDER BY 1, 2",
            literal(application)
        ))
        .into_iter()
        .map(|row| {
            let mut cells = row.into_iter().map(Option::unwrap_or_default);
            (
                cells.next().unwrap_or_default(),
                cells.next().unwrap_or_default(),
                cells.next().unwrap_or_default().parse().unwrap_or_default(),
            )
        })
        .collect()
}

/// A SQL string literal.
pub fn literal(text: &str) -> String {
    format!("'{}'", text.replace('\'', "''"))
}

/// The one sentence a disabled Application answers to a request that is
/// not a page.
pub fn disabled_sentence(application: &str) -> String {
    format!("The Application {application} has been disabled by a Platform administrator.")
}

/// Fails unless the answer is a disabled Application's to a request that
/// is not a page: `503`, `text/plain`, 1 to 200 bytes, exactly the one
/// sentence and a line end, no `retry-after`.
pub fn assert_disabled_plain(response: &Response, application: &str, context: &str) {
    assert!(
        response.status == 503,
        "{context}: expected the `503` of a disabled Application, got\n{}",
        response.describe()
    );
    assert!(
        response
            .header("content-type")
            .is_some_and(|t| t.to_ascii_lowercase().starts_with("text/plain")),
        "{context}: expected `text/plain`, got\n{}",
        response.describe()
    );
    let text = response.text();
    assert!(
        (1..=200).contains(&response.body().len()),
        "{context}: expected 1 to 200 bytes, got {}\n{}",
        response.body().len(),
        response.describe()
    );
    assert!(
        text.ends_with('\n')
            && text.trim_end_matches(['\r', '\n']) == disabled_sentence(application),
        "{context}: expected exactly {:?} and a line end, got {text:?}",
        disabled_sentence(application)
    );
    assert_no_retry_after(response, context);
}

/// Fails if the answer has `retry-after`.
pub fn assert_no_retry_after(response: &Response, context: &str) {
    assert!(
        response.header("retry-after").is_none(),
        "{context}: a disabled Application's `503` does not say to try again shortly: expected no `retry-after`, got\n{}",
        response.describe()
    );
}

/// Fails unless the `request` record of this answer names the Application,
/// `version` null, `status` 503 and the User, and no code of the
/// Application ran for it.
pub fn assert_disabled_record(
    vm: &Vm,
    response: &Response,
    application: &str,
    user: &str,
    context: &str,
) {
    let records = vm.records_of(response);
    let record = &records.request;
    assert_eq!(
        record["application"].as_str(),
        Some(application),
        "{context}: expected the `request` record to name the Application, got {record}"
    );
    assert!(
        record.get("version").is_some_and(Value::is_null),
        "{context}: expected `version` null in the `request` record, got {record}"
    );
    assert_eq!(
        record["status"].as_u64(),
        Some(503),
        "{context}: expected `status` 503 in the `request` record, got {record}"
    );
    assert_eq!(
        crate::records::user_of(record),
        Some(user),
        "{context}: expected the `request` record to name the User, got {record}"
    );
    records.assert_no_application_code_ran();
}

/// Fails unless the answer is a disabled Application's page: `503`, the
/// headers of every page of the platform's own, an `<h1>` saying it is
/// disabled, the Application named, a Platform administrator and IT
/// named, whom the person is signed in as (`shown`), an element
/// `data-vm-disabled="<application>"`, none of `hidden`, no
/// `retry-after`.
pub fn assert_disabled_page(
    response: &Response,
    application: &str,
    shown: &[&str],
    hidden: &[&str],
    context: &str,
) {
    assert!(
        response.status == 503,
        "{context}: expected the `503` page of a disabled Application, got\n{}",
        response.describe()
    );
    crate::sharing::assert_own_page_headers(response, context);
    assert_no_retry_after(response, context);
    let html = response.text();
    let document = crate::page::Document::parse(&html);
    let root = document.root();
    let h1: Vec<String> = root
        .named("h1")
        .iter()
        .map(crate::page::Element::text)
        .collect();
    assert!(
        h1.len() == 1 && h1[0].to_lowercase().contains("disabled"),
        "{context}: expected one `<h1>` saying the Application is disabled, got {h1:?}\n{html}"
    );
    let marked = root.with_attr_value("data-vm-disabled", application);
    assert_eq!(
        marked.len(),
        1,
        "{context}: expected one element with data-vm-disabled=\"{application}\"\n{html}"
    );
    let text = root.text();
    let lower = text.to_lowercase();
    assert!(
        text.contains(application),
        "{context}: expected the page to name the Application\n{html}"
    );
    assert!(
        lower.contains("platform administrator"),
        "{context}: expected the page to say that a Platform administrator stopped it\n{html}"
    );
    assert!(
        text.contains("IT"),
        "{context}: expected the page to say to ask the company's IT\n{html}"
    );
    for value in shown {
        assert!(
            text.contains(value),
            "{context}: expected the page to say whom the person is signed in as ({value:?})\n{html}"
        );
    }
    for value in hidden {
        assert!(
            !html.contains(value),
            "{context}: expected the page to hold nothing of {value:?} (no administrator, no since, no by)\n{html}"
        );
    }
}

/// `GET /v1/operation-log<query>` as this User; `query` is empty or begins
/// with `?`.
pub fn operation_log(vm: &Vm, user: &User, query: &str) -> Response {
    vm.api_as(user).get(&format!("{OPERATION_LOG}{query}"))
}

/// One page of the Operation log as [`administrator`], which must be
/// `200`, exactly `{ entries, earlier }`, `earlier` an id or null.
pub fn log_page(vm: &Vm, query: &str) -> Value {
    let answer = operation_log(vm, &administrator(), query);
    if answer.status != 200 {
        vm.fail(&format!(
            "expected `200` reading the Operation log with {query:?}, got status {}\n{}",
            answer.status,
            answer.text().chars().take(2000).collect::<String>()
        ));
    }
    let body = answer.json();
    let mut keys: Vec<&str> = body
        .as_object()
        .map(|o| o.keys().map(String::as_str).collect())
        .unwrap_or_default();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["earlier", "entries"],
        "expected exactly {{ entries, earlier }} reading the Operation log with {query:?}"
    );
    assert!(
        body["earlier"].is_null() || body["earlier"].as_u64().is_some(),
        "expected `earlier` an id or null with {query:?}, got {}",
        body["earlier"]
    );
    body
}

/// The `id` of each entry.
pub fn ids(entries: &[Value]) -> Vec<u64> {
    entries
        .iter()
        .map(|e| {
            e["id"]
                .as_u64()
                .unwrap_or_else(|| panic!("expected each entry's `id` a number, got {e}"))
        })
        .collect()
}

/// Every entry matching `filters` (`a=b&c=d`, or empty), read with
/// `limit` and then `before=<earlier>` until `earlier` is null; the pages
/// as ids, newest page first. Each page must be oldest first, and
/// `earlier` the id of its first entry.
pub fn every_entry(vm: &Vm, filters: &str, limit: usize) -> (Vec<Value>, Vec<Vec<u64>>) {
    let join = if filters.is_empty() { "" } else { "&" };
    let mut query = format!("?{filters}{join}limit={limit}");
    let mut all: Vec<Value> = Vec::new();
    let mut pages = Vec::new();
    for _ in 0..100_000 {
        let page = log_page(vm, &query);
        let entries = page["entries"].as_array().cloned().unwrap_or_default();
        let page_ids = ids(&entries);
        assert!(
            page_ids.windows(2).all(|w| w[0] < w[1]),
            "expected each page oldest first with {query:?}, got ids {page_ids:?}"
        );
        match page["earlier"].as_u64() {
            Some(earlier) => {
                assert_eq!(
                    Some(&earlier),
                    page_ids.first(),
                    "expected `earlier` to be the id of the first entry answered with {query:?}"
                );
                pages.push(page_ids);
                let mut older = entries;
                older.extend(all);
                all = older;
                query = format!("?{filters}{join}limit={limit}&before={earlier}");
            }
            None => {
                pages.push(page_ids);
                let mut older = entries;
                older.extend(all);
                return (older, pages);
            }
        }
    }
    panic!("the harness's own bound: more than 100,000 pages of the Operation log");
}

/// Microseconds since the epoch of an RFC 3339 time with up to six digits
/// of fraction.
pub fn micros(text: &str) -> Option<i128> {
    let seconds = crate::api::parse_rfc3339(text)?;
    let fraction = text
        .get(19..)
        .and_then(|rest| rest.strip_prefix('.'))
        .map(|rest| {
            rest.chars()
                .take_while(char::is_ascii_digit)
                .collect::<String>()
        })
        .unwrap_or_default();
    if fraction.len() > 6 {
        return None;
    }
    let padded = format!("{fraction:0<6}");
    Some(i128::from(seconds) * 1_000_000 + padded.parse::<i128>().ok()?)
}

/// The `event` records of the program's log with this name.
pub fn logged(vm: &Vm, wanted: &str) -> Vec<Value> {
    vm.records()
        .into_iter()
        .filter(|r| event(r) == wanted)
        .collect()
}

/// How many `request` records the program's log has: what tells whether a
/// command asked the installation anything.
pub fn request_records(vm: &Vm) -> usize {
    logged(vm, "request").len()
}

/// Waits until the program's log has a `printed` record of request `id`
/// whose message holds `text`, at most `within`.
pub fn wait_for_printed(vm: &Vm, id: &str, text: &str, within: Duration) {
    let found = poll_until(
        within,
        Duration::from_millis(20),
        || {
            vm.records().into_iter().any(|r| {
                event(&r) == "printed"
                    && r["request"].as_str() == Some(id)
                    && r["message"].as_str().is_some_and(|m| m.contains(text))
            })
        },
        |found| *found,
    );
    if !found {
        vm.fail(&format!(
            "expected a `printed` record of request {id:?} holding {text:?} within {within:?}"
        ));
    }
}

/// Fails unless the answer is the API's refusal `403`
/// `not-an-administrator`.
pub fn assert_not_an_administrator(response: &Response) {
    assert_api_error(response, 403, "not-an-administrator");
}

/// The same instant as `utc` (`...Z`), written with the offset `+01:00`.
pub fn shift_to_plus_one(utc: &str) -> String {
    let (Some(date), Some(hour), Some(rest)) = (
        utc.get(..11),
        utc.get(11..13),
        utc.get(13..utc.len().saturating_sub(1)),
    ) else {
        panic!("expected a time `YYYY-MM-DDTHH:MM:SS...Z`, got {utc:?}")
    };
    let hour: u32 = hour.parse().unwrap();
    assert!(
        hour < 23,
        "the harness's own bound: run this test before 23:00 UTC"
    );
    format!("{date}{:02}{rest}+01:00", hour + 1)
}
