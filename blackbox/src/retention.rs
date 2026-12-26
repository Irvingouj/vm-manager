//! What the tests of the retention period setting (#199) share
//! (CONTRACT.md, "Delete an Application, and restore it within the
//! retention period (#51): The retention period setting (#199)"):
//! `/v1/retention`, its default object and its responses, the deadline of
//! a deletion under a chosen period, the expiration stored by the platform
//! database, and the wording its documents and help must say.

use serde_json::{Value, json};

use crate::admin::literal;
use crate::api::{Api, parse_rfc3339};
use crate::clock::unix_seconds;
use crate::http::{Request, Response, User};
use crate::people::administrator;
use crate::sql::Sql;
use crate::vm::Vm;

/// The retention period setting.
pub const PATH: &str = "/v1/retention";

/// The default period, in days.
pub const DEFAULT_DAYS: u64 = 30;

/// The least period a Platform administrator can set, in days.
pub const LEAST_DAYS: u64 = 1;

/// The most period a Platform administrator can set, in days.
pub const MOST_DAYS: u64 = 365;

/// The members of `GET /v1/retention`, sorted.
pub const MEMBERS: [&str; 6] = ["days", "default", "least", "most", "set_at", "set_by"];

/// The members of a `PUT` or `DELETE /v1/retention` answer, sorted.
pub const CHANGED_MEMBERS: [&str; 7] = [
    "changed", "days", "default", "least", "most", "set_at", "set_by",
];

pub fn members() -> Vec<String> {
    MEMBERS.iter().map(|m| (*m).to_owned()).collect()
}

pub fn changed_members() -> Vec<String> {
    CHANGED_MEMBERS.iter().map(|m| (*m).to_owned()).collect()
}

/// A request to the retention path as `user`, or not signed in when `None`.
pub fn request(vm: &Vm, user: Option<&User>, method: &str) -> Request {
    let request = vm.api_request(PATH).method(method);
    match user {
        Some(user) => request.as_user(user),
        None => request,
    }
}

/// `GET /v1/retention` as `user`; the answer, which must be `200`.
pub fn read_response(vm: &Vm, user: &User) -> Response {
    let answer = request(vm, Some(user), "GET").send();
    if answer.status != 200 {
        vm.fail(&format!(
            "expected `200` for GET {PATH} as {:?}, got\n{}",
            user.id,
            answer.describe()
        ));
    }
    answer
}

/// `GET /v1/retention` as `user`; its object.
pub fn read(vm: &Vm, user: &User) -> Value {
    read_response(vm, user).json()
}

/// `GET /v1/retention` as `user`, answered at once without waiting for the
/// platform database; its object.
pub fn read_quickly(vm: &Vm, user: &User, context: &str) -> Value {
    let answer = crate::lost_answer::quickly(vm, &request(vm, Some(user), "GET"), context);
    assert_eq!(answer.status, 200, "{context}\n{}", answer.describe());
    answer.json()
}

/// `PUT /v1/retention` with `{ "days": days }` as `user`.
pub fn put_as(vm: &Vm, user: &User, days: &Value) -> Response {
    request(vm, Some(user), "PUT")
        .json(&json!({ "days": days }))
        .send()
}

/// `PUT /v1/retention` with this raw body as `user`.
pub fn put_body(vm: &Vm, user: &User, body: &str) -> Response {
    request(vm, Some(user), "PUT")
        .header("content-type", "application/json")
        .body(body)
        .send()
}

/// `DELETE /v1/retention` as `user`.
pub fn delete_as(vm: &Vm, user: &User) -> Response {
    request(vm, Some(user), "DELETE").send()
}

/// Sets the period to `days` as the Platform administrator, which must be
/// `200`; returns the answer's object.
pub fn set(vm: &Vm, days: u64) -> Value {
    let answer = put_as(vm, &administrator(), &json!(days));
    if answer.status != 200 {
        vm.fail(&format!(
            "expected `200` setting the retention period to {days} days, got\n{}",
            answer.describe()
        ));
    }
    answer.json()
}

/// Puts the period back to its default as the Platform administrator,
/// which must be `200`; returns the answer's object.
pub fn put_back(vm: &Vm) -> Value {
    let answer = delete_as(vm, &administrator());
    if answer.status != 200 {
        vm.fail(&format!(
            "expected `200` putting the retention period back, got\n{}",
            answer.describe()
        ));
    }
    answer.json()
}

/// The default retention object, as `GET /v1/retention` answers it.
pub fn default_object() -> Value {
    json!({
        "days": DEFAULT_DAYS,
        "default": DEFAULT_DAYS,
        "least": LEAST_DAYS,
        "most": MOST_DAYS,
        "set_by": null,
        "set_at": null,
    })
}

/// Fails unless `object` is the default retention object.
pub fn assert_default(object: &Value) {
    assert_eq!(object, &default_object());
}

/// The latest Unix second a deletion beginning now may store for `days`.
pub fn deadline_after_days_from_now(days: u64) -> i64 {
    let days = i64::try_from(days).unwrap_or(i64::MAX);
    unix_seconds().saturating_add(days.saturating_mul(86_400))
}

/// Fails unless `answer` is `{ "application": name, "expires_at": ... }`
/// and its deadline is `days` days after `earliest` at the latest now.
pub fn check_deadline_for_days(answer: &Value, name: &str, days: u64, earliest: i64) {
    let expires = answer["expires_at"]
        .as_str()
        .unwrap_or_else(|| panic!("expected an `expires_at` time, got {answer}"));
    assert_eq!(answer, &json!({"application": name, "expires_at": expires}));
    let seconds = parse_rfc3339(expires)
        .unwrap_or_else(|| panic!("expected `expires_at` an RFC 3339 time, got {expires:?}"));
    let latest = deadline_after_days_from_now(days);
    assert!(
        (earliest..=latest).contains(&seconds),
        "expected the deadline within {days} days of now ({earliest}..={latest}), got {expires} ({seconds}): {answer}"
    );
}

/// Deletes `name` as the Contributor of `api` with `confirm`, checking the
/// deadline it answers is `days` days from now.
pub fn delete_with_days(api: &Api<'_>, name: &str, days: u64) -> Value {
    let earliest = deadline_after_days_from_now(days);
    let answer = api
        .post(&crate::admin::deletion(name), &json!({ "confirm": name }))
        .expect_status(200)
        .json();
    check_deadline_for_days(&answer, name, days, earliest);
    answer
}

/// The platform database's clock, in whole Unix seconds truncated down as
/// `parse_rfc3339` truncates a time's fractional seconds.
pub fn database_now_seconds(sql: &Sql) -> i64 {
    sql.value("SELECT floor(extract(epoch FROM now()))::bigint::text")
        .unwrap_or_else(|| panic!("the platform database gave no time"))
        .parse()
        .unwrap_or_else(|_| panic!("the platform database's time is not whole seconds"))
}

/// The expiration of `name` as text, `""` when it is null; fails when the
/// Application has no row.
pub fn application_expiry(sql: &Sql, name: &str) -> String {
    sql.value(&format!(
        "SELECT COALESCE(expires_at::text, '') FROM applications WHERE name={}",
        literal(name)
    ))
    .unwrap_or_else(|| panic!("the platform database has no Application {name:?}"))
}

/// The expiration of `name` in whole Unix seconds truncated down as
/// `parse_rfc3339` does; fails when it is null or there is no row.
pub fn expiration_seconds(sql: &Sql, name: &str) -> i64 {
    sql.value(&format!(
        "SELECT floor(extract(epoch FROM expires_at))::bigint::text FROM applications WHERE name={} AND expires_at IS NOT NULL",
        literal(name)
    ))
    .unwrap_or_else(|| panic!("the platform database has no expiration for {name:?}"))
    .parse()
    .unwrap_or_else(|_| panic!("the expiration of {name:?} is not whole seconds"))
}

/// Fails unless `text` (a help, page or document) says the retention period
/// is 30 days by default, that a Platform administrator can set another
/// period for future deletions, and never promises a fixed 30-day deadline.
/// With `keep_delete_words`, the delete help's required `30-day` and
/// `retention period` wording must be there too.
pub fn assert_says_default_and_settable(text: &str, context: &str, keep_delete_words: bool) {
    let words = crate::project::squashed(text).to_lowercase();
    assert!(
        words.contains("30 days") || words.contains("30-day"),
        "{context}: expected the 30-day default period in:\n{text}"
    );
    assert!(
        words.contains("default"),
        "{context}: expected it to say the period is the default in:\n{text}"
    );
    assert!(
        words.contains("platform administrator"),
        "{context}: expected it to name a Platform administrator in:\n{text}"
    );
    assert!(
        words.contains("another period") && words.contains("future deletions"),
        "{context}: expected it to say a Platform administrator can set another period for future deletions in:\n{text}"
    );
    for fixed in ["after 30 days", "before the 30-day retention period ends"] {
        assert!(
            !words.contains(fixed),
            "{context}: expected no fixed 30-day deadline promise ({fixed:?}) in:\n{text}"
        );
    }
    if keep_delete_words {
        assert!(
            words.contains("30-day") && words.contains("retention period"),
            "{context}: delete help keeps `30-day` and `retention period` in:\n{text}"
        );
    }
}

/// Fails unless words about a stored row whose setter is unknown show the
/// number of days, name the setter `unknown`, include the date of `set_at`,
/// and never call the period the default.
pub fn assert_unknown_setter_words(text: &str, days: u64, set_at: &str, context: &str) {
    let words = crate::project::squashed(text).to_lowercase();
    let date = set_at.get(..10).unwrap_or_default();
    assert!(
        !date.is_empty(),
        "{context}: expected an RFC 3339 stored set_at, got {set_at:?}"
    );
    assert!(
        words.contains(&days.to_string()),
        "{context}: expected the number of days ({days}) in:\n{text}"
    );
    assert!(
        words.contains("unknown"),
        "{context}: expected the setter to be named `unknown` in:\n{text}"
    );
    assert!(
        words.contains(date),
        "{context}: expected the date {date} of set_at {set_at:?} in:\n{text}"
    );
    assert!(
        !words.contains("default"),
        "{context}: a stored row never says it is the default in:\n{text}"
    );
}

/// The text of the first fenced block after `heading` in a Markdown page.
pub fn fence_after_heading<'a>(page: &'a str, heading: &str, context: &str) -> &'a str {
    let (_, after_heading) = page
        .split_once(heading)
        .unwrap_or_else(|| panic!("{context}: no heading {heading:?}"));
    let (_, after_fence) = after_heading
        .split_once("```text\n")
        .unwrap_or_else(|| panic!("{context}: no fenced help block after {heading:?}"));
    let (entry, _) = after_fence
        .split_once("\n```")
        .unwrap_or_else(|| panic!("{context}: the fenced block after {heading:?} is not closed"));
    entry
}

/// Fails unless the page has exactly one `data-vm-retention` element and
/// returns its attributes and text, as the Dashboard's installation page
/// shows the period.
pub fn dashboard_text(page: &crate::dashboard::Page) -> (String, String) {
    let root = page.root();
    let found = root.with_attr("data-vm-retention");
    assert_eq!(
        found.len(),
        1,
        "expected one `data-vm-retention` on the installation page\n{}",
        page.describe()
    );
    let element = &found[0];
    assert!(
        element.named("form").is_empty()
            && element.named("input").is_empty()
            && element.named("button").is_empty(),
        "the retention period is read-only: no form, input or button in `data-vm-retention`\n{}",
        page.describe()
    );
    let text = element.text();
    (
        text,
        element.attr("data-vm-days").unwrap_or_default().to_owned(),
    )
}

/// Fails unless the installation page has exactly one read-only
/// `data-vm-retention` whose `data-vm-days` and `data-vm-default` are these.
pub fn assert_dashboard_retention(page: &crate::dashboard::Page, days: u64) -> String {
    let (text, shown) = dashboard_text(page);
    assert_eq!(shown, days.to_string(), "data-vm-days\n{}", page.describe());
    let root = page.root();
    let elements = root.with_attr("data-vm-retention");
    let element = &elements[0];
    let default = DEFAULT_DAYS.to_string();
    assert_eq!(
        element.attr("data-vm-default"),
        Some(default.as_str()),
        "data-vm-default\n{}",
        page.describe()
    );
    assert!(
        page.body_text().contains("vibe admin retention set"),
        "the page names `vibe admin retention set`\n{}",
        page.describe()
    );
    assert!(
        page.forms()
            .iter()
            .all(|f| !format!("{f:?}").contains("retention")),
        "no form of the page changes the retention period\n{}",
        page.describe()
    );
    text
}
