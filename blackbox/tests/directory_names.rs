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
