//! Who holds a Grant (CONTRACT.md, "A Grant is given to a person, a Group
//! or everyone"): a Group, a person by id, everyone signed in, or an
//! address nobody has signed in with yet (pending). What the tests of
//! Grants to any holder share: the holder as a body's member, as a query
//! (`DELETE /v1/resources/<name>/grants?<who>`, `GET
//! /v1/admin/grants?<who>`), as a key read back from an answer, and as the
//! Dashboard's form fields.

use serde_json::{Map, Value, json};

use crate::api::Api;
use crate::http::Response;
use crate::resources::encode_segment;

/// The most Grants on one Resource, of the four kinds together.
pub const MAX_GRANTS: usize = 1000;

/// An installation whose sessions are renewed once a day (so a Grant
/// changed is seen at once with no renewal between), with
/// [`crate::scenario::RESOURCE`] registered writable, `board`
/// (`operations.js`) declaring it at `write` and `viewer` at `read`.
pub fn two_applications_world() -> crate::scenario::Scenario {
    use crate::scenario::{RESOURCE, Scenario};
    let s = Scenario::start_with(
        &crate::vm::VmOptions::new().args_extra(&["--session-renewal", "86400"]),
    );
    s.register_writable(RESOURCE);
    s.install("board", "operations.js", &[(RESOURCE, "write")]);
    s.install("viewer", "operations.js", &[(RESOURCE, "read")]);
    s
}

/// A Group from the directory as every answer and record names it
/// (CONTRACT.md, "Groups of the platform: A Group has a source"): `{
/// "group": <name>, "source": "directory" }`.
pub fn directory_group(name: &str) -> Value {
    json!({ "group": name, "source": "directory" })
}

/// A Group of the platform, in a request and as every answer and record
/// names it: `{ "group": <name>, "source": "platform" }`.
pub fn platform_group(name: &str) -> Value {
    json!({ "group": name, "source": "platform" })
}

/// The key of a Group as an answer or a record names it: `group:<name>`
/// for one from the directory, `platform-group:<name>` for one of the
/// platform; `None` when `group` is not text or `source` is not one of the
/// two (also when it is missing: every answer says it).
pub fn group_key(entry: &Map<String, Value>) -> Option<String> {
    let name = entry.get("group").and_then(Value::as_str)?;
    match entry.get("source").and_then(Value::as_str) {
        Some("directory") => Some(format!("group:{name}")),
        Some("platform") => Some(format!("platform-group:{name}")),
        _ => None,
    }
}

/// One holder of a Grant.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Holder {
    /// A Group from the directory.
    Group(String),
    /// A Group of the platform (CONTRACT.md, "Groups of the platform").
    PlatformGroup(String),
    User(String),
    Email(String),
    Everyone,
}

impl Holder {
    pub fn group(name: &str) -> Self {
        Self::Group(name.to_owned())
    }

    pub fn platform_group(name: &str) -> Self {
        Self::PlatformGroup(name.to_owned())
    }

    pub fn user(id: &str) -> Self {
        Self::User(id.to_owned())
    }

    pub fn email(address: &str) -> Self {
        Self::Email(address.to_owned())
    }

    /// The word of its kind: `group`, `platform-group`, `user`, `email` or
    /// `everyone` (the form's `kind`, `data-vm-holder`, the tool's option
    /// after `--`).
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Group(_) => "group",
            Self::PlatformGroup(_) => "platform-group",
            Self::User(_) => "user",
            Self::Email(_) => "email",
            Self::Everyone => "everyone",
        }
    }

    /// What is typed in the form's `who`: the Group, the id, the address,
    /// or nothing for everyone.
    pub fn who(&self) -> &str {
        match self {
            Self::Group(v) | Self::PlatformGroup(v) | Self::User(v) | Self::Email(v) => v,
            Self::Everyone => "",
        }
    }

    /// `data-vm-grant` on a Resource's page: the Group, the id, the
    /// address, or `everyone`.
    pub fn shown(&self) -> &str {
        match self {
            Self::Everyone => "everyone",
            other => other.who(),
        }
    }

    /// The holder as a request's members: `{ "group": .. }`, `{ "group":
    /// .., "source": "platform" }`, `{ "user": .. }`, `{ "email": .. }` or
    /// `{ "everyone": true }`.
    pub fn members(&self) -> Map<String, Value> {
        let mut members = Map::new();
        match self {
            Self::Everyone => {
                members.insert("everyone".to_owned(), json!(true));
            }
            Self::PlatformGroup(name) => {
                members.insert("group".to_owned(), json!(name));
                members.insert("source".to_owned(), json!("platform"));
            }
            other => {
                members.insert(other.kind().to_owned(), json!(other.who()));
            }
        }
        members
    }

    /// `POST /v1/resources/<name>/grants`'s body for this holder at
    /// `access`.
    pub fn body(&self, access: &str) -> Value {
        let mut members = self.members();
        members.insert("access".to_owned(), json!(access));
        Value::Object(members)
    }

    /// The query that names it: `group=<..>`, `group=<..>&source=platform`,
    /// `user=<..>`, `email=<..>` (percent-encoded) or `everyone=true`.
    pub fn query(&self) -> String {
        match self {
            Self::Everyone => "everyone=true".to_owned(),
            Self::PlatformGroup(name) => {
                format!("group={}&source=platform", encode_segment(name))
            }
            other => format!("{}={}", other.kind(), encode_segment(other.who())),
        }
    }

    /// The key [`holder_key`] reads for it, an address as given (a pending
    /// one): `group:<..>`, `platform-group:<..>`, `user:<..>`, `email:<..>`
    /// or `everyone`.
    pub fn key(&self) -> String {
        match self {
            Self::Everyone => "everyone".to_owned(),
            other => format!("{}:{}", other.kind(), other.who()),
        }
    }
}

/// The holder a Grant, an answer, a record or a `through` names, as one
/// string (`group:<..>`, `platform-group:<..>` (see [`group_key`]), `user:<..>`, `email:<..>` for a pending address,
/// `everyone`); `None` unless exactly one of the four is there (the other
/// three left out, not null) and a pending one says `"pending": true`.
pub fn holder_key(value: &Value) -> Option<String> {
    let object = value.as_object()?;
    let text = |name: &str| object.get(name).and_then(Value::as_str);
    let present: Vec<&str> = ["group", "user", "email", "everyone"]
        .into_iter()
        .filter(|name| object.contains_key(*name))
        .collect();
    match present.as_slice() {
        ["group"] => group_key(object),
        ["everyone"] if object.get("everyone") == Some(&json!(true)) => Some("everyone".to_owned()),
        ["email"] if object.get("pending") == Some(&json!(true)) => {
            text("email").map(|e| format!("email:{e}"))
        }
        // A person, in an answer of the API, also has `email` (as last
        // read): the holder is the `user`.
        ["user"] | ["user", "email"] => text("user").map(|u| format!("user:{u}")),
        _ => None,
    }
}

/// The keys of the Grants of a listing (`grants` of an answer), in order,
/// each with its level: `("user:bob", "read")`. Fails on an entry that
/// names no one holder.
pub fn listed(grants: &Value) -> Vec<(String, String)> {
    grants
        .as_array()
        .unwrap_or_else(|| panic!("expected a list of Grants, got {grants}"))
        .iter()
        .map(|g| {
            let key = holder_key(g).unwrap_or_else(|| panic!("expected one holder in {g}"));
            (key, g["access"].as_str().unwrap_or_default().to_owned())
        })
        .collect()
}

/// `POST /v1/resources/<resource>/grants` giving `holder` `access`.
pub fn set(api: &Api<'_>, resource: &str, holder: &Holder, access: &str) -> Response {
    api.post(
        &format!("/v1/resources/{resource}/grants"),
        &holder.body(access),
    )
}

/// [`set`], failing unless it is `200`; the answer.
pub fn set_ok(api: &Api<'_>, resource: &str, holder: &Holder, access: &str) -> Value {
    let answer = set(api, resource, holder, access);
    assert_eq!(
        answer.status,
        200,
        "expected `200` giving {holder:?} {access:?} on {resource:?}\n{}",
        answer.describe()
    );
    answer.json()
}

/// `POST /v1/resources/<resource>/grants` with `{ "everyone": true,
/// "access": <access>, "confirm": <confirm> }`.
pub fn set_everyone_confirmed(
    api: &Api<'_>,
    resource: &str,
    access: &str,
    confirm: &str,
) -> Response {
    api.post(
        &format!("/v1/resources/{resource}/grants"),
        &json!({ "everyone": true, "access": access, "confirm": confirm }),
    )
}

/// `DELETE /v1/resources/<resource>/grants?<query>`, the query as given.
pub fn revoke_query(api: &Api<'_>, resource: &str, query: &str) -> Response {
    api.request(&format!("/v1/resources/{resource}/grants?{query}"))
        .method("DELETE")
        .send()
}

/// `DELETE /v1/resources/<resource>/grants?<holder's query>`.
pub fn revoke(api: &Api<'_>, resource: &str, holder: &Holder) -> Response {
    revoke_query(api, resource, &holder.query())
}

/// `GET /v1/admin/grants?<query>`, the query as given.
pub fn grants_of_query(api: &Api<'_>, query: &str) -> Response {
    api.get(&format!("/v1/admin/grants?{query}"))
}

/// `GET /v1/admin/grants?<holder's query>`.
pub fn grants_of(api: &Api<'_>, holder: &Holder) -> Response {
    grants_of_query(api, &holder.query())
}

/// The Grants of `resource` as `GET /v1/resources/<resource>/grants`
/// answers them to `api`'s User, which must be `200`: (key, level), in the
/// answer's order.
pub fn grants_on(api: &Api<'_>, resource: &str) -> Vec<(String, String)> {
    let answer = api.list_grants(resource);
    assert_eq!(answer.status, 200, "{}", answer.describe());
    listed(&answer.json()["grants"])
}

/// The `through` of a refusal or an Operation log entry, as a key (`None`
/// when it is null); fails when it is there and names no one holder or is
/// missing.
pub fn through_key(value: &Value, context: &str) -> Option<String> {
    let through = value
        .get("through")
        .unwrap_or_else(|| panic!("{context}: expected a member `through` in {value}"));
    if through.is_null() {
        return None;
    }
    Some(holder_key(through).unwrap_or_else(|| {
        panic!("{context}: expected `through` to name one Grant's holder, got {through}")
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn holders_are_read_into_their_keys() {
        assert_eq!(
            holder_key(&directory_group("sre")).as_deref(),
            Some("group:sre")
        );
        assert_eq!(
            holder_key(&platform_group("sre")).as_deref(),
            Some("platform-group:sre")
        );
        assert_eq!(holder_key(&json!({ "group": "sre" })), None, "no source");
        assert_eq!(
            holder_key(&json!({ "group": "sre", "source": "other" })),
            None
        );
        assert_eq!(
            Holder::platform_group("a b").query(),
            "group=a%20b&source=platform"
        );
        assert_eq!(
            holder_key(&json!({ "user": "bob", "name": null, "email": null })).as_deref(),
            Some("user:bob")
        );
        assert_eq!(
            holder_key(&json!({ "email": "a@b.c", "pending": true })).as_deref(),
            Some("email:a@b.c")
        );
        assert_eq!(
            holder_key(&json!({ "everyone": true })).as_deref(),
            Some("everyone")
        );
        assert_eq!(holder_key(&json!({ "everyone": false })), None);
        assert_eq!(holder_key(&json!({ "group": "a", "user": "b" })), None);
        assert_eq!(holder_key(&json!({ "email": "a@b.c" })), None);
        assert_eq!(Holder::email("a b@c.d").query(), "email=a%20b%40c.d");
        assert_eq!(
            Holder::Everyone.body("read"),
            json!({ "everyone": true, "access": "read" })
        );
    }
}
