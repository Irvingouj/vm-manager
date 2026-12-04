//! Names of directory Groups (CONTRACT.md, "Asking the directory for a
//! person's Groups: Names of directory Groups"): `display_name` beside every
//! answered entry and `through` naming a directory Group (null when the
//! platform was never told a name, always null with the claim alone);
//! `GET /v1/directory-groups` and `vibe admin directory-groups`;
//! `directory_groups` of `GET /v1/me`, `/me` and `vibe whoami --json`; the
//! Dashboard shows the name with the id.
//!
//! Red now: nothing is asked, and no answer has `display_name`.

use blackbox::admin_pages::{GROUPS, resource_target};
use blackbox::dashboard::{oidc_page, oidc_sign_in};
use blackbox::directory::{
    DirGroup, Reply, claim_world, deploy, elsewhere, entra_world, google_world, grant_to_group,
    holding, operation_in_browser, register,
};
use blackbox::oidc::Person;
use blackbox::sessions::{ADA, Installation, post_as_tool};
use blackbox::tool::{Machine, bearer};
use serde_json::{Value, json};

/// The entry of `group` among `entries`, by `group`.
fn entry_of<'a>(entries: &'a Value, group: &str) -> &'a Value {
    entries
        .as_array()
        .and_then(|a| a.iter().find(|e| e["group"] == group))
        .unwrap_or_else(|| panic!("no entry of {group} in {entries}"))
}

fn grants(at: &Installation, admin: &str, resource: &str) -> Value {
    let answer = bearer(&at.vm, &format!("/v1/resources/{resource}/grants"), admin).send();
    assert_eq!(answer.status, 200, "{}", answer.describe());
    answer.json()["grants"].clone()
}

#[test]
fn display_name_is_null_until_a_sign_in_tells_it_and_then_beside_every_entry() {
    // Red now: no `display_name`; `far` has no Groups.
    let (at, graph) = entra_world(&[elsewhere("far")], None, &[]);
    graph.reply(
        "far",
        Reply::objects(&[DirGroup::group("g-1", "Finance"), DirGroup::unnamed("g-2")]),
    );
    let admin = at.tool_credential_for(ADA);
    let _db = register(&at, &admin, "ledger");
    grant_to_group(&at, &admin, "ledger", "g-1", "read");
    grant_to_group(&at, &admin, "ledger", "g-2", "write");
    let before = grants(&at, &admin, "ledger");
    for id in ["g-1", "g-2"] {
        let entry = entry_of(&before, id);
        assert_eq!(entry["source"], "directory", "{entry}");
        assert_eq!(
            entry.get("display_name"),
            Some(&Value::Null),
            "never told: {entry}"
        );
    }
    let far = at.tool_credential_for("far");
    let after = grants(&at, &admin, "ledger");
    assert_eq!(entry_of(&after, "g-1")["display_name"], "Finance");
    assert_eq!(
        entry_of(&after, "g-2").get("display_name"),
        Some(&Value::Null),
        "Graph gave no name"
    );
    // The Grants of a Group.
    let of = bearer(&at.vm, "/v1/admin/grants?group=g-1", &admin).send();
    assert_eq!(of.status, 200, "{}", of.describe());
    assert!(
        of.text().contains("\"display_name\":\"Finance\""),
        "{}",
        of.text()
    );
    // The administrators' list.
    let changed = post_as_tool(
        &at,
        &admin,
        "/v1/administrators",
        &json!({ "add": [{ "group": "g-1" }] }),
    );
    assert_eq!(changed.status, 200, "{}", changed.describe());
    assert_eq!(
        entry_of(&changed.json()["administrators"], "g-1")["display_name"],
        "Finance"
    );
    // `through` in the Operation log.
    let pulled = bearer(&at.vm, "/v1/resources/ledger/structure", &far).send();
    assert_eq!(pulled.status, 200, "{}", pulled.describe());
    let log = bearer(&at.vm, "/v1/operation-log?limit=1000", &admin)
        .send()
        .json();
    let entry = log["entries"]
        .as_array()
        .and_then(|a| {
            a.iter()
                .find(|e| e["operation"] == "structure" && e["user"] == "far")
        })
        .cloned()
        .unwrap_or_else(|| panic!("far's structure entry: {log}"));
    assert_eq!(entry["through"]["group"], "g-2", "write decides: {entry}");
    assert_eq!(entry["through"].get("display_name"), Some(&Value::Null));
}

#[test]
fn with_the_claim_alone_display_name_is_always_null() {
    // Red now: no `display_name`.
    let at = claim_world(&[holding("claimed", &["finance"])], &[]);
    let admin = at.tool_credential_for(ADA);
    let _db = register(&at, &admin, "ledger");
    grant_to_group(&at, &admin, "ledger", "finance", "read");
    at.tool_credential_for("claimed");
    let entry = entry_of(&grants(&at, &admin, "ledger"), "finance").clone();
    assert_eq!(entry.get("display_name"), Some(&Value::Null), "{entry}");
}

#[test]
fn directory_groups_lists_what_was_seen_by_name_then_id_with_q_and_more() {
    // Red now: there is no `GET /v1/directory-groups`.
    let (at, graph) = entra_world(&[elsewhere("a"), elsewhere("b"), elsewhere("c")], None, &[]);
    graph.reply(
        "a",
        Reply::objects(&[
            DirGroup::group("z-1", "Beta"),
            DirGroup::group("a-9", "alpha"),
            DirGroup::group("a-1", "Beta"),
            DirGroup::unnamed("n-1"),
        ]),
    );
    let admin = at.tool_credential_for(ADA);
    let a = at.tool_credential_for("a");
    let refused = bearer(&at.vm, "/v1/directory-groups", &a).send();
    assert_eq!(refused.status, 403, "{}", refused.describe());
    assert_eq!(refused.json()["error"]["reason"], "not-an-administrator");
    let answer = bearer(&at.vm, "/v1/directory-groups", &admin).send();
    assert_eq!(answer.status, 200, "{}", answer.describe());
    let body = answer.json();
    assert_eq!(body["more"], false, "{body}");
    let ids: Vec<&str> = body["groups"]
        .as_array()
        .map(|a| a.iter().filter_map(|g| g["group"].as_str()).collect())
        .unwrap_or_default();
    assert_eq!(ids.len(), 4, "{body}");
    assert_eq!(
        ids.iter()
            .filter(|i| **i != "n-1")
            .copied()
            .collect::<Vec<_>>(),
        ["a-9", "a-1", "z-1"],
        "by name (alpha, Beta, Beta) then id: {body}"
    );
    for group in body["groups"].as_array().unwrap() {
        assert!(group["seen_at"].is_string(), "{group}");
        assert!(group.get("display_name").is_some(), "{group}");
    }
    let found = bearer(&at.vm, "/v1/directory-groups?q=ALPHA", &admin)
        .send()
        .json();
    assert_eq!(found["groups"].as_array().map(Vec::len), Some(1), "{found}");
    assert_eq!(found["groups"][0]["group"], "a-9");
    let by_id = bearer(&at.vm, "/v1/directory-groups?q=z-", &admin)
        .send()
        .json();
    assert_eq!(by_id["groups"][0]["group"], "z-1", "{by_id}");
    // At most 1,000: two people with 600 Groups each, none in common.
    graph.reply(
        "b",
        Reply::Many {
            count: 600,
            per_page: 999,
        },
    );
    let others: Vec<DirGroup> = (0..600)
        .map(|n| DirGroup::group(&format!("other-{n:04}"), &format!("Other {n}")))
        .collect();
    graph.reply("c", Reply::objects(&others));
    at.tool_credential_for("b");
    at.tool_credential_for("c");
    let full = bearer(&at.vm, "/v1/directory-groups", &admin).send().json();
    assert_eq!(full["groups"].as_array().map(Vec::len), Some(1000));
    assert_eq!(full["more"], true);
    // The tool prints the API's answer.
    let machine = Machine::new();
    at.sign_in_tool(&machine, ADA);
    let printed = machine
        .run(&["admin", "directory-groups", "--query", "alpha", "--json"])
        .ok_json();
    assert_eq!(printed, found, "--json: the API's answer as it is");
    let words = machine
        .run(&["admin", "directory-groups", "--query", "alpha"])
        .ok_text();
    assert!(words.contains("alpha") && words.contains("a-9"), "{words}");
}

#[test]
fn google_groups_are_listed_with_their_address() {
    // Red now: there is no `GET /v1/directory-groups`.
    let (at, google, _key) = google_world(
        &[Person::new("ann")
            .email("ann@example.test")
            .groups_claim(None)],
        None,
        &[],
    );
    google.reply(
        "ann@example.test",
        Reply::objects(&[DirGroup::google("01abc", "Finance", "finance@example.test")]),
    );
    at.tool_credential_for("ann");
    let admin = at.tool_credential_for(ADA);
    let body = bearer(&at.vm, "/v1/directory-groups?q=finance%40", &admin)
        .send()
        .json();
    assert_eq!(body["groups"][0]["group"], "01abc", "{body}");
    assert_eq!(body["groups"][0]["display_name"], "Finance");
    assert_eq!(body["groups"][0]["email"], "finance@example.test");
}

#[test]
fn me_and_whoami_say_directory_groups_in_the_order_of_groups() {
    // Red now: no `directory_groups`.
    let (at, graph) = entra_world(&[elsewhere("far")], None, &[]);
    graph.reply(
        "far",
        Reply::objects(&[DirGroup::group("g-1", "Finance"), DirGroup::unnamed("g-2")]),
    );
    let mut browser = at.browser_as("far");
    oidc_sign_in(&at, &mut browser);
    let me = at.me(&mut browser).json();
    let expected = |groups: &Value| -> Value {
        Value::Array(
            groups
                .as_array()
                .unwrap()
                .iter()
                .map(|g| {
                    let name = if g == "g-1" {
                        json!("Finance")
                    } else {
                        Value::Null
                    };
                    json!({ "group": g, "display_name": name })
                })
                .collect(),
        )
    };
    assert_eq!(me["directory_groups"], expected(&me["groups"]), "/me: {me}");
    let credential = at.tool_credential_for("far");
    let api = bearer(&at.vm, "/v1/me", &credential).send().json();
    assert_eq!(api["directory_groups"], expected(&api["groups"]), "{api}");
    let machine = Machine::new();
    at.sign_in_tool(&machine, "far");
    let who = machine.run(&["whoami", "--json"]).ok_json();
    assert_eq!(who["directory_groups"], expected(&who["groups"]), "{who}");
}

/// Fails unless `page` has one element `data-vm-group-id="<id>"` whose
/// words hold `name` (or, with none, the id alone).
fn assert_group_shown(page: &blackbox::dashboard::Page, id: &str, name: Option<&str>, what: &str) {
    let found = page.root().with_attr_value("data-vm-group-id", id);
    let [element] = found.as_slice() else {
        panic!(
            "{what}: one `data-vm-group-id=\"{id}\"`\n{}",
            page.describe()
        );
    };
    let text = element.text();
    match name {
        Some(name) => assert!(text.contains(name) && text.contains(id), "{what}: {text}"),
        None => assert!(text.contains(id), "{what}: the id alone: {text}"),
    }
}

#[test]
fn the_dashboard_shows_the_name_with_the_id() {
    // Red now: no list of directory Groups; no `data-vm-group-id`.
    let (at, graph) = entra_world(&[elsewhere("far")], None, &[]);
    graph.reply(
        "far",
        Reply::objects(&[DirGroup::group("g-1", "Finance"), DirGroup::unnamed("g-2")]),
    );
    let admin = at.tool_credential_for(ADA);
    let _db = register(&at, &admin, "ledger");
    grant_to_group(&at, &admin, "ledger", "g-1", "read");
    grant_to_group(&at, &admin, "ledger", "g-2", "read");
    at.tool_credential_for("far");
    let mut browser = at.browser_as(ADA);
    oidc_sign_in(&at, &mut browser);
    let groups = oidc_page(&at, &mut browser, GROUPS, 200, "the Groups section");
    assert_group_shown(&groups, "g-1", Some("Finance"), "the Groups section");
    assert_group_shown(&groups, "g-2", None, "the Groups section");
    let resource = oidc_page(
        &at,
        &mut browser,
        &resource_target("ledger"),
        200,
        "the Resource's page",
    );
    assert_group_shown(&resource, "g-1", Some("Finance"), "a Grant's holder");
    assert_group_shown(&resource, "g-2", None, "a Grant's holder");
}

#[test]
fn entries_of_sharing_and_of_the_contributors_have_display_name() {
    // Red now: no `display_name`.
    let (at, graph) = entra_world(&[elsewhere("far")], None, &[]);
    graph.reply("far", Reply::objects(&[DirGroup::group("g-1", "Finance")]));
    let admin = at.tool_credential_for(ADA);
    deploy(&at, &admin, "board", "honest.js", &[]);
    at.tool_credential_for("far");
    let shared = post_as_tool(
        &at,
        &admin,
        "/v1/applications/board/sharing",
        &json!({ "add": [{ "group": "g-1" }] }),
    );
    assert_eq!(shared.status, 200, "{}", shared.describe());
    let body = shared.json();
    assert_eq!(
        entry_of(&body["shared_with"], "g-1")["display_name"],
        "Finance"
    );
    assert_eq!(entry_of(&body["added"], "g-1")["display_name"], "Finance");
    let contributors = post_as_tool(
        &at,
        &admin,
        "/v1/applications/board/contributors",
        &json!({ "add": [{ "group": "g-1" }] }),
    );
    assert_eq!(contributors.status, 200, "{}", contributors.describe());
    let body = contributors.json();
    assert_eq!(
        entry_of(&body["contributors"], "g-1")["display_name"],
        "Finance"
    );
    let read = bearer(&at.vm, "/v1/applications/board", &admin)
        .send()
        .json();
    assert_eq!(
        entry_of(&read["shared_with"], "g-1")["display_name"],
        "Finance"
    );
    assert_eq!(
        entry_of(&read["contributors"], "g-1")["display_name"],
        "Finance"
    );
}

#[test]
fn what_application_code_is_handed_does_not_gain_display_name_and_the_api_does() {
    // Red now: nothing is asked: the code is refused without `through`.
    let (at, graph) = entra_world(&[elsewhere("far")], None, &[]);
    graph.reply("far", Reply::objects(&[DirGroup::group("g-1", "Finance")]));
    let admin = at.tool_credential_for(ADA);
    let _db = register(&at, &admin, "ledger");
    grant_to_group(&at, &admin, "ledger", "g-1", "structure");
    deploy(&at, &admin, "board", "operations.js", &[("ledger", "read")]);
    let mut browser = at.browser_as("far");
    oidc_sign_in(&at, &mut browser);
    let answer = operation_in_browser(
        &at,
        &mut browser,
        "board",
        &json!({ "operation": "query", "arguments": { "resource": "ledger", "sql": "select 1" } }),
    );
    let refusal = &answer["refused"]["refusal"];
    assert_eq!(refusal["reason"], "no-grant", "{answer}");
    assert_eq!(
        refusal["through"],
        json!({ "group": "g-1", "source": "directory" }),
        "what the code is handed stays `{{ group, source }}`: {answer}"
    );
    let log = bearer(&at.vm, "/v1/operation-log?limit=1000", &admin)
        .send()
        .json();
    let entry = log["entries"]
        .as_array()
        .and_then(|a| {
            a.iter()
                .find(|e| e["user"] == "far" && e["outcome"] == "refused")
        })
        .cloned()
        .unwrap_or_else(|| panic!("far's refused entry: {log}"));
    assert_eq!(
        entry["through"],
        json!({ "group": "g-1", "source": "directory", "display_name": "Finance" }),
        "the API's answer has it: {entry}"
    );
}

#[test]
fn entries_named_before_anybody_signs_in_show_the_name_once_a_sign_in_tells_it() {
    // "the name as the platform knows it when the entry is read": every list
    // names `g-1` first, nobody whose sign-in brings its name has signed in
    // (null everywhere); then `far` signs in, and with no restart and no
    // change of the lists each answer and page shows the name.
    let (at, graph) = entra_world(&[elsewhere("far")], None, &[]);
    graph.reply("far", Reply::objects(&[DirGroup::group("g-1", "Finance")]));
    let admin = at.tool_credential_for(ADA);
    let _db = register(&at, &admin, "ledger");
    grant_to_group(&at, &admin, "ledger", "g-1", "read");
    deploy(&at, &admin, "board", "honest.js", &[]);
    for (target, body) in [
        (
            "/v1/applications/board/sharing",
            json!({ "add": [{ "group": "g-1" }] }),
        ),
        (
            "/v1/applications/board/contributors",
            json!({ "add": [{ "group": "g-1" }] }),
        ),
        ("/v1/administrators", json!({ "add": [{ "group": "g-1" }] })),
    ] {
        let answer = post_as_tool(&at, &admin, target, &body);
        assert_eq!(answer.status, 200, "{target}: {}", answer.describe());
    }
    let read = |name: Option<&str>, when: &str| {
        let want = name.map_or(Value::Null, |n| json!(n));
        let grants = grants(&at, &admin, "ledger");
        assert_eq!(
            entry_of(&grants, "g-1")["display_name"],
            want,
            "{when}: the Grant"
        );
        let application = bearer(&at.vm, "/v1/applications/board", &admin)
            .send()
            .json();
        for list in ["shared_with", "contributors"] {
            assert_eq!(
                entry_of(&application[list], "g-1")["display_name"],
                want,
                "{when}: {list}"
            );
        }
        let administrators = bearer(&at.vm, "/v1/administrators", &admin).send().json();
        assert_eq!(
            entry_of(&administrators["administrators"], "g-1")["display_name"],
            want,
            "{when}: the administrators' list"
        );
    };
    read(None, "before anybody signed in");
    at.tool_credential_for("far");
    read(Some("Finance"), "once far signed in");
    let mut browser = at.browser_as(ADA);
    oidc_sign_in(&at, &mut browser);
    let application = oidc_page(
        &at,
        &mut browser,
        "/applications/board",
        200,
        "the Application",
    );
    // Shared with and a Contributor: the Group is shown in each list.
    let shown = application
        .root()
        .with_attr_value("data-vm-group-id", "g-1");
    assert!(
        shown.len() >= 2 && shown.iter().all(|e| e.text().contains("Finance")),
        "the Application's page: the name with the id in each list\n{}",
        application.describe()
    );
    let installation = oidc_page(
        &at,
        &mut browser,
        blackbox::admin_pages::INSTALLATION,
        200,
        "the installation",
    );
    assert_group_shown(
        &installation,
        "g-1",
        Some("Finance"),
        "the installation's page",
    );
}

#[test]
fn the_operation_log_s_page_shows_a_through_directory_group_with_its_name() {
    // Red now (not run before this round): the entry's `through` is shown
    // with no `data-vm-group-id`.
    let (at, graph) = entra_world(&[elsewhere("far")], None, &[]);
    graph.reply("far", Reply::objects(&[DirGroup::group("g-1", "Finance")]));
    let admin = at.tool_credential_for(ADA);
    let _db = register(&at, &admin, "ledger");
    grant_to_group(&at, &admin, "ledger", "g-1", "read");
    let far = at.tool_credential_for("far");
    let pulled = bearer(&at.vm, "/v1/resources/ledger/structure", &far).send();
    assert_eq!(pulled.status, 200, "{}", pulled.describe());
    let mut browser = at.browser_as(ADA);
    oidc_sign_in(&at, &mut browser);
    let page = oidc_page(
        &at,
        &mut browser,
        blackbox::admin_pages::OPERATION_LOG,
        200,
        "the Operation log's page",
    );
    assert_group_shown(&page, "g-1", Some("Finance"), "`through` of far's entry");
}

/// The ids `GET /v1/directory-groups` answers `admin`, in order.
fn seen(at: &Installation, admin: &str) -> Vec<String> {
    let answer = bearer(&at.vm, "/v1/directory-groups", admin).send();
    assert_eq!(answer.status, 200, "{}", answer.describe());
    answer.json()["groups"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|g| g["group"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// `PUT /v1/oidc` with `admin`'s credential, which must be `200`.
fn put_again(at: &Installation, admin: &str, connection: &blackbox::connection::Connection) {
    let answer = blackbox::connection::put_oidc(&at.vm, Some(admin), &connection.body());
    assert_eq!(
        answer.status,
        200,
        "{}",
        blackbox::connection::shown(&answer, &[connection.secret().expose()])
    );
}

/// An Entra installation where `far` signed in and was seen in `g-1`;
/// Ada's tool credential.
fn seen_world() -> (Installation, blackbox::directory::Graph, String) {
    let (at, graph) = entra_world(&[elsewhere("far")], None, &[]);
    graph.reply("far", Reply::objects(&[DirGroup::group("g-1", "Finance")]));
    at.tool_credential_for("far");
    let admin = at.tool_credential_for(ADA);
    assert_eq!(seen(&at, &admin), ["g-1"], "the harness's own check");
    (at, graph, admin)
}

#[test]
fn a_connection_to_another_entra_endpoint_empties_what_was_seen() {
    // Red now: what was seen stays.
    use blackbox::connection::Directory;
    use blackbox::directory::{Graph, connection_with};
    let (at, _graph, admin) = seen_world();
    let other = Graph::start(&at.provider.access_tokens());
    put_again(
        &at,
        &admin,
        &connection_with(
            &at.provider,
            Some(Directory::entra(None, &other.endpoint())),
        ),
    );
    assert_eq!(
        seen(&at, &admin),
        Vec::<String>::new(),
        "another endpoint empties it"
    );
    drop(at);
}

#[test]
fn a_connection_to_another_issuer_empties_what_was_seen() {
    // Red now (not reached before this round: it was behind the endpoint's
    // check). The endpoint stays; Ada's credential ends with the issuer, so
    // she signs in again at the new provider.
    use blackbox::connection::Directory;
    use blackbox::directory::{ada_by_id, connection_with};
    let (mut at, graph, admin) = seen_world();
    let old = std::mem::replace(
        &mut at.provider,
        blackbox::oidc::Provider::start(&[ada_by_id()]),
    );
    put_again(
        &at,
        &admin,
        &connection_with(
            &at.provider,
            Some(Directory::entra(None, &graph.endpoint())),
        ),
    );
    let admin = at.tool_credential_for(ADA);
    assert_eq!(
        seen(&at, &admin),
        Vec::<String>::new(),
        "another issuer empties it"
    );
    drop(at);
    drop(old);
}

#[test]
fn a_new_client_secret_alone_empties_nothing() {
    // Passes now; pins that only a change of the directory empties it.
    use blackbox::connection::Directory;
    use blackbox::directory::connection_with;
    let (at, graph, admin) = seen_world();
    at.provider.also_take_secret("a-new-client-secret");
    put_again(
        &at,
        &admin,
        &connection_with(
            &at.provider,
            Some(Directory::entra(None, &graph.endpoint())),
        )
        .client_secret("a-new-client-secret"),
    );
    assert_eq!(seen(&at, &admin), ["g-1"], "a new client secret alone");
}

/// A Google installation where `ann` signed in and was seen in `01abc`;
/// the stand-in, the key and Ada's tool credential.
fn google_seen_world() -> (
    Installation,
    blackbox::directory::Google,
    blackbox::directory::GoogleKey,
    String,
) {
    let (at, google, key) = google_world(
        &[Person::new("ann")
            .email("ann@example.test")
            .groups_claim(None)],
        None,
        &[],
    );
    google.reply(
        "ann@example.test",
        Reply::objects(&[DirGroup::google("01abc", "Finance", "finance@example.test")]),
    );
    at.tool_credential_for("ann");
    let admin = at.tool_credential_for(ADA);
    assert_eq!(seen(&at, &admin), ["01abc"], "the harness's own check");
    (at, google, key, admin)
}

/// The Google `directory` with this key file's JSON and `subject`.
fn google_with(
    file: Value,
    google: &blackbox::directory::Google,
    subject: Option<&str>,
) -> blackbox::connection::Directory {
    blackbox::connection::Directory::google(file, None, subject, &google.endpoint())
}

#[test]
fn a_google_connection_with_the_same_key_empties_nothing_and_another_subject_empties_it() {
    // Red now: another subject leaves what was seen (the same key again
    // passes now).
    use blackbox::directory::connection_with;
    let (at, google, key, admin) = google_seen_world();
    let file = key.file_json(&google.token_uri());
    put_again(
        &at,
        &admin,
        &connection_with(&at.provider, Some(google_with(file.clone(), &google, None))),
    );
    assert_eq!(seen(&at, &admin), ["01abc"], "the same key put again");
    put_again(
        &at,
        &admin,
        &connection_with(
            &at.provider,
            Some(google_with(file, &google, Some("other-admin@example.test"))),
        ),
    );
    assert_eq!(
        seen(&at, &admin),
        Vec::<String>::new(),
        "another subject empties it"
    );
}

#[test]
fn a_google_connection_with_another_client_email_empties_what_was_seen() {
    // Red now (not reached before this round: it was behind the subject's
    // check).
    use blackbox::directory::connection_with;
    let (at, google, key, admin) = google_seen_world();
    let mut file = key.file_json(&google.token_uri());
    file["client_email"] = json!("another-account@vm-tests.iam.gserviceaccount.com");
    put_again(
        &at,
        &admin,
        &connection_with(&at.provider, Some(google_with(file, &google, None))),
    );
    assert_eq!(
        seen(&at, &admin),
        Vec::<String>::new(),
        "another client_email empties it"
    );
}

#[test]
fn a_name_or_an_address_that_is_empty_or_over_1024_bytes_is_as_if_none_was_given() {
    // Passes now; pins the bound of 1,024 bytes on a name and an address.
    let (at, graph) = entra_world(&[elsewhere("far")], None, &[]);
    let exact = "n".repeat(1024);
    let over = "o".repeat(1025);
    graph.reply(
        "far",
        Reply::objects(&[
            DirGroup::group("g-empty", ""),
            DirGroup::group("g-over", &over),
            DirGroup::group("g-exact", &exact),
        ]),
    );
    at.tool_credential_for("far");
    let admin = at.tool_credential_for(ADA);
    let body = bearer(&at.vm, "/v1/directory-groups", &admin).send().json();
    let groups = &body["groups"];
    assert_eq!(
        entry_of(groups, "g-empty")["display_name"],
        Value::Null,
        "empty"
    );
    assert_eq!(
        entry_of(groups, "g-over")["display_name"],
        Value::Null,
        "1,025 bytes"
    );
    assert_eq!(
        entry_of(groups, "g-exact")["display_name"],
        json!(exact),
        "1,024 bytes kept"
    );
    drop(at);

    let (at, google, _key) = google_world(
        &[Person::new("ann")
            .email("ann@example.test")
            .groups_claim(None)],
        None,
        &[],
    );
    let exact_email = format!("{}@example.test", "e".repeat(1024 - "@example.test".len()));
    let over_email = format!("{}@example.test", "f".repeat(1025 - "@example.test".len()));
    google.reply(
        "ann@example.test",
        Reply::objects(&[
            DirGroup::google("01-empty", "", ""),
            DirGroup::google("01-over", &over, &over_email),
            DirGroup::google("01-exact", &exact, &exact_email),
        ]),
    );
    at.tool_credential_for("ann");
    let admin = at.tool_credential_for(ADA);
    let body = bearer(&at.vm, "/v1/directory-groups", &admin).send().json();
    let groups = &body["groups"];
    for id in ["01-empty", "01-over"] {
        let entry = entry_of(groups, id);
        assert_eq!(entry["display_name"], Value::Null, "{id}: {entry}");
        assert_eq!(entry["email"], Value::Null, "{id}: {entry}");
    }
    let entry = entry_of(groups, "01-exact");
    assert_eq!(entry["display_name"], json!(exact), "1,024 bytes kept");
    assert_eq!(entry["email"], json!(exact_email), "1,024 bytes kept");
}

#[test]
fn a_body_of_64_kib_and_one_byte_on_directory_groups_is_not_413() {
    // Red now (not run before this round): `413`, as on the paths whose
    // bodies are bounded to 64 KiB.
    let (at, admin) = {
        let (at, _graph, admin) = seen_world();
        (at, admin)
    };
    let answer = bearer(&at.vm, "/v1/directory-groups", &admin)
        .body(vec![b'x'; 64 * 1024 + 1])
        .send();
    assert_ne!(answer.status, 413, "{}", answer.describe());
    assert_eq!(
        answer.status,
        200,
        "the list answered: {}",
        answer.describe()
    );
    assert_eq!(answer.json()["groups"][0]["group"], "g-1");
}
