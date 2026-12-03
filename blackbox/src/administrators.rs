//! What the tests of the administrators' list share (CONTRACT.md, "The
//! administrators' list, and Group information that is missing"): an entry
//! of the list as a test names it ([`Entry`]) and as the platform answers it
//! (read into a key by [`entry_key`], its members checked by
//! [`assert_entry_members`]), `GET` and `POST /v1/administrators`, the
//! options of the tool's and the host's commands that name entries, and
//! `vibe setup administrator` run beside a platform database.

use serde_json::{Value, json};

use url::Url;

use crate::api::parse_rfc3339;
use crate::dashboard::{Dashboard, Form, Page};
use crate::http::{Response, User};
use crate::program::{Finished, run_vm_to_exit};
use crate::vm::Vm;

/// The path of the list on the platform's API.
pub const PATH: &str = "/v1/administrators";

/// The most entries the list holds, and the most a change names.
pub const MAX_ENTRIES: usize = 100;

/// `added_by` of an entry added while OIDC was connected with the setup
/// credential.
pub const BY_SETUP_CREDENTIAL: &str = "setup-credential";
/// `added_by` of an entry added with the command on the installation's host.
pub const BY_HOST: &str = "host";
/// `added_by` of the Group of an installation connected before the list.
pub const BY_UPGRADE: &str = "upgrade";

/// The program from before the administrators' list: `main` at the release
/// of 0.1.5, where OIDC was connected with `administrators_group`. The
/// test of the upgrade builds it once and keeps it
/// ([`crate::history_earlier::binary_of`]).
pub const BEFORE_THE_LIST: crate::history_earlier::Earlier = crate::history_earlier::Earlier {
    commit: "5aafeb7",
    package: "vibe",
};

/// One entry as a test names it in a change, a connection or a command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Entry {
    /// `{ "user": <id> }`.
    User(String),
    /// `{ "group": <Group> }`: a Group from the directory.
    Group(String),
    /// `{ "group": <name>, "source": "platform" }`: a Group of the
    /// platform (CONTRACT.md, "Groups of the platform").
    PlatformGroup(String),
    /// `{ "email": <address> }`.
    Email(String),
}

impl Entry {
    pub fn user(id: &str) -> Self {
        Self::User(id.to_owned())
    }

    pub fn group(name: &str) -> Self {
        Self::Group(name.to_owned())
    }

    pub fn platform_group(name: &str) -> Self {
        Self::PlatformGroup(name.to_owned())
    }

    pub fn email(address: &str) -> Self {
        Self::Email(address.to_owned())
    }

    /// `user`, `group`, `platform-group` or `email`: the member it is, the `kind` of the
    /// Dashboard's form, and the word after `--` of the commands' options.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::User(_) => "user",
            Self::Group(_) => "group",
            Self::PlatformGroup(_) => "platform-group",
            Self::Email(_) => "email",
        }
    }

    /// The id, the Group or the address.
    pub fn value(&self) -> &str {
        match self {
            Self::User(v) | Self::Group(v) | Self::PlatformGroup(v) | Self::Email(v) => v,
        }
    }

    /// The entry as JSON, in a change or a connection.
    pub fn json(&self) -> Value {
        if let Self::PlatformGroup(name) = self {
            return crate::holders::platform_group(name);
        }
        let mut entry = serde_json::Map::new();
        entry.insert(self.kind().to_owned(), json!(self.value()));
        Value::Object(entry)
    }

    /// What [`entry_key`] reads from the entry as kept, when it is kept as
    /// given (`email:<address>` for a pending address).
    pub fn key(&self) -> String {
        format!("{}:{}", self.kind(), self.value())
    }

    /// The option of `vibe admin administrators add` and `remove` and of
    /// `vibe setup administrator`: `--user`, `--group`, `--platform-group`,
    /// `--email`.
    pub fn option(&self) -> String {
        format!("--{}", self.kind())
    }

    /// The option of `vibe admin connect-oidc`: `--administrator-user`,
    /// `--administrator-group`, `--administrator-platform-group`,
    /// `--administrator-email`.
    pub fn connect_option(&self) -> String {
        format!("--administrator-{}", self.kind())
    }
}

/// The options that name these entries, each option and its value.
pub fn options_of(entries: &[Entry]) -> Vec<String> {
    entries
        .iter()
        .flat_map(|e| [e.option(), e.value().to_owned()])
        .collect()
}

/// What an entry as answered names, as one string: `user:<id>`,
/// `group:<Group>` (a directory Group), `platform-group:<Group>` (a Group of
/// the platform) or, for a pending address, `email:<address>`; `None` when
/// it is none of the four.
pub fn entry_key(entry: &Value) -> Option<String> {
    let user = entry.get("user").and_then(Value::as_str);
    // A Group says its `source` (CONTRACT.md, "Groups of the platform"):
    // `group:<name>` from the directory, `platform-group:<name>`.
    let group = entry
        .as_object()
        .filter(|o| o.contains_key("group"))
        .map(|o| crate::holders::group_key(o).unwrap_or_default());
    let pending = entry.get("pending").and_then(Value::as_bool) == Some(true);
    let email = entry.get("email").and_then(Value::as_str);
    match (user, group, pending, email) {
        (Some(id), None, false, _) => Some(format!("user:{id}")),
        (None, Some(key), false, None) if !key.is_empty() => Some(key),
        (None, None, true, Some(address)) => Some(format!("email:{address}")),
        _ => None,
    }
}

/// What each entry of a list names (see [`entry_key`]), in order; fails
/// unless `list` is an array of entries.
pub fn keys(list: &Value) -> Vec<String> {
    list.as_array()
        .unwrap_or_else(|| panic!("expected a list of entries, got {list}"))
        .iter()
        .map(|e| entry_key(e).unwrap_or_else(|| panic!("expected an entry, got {e} in {list}")))
        .collect()
}

/// The entry of `list` that names `key`; fails unless there is exactly one.
pub fn entry_named<'a>(list: &'a Value, key: &str) -> &'a Value {
    let found: Vec<&Value> = list
        .as_array()
        .unwrap_or_else(|| panic!("expected a list of entries, got {list}"))
        .iter()
        .filter(|e| entry_key(e).as_deref() == Some(key))
        .collect();
    match found.as_slice() {
        [one] => one,
        _ => panic!("expected exactly one entry {key} in {list}"),
    }
}

/// Fails unless this entry has exactly the members an entry of the list is
/// answered with wherever it is answered: a person `{ "user", "name",
/// "email", "added_by", "added_at" }`; a Group of the platform `{ "group",
/// "source", "added_by", "added_at" }`; a directory Group `{ "group",
/// "source", "display_name", "added_by", "added_at" }`; a pending address `{
/// "email", "pending": true, "added_by", "added_at" }`. `name` and `email`
/// of a person and `display_name` are text or null, `added_by` text,
/// `added_at` an RFC 3339 time.
pub fn assert_entry_members(entry: &Value, context: &str) {
    let key =
        entry_key(entry).unwrap_or_else(|| panic!("{context}: expected an entry, got {entry}"));
    let mut members: Vec<&str> = entry
        .as_object()
        .map(|o| o.keys().map(String::as_str).collect())
        .unwrap_or_default();
    members.sort_unstable();
    let want: &[&str] = if key.starts_with("user:") {
        &["added_at", "added_by", "email", "name", "user"]
    } else if entry["source"] == "directory" {
        // CONTRACT.md, "Groups from the directory": an entry naming a
        // directory Group has `display_name` beside `group` and `source`.
        &["added_at", "added_by", "display_name", "group", "source"]
    } else if key.starts_with("group:") || key.starts_with("platform-group:") {
        &["added_at", "added_by", "group", "source"]
    } else {
        &["added_at", "added_by", "email", "pending"]
    };
    assert_eq!(
        members, want,
        "{context}: expected exactly the members of an entry of the administrators' list, got {entry}"
    );
    if key.starts_with("user:") {
        for member in ["name", "email"] {
            assert!(
                entry[member].is_null() || entry[member].is_string(),
                "{context}: expected `{member}` text or null in {entry}"
            );
        }
    }
    if let Some(name) = entry.get("display_name") {
        assert!(
            name.is_null() || name.is_string(),
            "{context}: expected `display_name` text or null in {entry}"
        );
    }
    assert!(
        entry["added_by"].as_str().is_some_and(|b| !b.is_empty()),
        "{context}: expected `added_by` a user id or one of its three words in {entry}"
    );
    assert!(
        entry["added_at"].as_str().and_then(parse_rfc3339).is_some(),
        "{context}: expected `added_at` an RFC 3339 time in {entry}"
    );
}

/// [`assert_entry_members`] for each entry of a list, which must be an
/// array.
pub fn assert_list_members(list: &Value, context: &str) {
    let items = list
        .as_array()
        .unwrap_or_else(|| panic!("{context}: expected a list of entries, got {list}"));
    for entry in items {
        assert_entry_members(entry, context);
    }
}

/// `{ "add": [...], "remove": [...] }`, each member only when it has
/// entries.
pub fn change_body(add: &[Entry], remove: &[Entry]) -> Value {
    let mut body = serde_json::Map::new();
    if !add.is_empty() {
        body.insert(
            "add".to_owned(),
            Value::Array(add.iter().map(Entry::json).collect()),
        );
    }
    if !remove.is_empty() {
        body.insert(
            "remove".to_owned(),
            Value::Array(remove.iter().map(Entry::json).collect()),
        );
    }
    Value::Object(body)
}

/// `GET /v1/administrators` as this User of the stand-in.
pub fn get(vm: &Vm, user: &User) -> Response {
    vm.api_as(user).get(PATH)
}

/// `POST /v1/administrators` with this body as this User of the stand-in.
pub fn change(vm: &Vm, user: &User, body: &Value) -> Response {
    vm.api_as(user).post(PATH, body)
}

/// The list as `GET /v1/administrators` answers it to this User, which
/// must be `200` `{ "administrators": [...] }` with each entry's members.
pub fn list_of(vm: &Vm, user: &User) -> Value {
    let answer = get(vm, user);
    if answer.status != 200 {
        vm.fail(&format!(
            "expected `200` and the list from GET {PATH} as {:?}, got\n{}",
            user.id,
            answer.describe()
        ));
    }
    let body = answer.json();
    assert_list_members(&body["administrators"], "GET /v1/administrators");
    body["administrators"].clone()
}

/// `POST /v1/administrators` as this User, which must be `200` with the
/// list, `added` and `removed`, each a list of entries; the answer.
pub fn change_ok(vm: &Vm, user: &User, body: &Value) -> Value {
    let answer = change(vm, user, body);
    if answer.status != 200 {
        vm.fail(&format!(
            "expected `200` from POST {PATH} with {body} as {:?}, got\n{}",
            user.id,
            answer.describe()
        ));
    }
    let value = answer.json();
    for member in ["administrators", "added", "removed"] {
        assert_list_members(&value[member], &format!("POST {PATH}: {member}"));
    }
    value
}

/// Fails unless the refusal has `error.entries`, the entries named by
/// `wanted` (see [`entry_key`]) in that order, each with its members.
pub fn assert_error_entries(answer: &Response, wanted: &[&str], context: &str) {
    let body = answer.json();
    let entries = &body["error"]["entries"];
    assert!(
        entries.is_array(),
        "{context}: expected `error.entries`, a list of entries, got\n{}",
        answer.describe()
    );
    assert_list_members(entries, &format!("{context}: error.entries"));
    assert_eq!(
        keys(entries),
        crate::sharing::expected(wanted),
        "{context}: expected `error.entries` to be the entries the refusal is about\n{}",
        answer.describe()
    );
}

/// Whether `GET /v1/me` says this User of the stand-in is a Platform
/// administrator (it must answer `200`).
pub fn is_administrator(vm: &Vm, user: &User) -> bool {
    let me = vm.api_as(user).me();
    me.expect_status(200);
    me.json()["platform_administrator"] == true
}

/// Runs `vibe setup administrator <args>` beside this platform database (or
/// with `VIBE_DATABASE_URL` unset), to its exit.
pub fn run_on_host(database_url: Option<&str>, args: &[&str]) -> Finished {
    let mut all = vec!["setup", "administrator"];
    all.extend_from_slice(args);
    run_vm_to_exit(all, database_url)
}

/// `vibe setup administrator` with the options of these entries and
/// `--json` beside this platform database.
pub fn add_on_host(database_url: &str, entries: &[Entry]) -> Finished {
    let mut args = options_of(entries);
    args.push("--json".to_owned());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    run_on_host(Some(database_url), &refs)
}

/// What a run printed, for failure messages.
pub fn shown(finished: &Finished) -> String {
    format!(
        "exit: {}\nstandard output:\n{}\nstandard error:\n{}",
        finished.status_text(),
        crate::connection::masked(&finished.stdout, &[]),
        crate::connection::masked(&finished.stderr, &[])
    )
}

/// The exit code of a run that ended by itself.
pub fn code_of(finished: &Finished) -> Option<i32> {
    finished.status.and_then(|s| s.code())
}

/// The one JSON object a run printed on standard output; fails unless it is
/// one.
pub fn printed(finished: &Finished) -> Value {
    serde_json::from_str::<Value>(&finished.stdout)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| {
            panic!(
                "expected one JSON object on standard output\n{}",
                shown(finished)
            )
        })
}

/// The path the Dashboard's form that adds an entry posts to.
pub const ADD_ON_PAGE: &str = "/admin/administrators";
/// The path of the page that asks before an entry is removed, and of its
/// form.
pub const REMOVE_ON_PAGE: &str = "/admin/administrators/remove";

/// `/admin/administrators/remove?<kind>=<value, percent-encoded>`.
pub fn remove_page_target(entry: &Entry) -> String {
    let value: String = url::form_urlencoded::byte_serialize(entry.value().as_bytes()).collect();
    format!("{REMOVE_ON_PAGE}?{}={value}", entry.kind())
}

/// One entry of the administrators' list as the installation's page shows
/// it.
#[derive(Clone, Debug)]
pub struct Shown {
    /// `data-vm-administrator`: `user`, `group` or `email`.
    pub kind: String,
    /// `data-vm-id`: the user id, the Group or the address.
    pub id: Option<String>,
    /// `data-vm-added-by`.
    pub added_by: Option<String>,
    /// `data-vm-added-at`.
    pub added_at: Option<String>,
    /// The element's text.
    pub text: String,
    /// Its links `a[data-vm-remove]`: (`href` resolved, name as a screen
    /// reader says it).
    pub remove: Vec<(Url, String)>,
}

/// The elements `data-vm-administrators` of a page: how many there are.
pub fn lists_on(page: &Page) -> usize {
    page.count("data-vm-administrators")
}

/// Every entry of the page's one `data-vm-administrators`, in order (none
/// when the page has no such element).
pub fn shown_on(page: &Page) -> Vec<Shown> {
    let root = page.root();
    let lists = root.with_attr("data-vm-administrators");
    let Some(list) = lists.first() else {
        return Vec::new();
    };
    list.with_attr("data-vm-administrator")
        .iter()
        .map(|e| Shown {
            kind: e
                .attr("data-vm-administrator")
                .unwrap_or_default()
                .to_owned(),
            id: e.attr("data-vm-id").map(str::to_owned),
            added_by: attr_within(e, "data-vm-added-by"),
            added_at: attr_within(e, "data-vm-added-at"),
            text: e.text(),
            remove: e
                .with_attr("data-vm-remove")
                .iter()
                .filter_map(|a| Some((page.url.join(a.attr("href")?).ok()?, a.accessible_name())))
                .collect(),
        })
        .collect()
}

/// The value of `attribute` on the element or the first element inside it
/// that has it.
fn attr_within(element: &crate::page::Element<'_>, attribute: &str) -> Option<String> {
    element
        .attr(attribute)
        .or_else(|| {
            element
                .with_attr(attribute)
                .first()
                .and_then(|e| e.attr(attribute))
        })
        .map(str::to_owned)
}

/// The one form that adds an entry; fails unless there is exactly one.
pub fn add_form(page: &Page) -> Form {
    let forms = page.forms_of("administrator");
    match forms.as_slice() {
        [one] => one.clone(),
        _ => panic!(
            "expected exactly one `form[data-vm-form=\"administrator\"]` on the page at {}, found {}\n{}",
            page.url,
            forms.len(),
            page.describe()
        ),
    }
}

/// What the add form holds when the page is shown: the `kind` selected
/// and the text of `who`.
pub fn typed_on(page: &Page) -> (Option<String>, Option<String>) {
    let root = page.root();
    let forms = root.with_attr_value("data-vm-form", "administrator");
    let Some(form) = forms.first() else {
        return (None, None);
    };
    let who = form
        .named("input")
        .into_iter()
        .find(|i| i.attr("name") == Some("who"))
        .map(|i| i.attr("value").unwrap_or_default().to_owned());
    let kind = form
        .named("select")
        .into_iter()
        .find(|s| s.attr("name") == Some("kind"))
        .and_then(|s| {
            s.named("option")
                .into_iter()
                .find(|o| o.has("selected"))
                .map(|o| o.attr("value").map_or_else(|| o.text(), str::to_owned))
        });
    (kind, who)
}

/// The add form of the installation's page filled as a person fills it
/// (`kind` chosen, `who` typed) and sent as a browser sends it from that
/// page. The answer.
pub fn add_with_form(dashboard: &Dashboard<'_>, kind: &str, who: &str) -> Response {
    let page = dashboard.page(
        crate::admin_pages::INSTALLATION,
        200,
        &format!("the installation's page, to add {kind} {who:?}"),
    );
    let form = add_form(&page);
    let action = page.action_of(&form);
    dashboard
        .form_request_from(
            &page.response,
            &crate::browser::target_of(&action),
            &form.body(&[("kind", kind), ("who", who)]),
        )
        .send()
}

/// The form of the page that asks before `entry` is removed, submitted as
/// a person submits it. The answer.
pub fn remove_with_form(dashboard: &Dashboard<'_>, entry: &Entry) -> Response {
    let page = dashboard.page(
        &remove_page_target(entry),
        200,
        &format!("the page that asks before removing {}", entry.key()),
    );
    let forms = page.forms_of("remove-administrator");
    let [form] = forms.as_slice() else {
        panic!(
            "expected one `form[data-vm-form=\"remove-administrator\"]` on the page that asks, found {}\n{}",
            forms.len(),
            page.describe()
        );
    };
    let action = page.action_of(form);
    dashboard
        .form_request_from(
            &page.response,
            &crate::browser::target_of(&action),
            &form.body(&[]),
        )
        .send()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn entries_are_read_into_their_keys() {
        assert_eq!(
            entry_key(&json!({ "user": "bob", "name": null, "email": "b@x" })).as_deref(),
            Some("user:bob")
        );
        assert_eq!(
            entry_key(&json!({ "group": "ops", "source": "directory" })).as_deref(),
            Some("group:ops")
        );
        assert_eq!(
            entry_key(&json!({ "group": "ops", "source": "platform" })).as_deref(),
            Some("platform-group:ops")
        );
        assert_eq!(entry_key(&json!({ "group": "ops" })), None, "no source");
        assert_eq!(
            Entry::platform_group("g").json(),
            json!({ "group": "g", "source": "platform" })
        );
        assert_eq!(
            entry_key(&json!({ "email": "a@x", "pending": true })).as_deref(),
            Some("email:a@x")
        );
        assert_eq!(entry_key(&json!({ "email": "a@x" })), None);
        assert_eq!(entry_key(&json!({ "user": "a", "group": "b" })), None);
        assert_eq!(Entry::email("a@x").key(), "email:a@x");
        assert_eq!(Entry::group("g").json(), json!({ "group": "g" }));
        assert_eq!(
            Entry::user("u").connect_option(),
            "--administrator-user".to_owned()
        );
    }
}
