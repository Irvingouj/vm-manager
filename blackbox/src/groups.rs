//! What the tests of Groups of the platform share (CONTRACT.md, "Groups of
//! the platform"): the paths of `/v1/groups`, a Group made, read, described,
//! its members changed and removed as a Platform administrator, a Group as
//! answered (its members checked, its members read into keys), many Groups
//! made at once, and the `platform_groups` of `GET /v1/me`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::administrators::{assert_entry_members, keys};
use crate::api::parse_rfc3339;
use crate::http::{Response, User};
use crate::resources::encode_segment;
use crate::vm::Vm;

/// The path of the Groups of the platform on the platform's API.
pub const PATH: &str = "/v1/groups";

/// The most Groups of the platform (chosen by the agent).
pub const MAX_GROUPS: usize = 1000;

/// The most members of one Group, pending addresses counted.
pub const MAX_MEMBERS: usize = 1000;

/// The most entries `add` and `remove` name together in one change.
pub const MAX_CHANGE: usize = 100;

/// The longest name and description, in bytes.
pub const MAX_NAME: usize = 256;
pub const MAX_DESCRIPTION: usize = 1024;

/// `/v1/groups/<name, percent-encoded>`.
pub fn group_path(name: &str) -> String {
    format!("{PATH}/{}", encode_segment(name))
}

/// `/v1/groups/<name, percent-encoded>/members`.
pub fn members_path(name: &str) -> String {
    format!("{}/members", group_path(name))
}

/// `POST /v1/groups` with `{ "name" }` and `description` when given.
pub fn create(vm: &Vm, user: &User, name: &str, description: Option<&str>) -> Response {
    let body = match description {
        Some(text) => json!({ "name": name, "description": text }),
        None => json!({ "name": name }),
    };
    vm.api_as(user).post(PATH, &body)
}

/// [`create`] as the administrator, which must be `201` with the Group's
/// members; the Group.
pub fn create_ok(vm: &Vm, name: &str, description: Option<&str>) -> Value {
    let answer = create(vm, &crate::people::administrator(), name, description);
    ok(vm, &answer, 201, &format!("making the Group {name:?}"))
}

/// `GET /v1/groups/<name>`.
pub fn show(vm: &Vm, user: &User, name: &str) -> Response {
    vm.api_as(user).get(&group_path(name))
}

/// [`show`] as the administrator, which must be `200`; the Group.
pub fn show_ok(vm: &Vm, name: &str) -> Value {
    let answer = show(vm, &crate::people::administrator(), name);
    ok(vm, &answer, 200, &format!("reading the Group {name:?}"))
}

/// `POST /v1/groups/<name>` with `{ "description" }`.
pub fn describe(vm: &Vm, user: &User, name: &str, description: &str) -> Response {
    vm.api_as(user)
        .post(&group_path(name), &json!({ "description": description }))
}

/// `POST /v1/groups/<name>/members` with this body.
pub fn change_members(vm: &Vm, user: &User, name: &str, body: &Value) -> Response {
    vm.api_as(user).post(&members_path(name), body)
}

/// [`change_members`] as the administrator, which must be `200` with the
/// Group, `added` and `removed`; the answer.
pub fn change_members_ok(vm: &Vm, name: &str, body: &Value) -> Value {
    let answer = change_members(vm, &crate::people::administrator(), name, body);
    let value = ok(
        vm,
        &answer,
        200,
        &format!("changing the members of {name:?} with {body}"),
    );
    for member in ["added", "removed"] {
        let list = value.get(member).unwrap_or_else(|| {
            panic!("expected `{member}` in the answer to a change of members, got {value}")
        });
        crate::administrators::assert_list_members(list, &format!("{member} of {name:?}"));
    }
    value
}

/// Adds these user ids to the Group as the administrator; the answer.
pub fn add_users(vm: &Vm, name: &str, ids: &[&str]) -> Value {
    let add: Vec<Value> = ids.iter().map(|id| json!({ "user": id })).collect();
    change_members_ok(vm, name, &json!({ "add": add }))
}

/// Takes these user ids out of the Group as the administrator; the answer.
pub fn remove_users(vm: &Vm, name: &str, ids: &[&str]) -> Value {
    let remove: Vec<Value> = ids.iter().map(|id| json!({ "user": id })).collect();
    change_members_ok(vm, name, &json!({ "remove": remove }))
}

/// `DELETE /v1/groups/<name>`.
pub fn remove(vm: &Vm, user: &User, name: &str) -> Response {
    vm.api_as(user)
        .request(&group_path(name))
        .method("DELETE")
        .send()
}

/// [`remove`] as the administrator, which must be `200` `{ "removed": the
/// Group }`; the Group as it was.
pub fn remove_ok(vm: &Vm, name: &str) -> Value {
    let answer = remove(vm, &crate::people::administrator(), name);
    if answer.status != 200 {
        vm.fail(&format!(
            "expected `200` removing the Group {name:?}, got\n{}",
            answer.describe()
        ));
    }
    let body = answer.json();
    let keys: Vec<&String> = body
        .as_object()
        .map(|o| o.keys().collect())
        .unwrap_or_default();
    assert_eq!(
        keys,
        ["removed"],
        "expected `{{ \"removed\": .. }}`, got {body}"
    );
    assert_group_members(&body["removed"], &format!("the Group {name:?} removed"));
    body["removed"].clone()
}

/// `GET /v1/groups`.
pub fn list(vm: &Vm, user: &User) -> Response {
    vm.api_as(user).get(PATH)
}

/// The names `GET /v1/groups` answers this User, which must be `200` `{
/// "groups": [ { "name", "description", "source": "platform" } ] }`.
pub fn listed_names(vm: &Vm, user: &User) -> Vec<String> {
    let answer = list(vm, user);
    if answer.status != 200 {
        vm.fail(&format!(
            "expected `200` from GET {PATH} as {:?}, got\n{}",
            user.id,
            answer.describe()
        ));
    }
    let body = answer.json();
    let top: Vec<&String> = body
        .as_object()
        .map(|o| o.keys().collect())
        .unwrap_or_default();
    assert_eq!(top, ["groups"], "GET {PATH}: {body}");
    body["groups"]
        .as_array()
        .unwrap_or_else(|| panic!("expected a list `groups`, got {body}"))
        .iter()
        .map(|g| {
            let mut members: Vec<&str> = g
                .as_object()
                .map(|o| o.keys().map(String::as_str).collect())
                .unwrap_or_default();
            members.sort_unstable();
            assert_eq!(
                members,
                ["description", "name", "source"],
                "a Group of the listing has its name, its description and its source, nothing of the members: {g}"
            );
            assert_eq!(g["source"], "platform", "{g}");
            g["name"]
                .as_str()
                .unwrap_or_else(|| panic!("expected a name in {g}"))
                .to_owned()
        })
        .collect()
}

/// Fails unless `answer` has this status; the body, its Group checked.
fn ok(vm: &Vm, answer: &Response, status: u16, doing: &str) -> Value {
    if answer.status != status {
        vm.fail(&format!(
            "expected `{status}` {doing}, got\n{}",
            answer.describe()
        ));
    }
    let value = answer.json();
    assert_group_members(&value, doing);
    value
}

/// Fails unless `group` is a Group as answered: exactly `name`, `source`
/// (`platform`), `description`, `created_by`, `created_at`, `members` and
/// `named_by`, and, beside them, `added` and `removed` when they are
/// there; each member an entry as in every list; `named_by` with its four
/// members.
pub fn assert_group_members(group: &Value, context: &str) {
    let mut members: Vec<&str> = group
        .as_object()
        .map(|o| {
            o.keys()
                .map(String::as_str)
                .filter(|k| !matches!(*k, "added" | "removed"))
                .collect()
        })
        .unwrap_or_default();
    members.sort_unstable();
    assert_eq!(
        members,
        [
            "created_at",
            "created_by",
            "description",
            "members",
            "name",
            "named_by",
            "source"
        ],
        "{context}: expected the members of a Group of the platform, got {group}"
    );
    assert_eq!(group["source"], "platform", "{context}: {group}");
    assert!(group["name"].is_string(), "{context}: {group}");
    assert!(
        group["created_by"].as_str().is_some_and(|b| !b.is_empty()),
        "{context}: expected `created_by` a user id in {group}"
    );
    assert!(
        group["created_at"]
            .as_str()
            .and_then(parse_rfc3339)
            .is_some(),
        "{context}: expected `created_at` an RFC 3339 time in {group}"
    );
    let list = group["members"]
        .as_array()
        .unwrap_or_else(|| panic!("{context}: expected a list `members` in {group}"));
    for member in list {
        assert_entry_members(member, &format!("{context}: a member"));
        let key = crate::administrators::entry_key(member).unwrap_or_default();
        assert!(
            key.starts_with("user:") || key.starts_with("email:"),
            "{context}: a member is a person, got {member}"
        );
    }
    let named_by = &group["named_by"];
    let mut parts: Vec<&str> = named_by
        .as_object()
        .map(|o| o.keys().map(String::as_str).collect())
        .unwrap_or_default();
    parts.sort_unstable();
    assert_eq!(
        parts,
        ["administrators", "contributors", "grants", "shared_with"],
        "{context}: expected `named_by` with its four members in {group}"
    );
    assert!(
        named_by["administrators"].is_boolean(),
        "{context}: {group}"
    );
}

/// What each member of the Group names (`user:<id>`, `email:<address>`),
/// in order.
pub fn member_keys(group: &Value) -> Vec<String> {
    keys(&group["members"])
}

/// `named_by` of a Group: whether the administrators' list names it, its
/// Grants as (Resource, level), and the Applications it is shared with and
/// is a Contributor of.
#[derive(Debug, PartialEq, Eq)]
pub struct NamedBy {
    pub administrators: bool,
    pub grants: Vec<(String, String)>,
    pub shared_with: Vec<String>,
    pub contributors: Vec<String>,
}

impl NamedBy {
    /// Named by nothing.
    pub fn nothing() -> Self {
        Self {
            administrators: false,
            grants: Vec::new(),
            shared_with: Vec::new(),
            contributors: Vec::new(),
        }
    }
}

/// `named_by` of a Group as answered, read.
pub fn named_by(group: &Value) -> NamedBy {
    let n = &group["named_by"];
    let texts = |v: &Value| -> Vec<String> {
        v.as_array()
            .unwrap_or_else(|| panic!("expected a list in {n}"))
            .iter()
            .map(|s| {
                s.as_str()
                    .unwrap_or_else(|| panic!("expected a name in {n}"))
                    .to_owned()
            })
            .collect()
    };
    NamedBy {
        administrators: n["administrators"] == true,
        grants: n["grants"]
            .as_array()
            .unwrap_or_else(|| panic!("expected a list `grants` in {n}"))
            .iter()
            .map(|g| {
                let mut members: Vec<&String> = g
                    .as_object()
                    .map(|o| o.keys().collect())
                    .unwrap_or_default();
                members.sort_unstable();
                assert_eq!(members, ["access", "resource"], "{g}");
                (
                    g["resource"].as_str().unwrap_or_default().to_owned(),
                    g["access"].as_str().unwrap_or_default().to_owned(),
                )
            })
            .collect(),
        shared_with: texts(&n["shared_with"]),
        contributors: texts(&n["contributors"]),
    }
}

/// `platform_groups` of `GET /v1/me` as this User of the stand-in.
pub fn platform_groups_of(vm: &Vm, user: &User) -> Vec<String> {
    let me = vm.api_as(user).me();
    me.expect_status(200);
    let body = me.json();
    body["platform_groups"]
        .as_array()
        .unwrap_or_else(|| panic!("expected a list `platform_groups` in {body}"))
        .iter()
        .map(|g| g.as_str().unwrap_or_else(|| panic!("{body}")).to_owned())
        .collect()
}

/// The name of the `n`th Group [`fill`] makes: `<prefix>0000`, ...
pub fn nth(prefix: &str, n: usize) -> String {
    format!("{prefix}{n:04}")
}

/// Makes `count` Groups [`nth`]`(prefix, from)` onwards as the administrator,
/// eight requests at a time, within two minutes, and, when `member` is
/// given, adds that user id to each.
pub fn fill(vm: &Vm, prefix: &str, from: usize, count: usize, member: Option<&str>) {
    const CONNECTIONS: usize = 8;
    let deadline = Instant::now() + Duration::from_secs(120);
    let next = AtomicUsize::new(0);
    let failures: Vec<String> = std::thread::scope(|scope| {
        let workers: Vec<_> = (0..CONNECTIONS)
            .map(|_| {
                scope.spawn(|| {
                    let administrator = crate::people::administrator();
                    loop {
                        let n = next.fetch_add(1, Ordering::SeqCst);
                        if n >= count {
                            return None;
                        }
                        if Instant::now() >= deadline {
                            return Some(format!(
                                "the harness's own check: expected {count} Groups to be made within two minutes, the time is out"
                            ));
                        }
                        let name = nth(prefix, from + n);
                        let made = create(vm, &administrator, &name, None);
                        if made.status != 201 {
                            return Some(format!(
                                "expected `201` making {name:?}, got\n{}",
                                made.describe()
                            ));
                        }
                        if let Some(id) = member {
                            let added = change_members(
                                vm,
                                &administrator,
                                &name,
                                &json!({ "add": [{ "user": id }] }),
                            );
                            if added.status != 200 {
                                return Some(format!(
                                    "expected `200` adding {id:?} to {name:?}, got\n{}",
                                    added.describe()
                                ));
                            }
                        }
                    }
                })
            })
            .collect();
        workers
            .into_iter()
            .filter_map(|w| {
                w.join()
                    .unwrap_or_else(|_| Some("a worker failed".to_owned()))
            })
            .collect()
    });
    if let Some(first) = failures.first() {
        vm.fail(first);
    }
}

/// A Grant's body for a Group of the platform: `{ "group", "source":
/// "platform", "access" }`.
pub fn grant_body(name: &str, access: &str) -> Value {
    json!({ "group": name, "source": "platform", "access": access })
}

/// `POST /v1/resources/<resource>/grants` giving the Group of the platform
/// `name` `access`, as the administrator; must be `200`.
pub fn grant_ok(vm: &Vm, resource: &str, name: &str, access: &str) -> Value {
    crate::holders::set_ok(
        &vm.api_as(&crate::people::administrator()),
        resource,
        &crate::holders::Holder::platform_group(name),
        access,
    )
}

/// Fails unless the answer is `422` `unknown-group` with `error.entry` the
/// Group of the platform `name`.
pub fn assert_unknown_group(answer: &Response, name: &str, context: &str) {
    crate::api::assert_api_error(answer, 422, "unknown-group");
    let body = answer.json();
    assert_eq!(
        body["error"]["entry"],
        crate::holders::platform_group(name),
        "{context}: expected `error.entry` the Group of the platform named\n{}",
        answer.describe()
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_in_a_path_is_one_segment() {
        assert_eq!(group_path("sre"), "/v1/groups/sre");
        assert_eq!(members_path("a b/c"), "/v1/groups/a%20b%2Fc/members");
        assert_eq!(nth("g", 7), "g0007");
    }
}
