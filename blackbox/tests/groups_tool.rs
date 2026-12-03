//! The tool's commands of Groups of the platform (CONTRACT.md, "Groups of
//! the platform: The tool"): `vibe groups`, every User's, and `vibe admin
//! group create | show | describe | members add | members remove |
//! remove`, a Platform administrator's, with `--json` as the API answers
//! and in words; `remove` without `--yes` is exit code `2` and asks
//! nothing; the API's refusals end with `3`; `--platform-group` beside
//! `--group` on every command that names a Group (`vibe admin grant`,
//! `revoke`, `grants`, `vibe admin administrators add` and `remove`, `vibe
//! admin connect-oidc --administrator-platform-group`, `vibe share`,
//! `unshare`, `vibe contributors add` and `remove`, `vibe setup
//! administrator --platform-group`, whose `unknown-group` is exit code
//! `1`); in words a Group is printed with its source wherever both could
//! be meant.
//!
//! Red now: the tool has no such commands and no `--platform-group`.

use blackbox::Vm;
use blackbox::admin::{self, json_run, request_records, words_run};
use blackbox::administrators::{self, Entry, code_of, list_of, printed, run_on_host, shown};
use blackbox::connection::{Connection, connect_signed_in};
use blackbox::groups::{add_users, create_ok, grant_ok, member_keys, named_by, show_ok};
use blackbox::holders::grants_on;
use blackbox::people::{administrator, alice, bob};
use blackbox::project::help_commands;
use blackbox::scenario::{RESOURCE, Scenario};
use blackbox::sessions::{ADA, Installation, ada_administrator, grace, post_as_tool};
use blackbox::sharing::{TRACED, create_unshared, expected, keys};
use blackbox::tool::{Machine, assert_wrong_command_line, signed_in_as};
use serde_json::json;

const CREW: &str = "crew";
const APP: &str = "incident-board";

/// The program with [`RESOURCE`] registered, [`APP`] made by alice, the
/// Group of the platform [`CREW`], and a tool signed in as the
/// administrator.
fn world() -> (Scenario, Machine) {
    let s = Scenario::start();
    s.register(RESOURCE);
    create_unshared(&s.vm, &alice().in_groups(&["staff"]), APP, TRACED);
    create_ok(&s.vm, CREW, Some("The incident crew"));
    let machine = signed_in_as(&s.vm, &administrator());
    (s, machine)
}

/// The words of a run, one space between words, in lower case.
fn said(run: &blackbox::tool::Run) -> String {
    run.ok_text()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

#[test]
fn the_help_names_the_commands_and_their_options() {
    let help = Machine::new().run(&["--help"]);
    help.expect_code(0);
    assert!(
        help_commands(&help.stdout).iter().any(|c| c == "groups"),
        "{}",
        help.describe()
    );
    for (args, wanted) in [
        (vec!["admin", "--help"], vec!["group"]),
        (
            vec!["admin", "group", "--help"],
            vec!["create", "show", "describe", "members", "remove"],
        ),
        (
            vec!["admin", "group", "members", "--help"],
            vec!["add", "remove"],
        ),
    ] {
        let help = Machine::new().run(&args);
        help.expect_code(0);
        let listed = help_commands(&help.stdout);
        for command in wanted {
            assert!(
                listed.iter().any(|c| c == command),
                "{args:?}: expected `{command}` among {listed:?}"
            );
        }
    }
    for args in [
        vec!["admin", "grant", "--help"],
        vec!["admin", "revoke", "--help"],
        vec!["admin", "grants", "--help"],
        vec!["admin", "administrators", "add", "--help"],
        vec!["admin", "administrators", "remove", "--help"],
        vec!["share", "--help"],
        vec!["unshare", "--help"],
        vec!["contributors", "add", "--help"],
        vec!["contributors", "remove", "--help"],
        vec!["setup", "administrator", "--help"],
    ] {
        let help = Machine::new().run(&args);
        help.expect_code(0);
        assert!(
            help.stdout.contains("--platform-group") && help.stdout.contains("--group"),
            "{args:?} names --platform-group beside --group\n{}",
            help.describe()
        );
    }
    let help = Machine::new().run(&["admin", "connect-oidc", "--help"]);
    help.expect_code(0);
    assert!(
        help.stdout.contains("--administrator-platform-group"),
        "{}",
        help.describe()
    );
}

#[test]
fn each_needs_a_sign_in() {
    let machine = Machine::new();
    json_run(&machine, &["group", "show", CREW]).json_error(4, "not-signed-in");
    json_run(&machine, &["group", "create", CREW]).json_error(4, "not-signed-in");
    machine
        .run(&["groups", "--json"])
        .json_error(4, "not-signed-in");
}

#[test]
fn vibe_groups_is_every_users_and_prints_what_the_api_answers() {
    let (s, _) = world();
    create_ok(&s.vm, "a-team", None);
    let bob = signed_in_as(&s.vm, &bob());
    let printed = bob.run(&["groups", "--json"]).ok_json();
    assert_eq!(
        printed,
        s.vm.api_as(&blackbox::people::bob())
            .get("/v1/groups")
            .json()
    );
    let words = bob.run(&["groups"]).ok_text();
    for name in ["a-team", CREW, "The incident crew"] {
        assert!(words.contains(name), "{name} in {words}");
    }
}

#[test]
fn create_show_describe_and_members_print_the_group_as_the_api_answers() {
    let (s, machine) = world();
    let made = json_run(
        &machine,
        &["group", "create", "sre", "--description", "On call"],
    )
    .ok_json();
    assert_eq!(made, show_ok(&s.vm, "sre"), "create --json: the Group");
    let shown_json = json_run(&machine, &["group", "show", "sre"]).ok_json();
    assert_eq!(shown_json, show_ok(&s.vm, "sre"));
    let described = json_run(
        &machine,
        &["group", "describe", "sre", "--description", "Every week"],
    )
    .ok_json();
    assert_eq!(described["description"], "Every week");
    let added = json_run(
        &machine,
        &[
            "group",
            "members",
            "add",
            "sre",
            "--user",
            "bob",
            "--email",
            "later@example.test",
        ],
    )
    .ok_json();
    assert_eq!(
        keys(&added["added"]),
        expected(&["user:bob", "email:later@example.test"]),
        "{added}"
    );
    assert_eq!(added["removed"], json!([]));
    let removed = json_run(
        &machine,
        &["group", "members", "remove", "sre", "--user", "bob"],
    )
    .ok_json();
    assert_eq!(keys(&removed["removed"]), expected(&["user:bob"]));
    assert_eq!(
        member_keys(&removed),
        expected(&["email:later@example.test"])
    );
    // In words.
    let words = said(&words_run(&machine, &["group", "show", "sre"]));
    for named in ["sre", "every week", "later@example.test"] {
        assert!(words.contains(named), "{named} in {words}");
    }
    words_run(
        &machine,
        &["group", "members", "add", "sre", "--user", "carol"],
    )
    .ok_text();
}

#[test]
fn the_apis_refusals_end_with_3() {
    let (s, machine) = world();
    json_run(&machine, &["group", "create", CREW]).json_error(3, "name-taken");
    json_run(&machine, &["group", "show", "nothing"]).json_error(3, "not-found");
    let bob = signed_in_as(&s.vm, &bob());
    json_run(&bob, &["group", "create", "mine"]).json_error(3, "not-an-administrator");
    json_run(&bob, &["group", "show", CREW]).json_error(3, "not-an-administrator");
    json_run(
        &machine,
        &[
            "grant",
            RESOURCE,
            "--platform-group",
            "nowhere",
            "--access",
            "read",
        ],
    )
    .json_error(3, "unknown-group");
}

#[test]
fn remove_without_yes_is_exit_code_2_and_asks_nothing() {
    let (s, machine) = world();
    let asked = request_records(&s.vm);
    for json in [true, false] {
        let mut args = vec!["admin", "group", "remove", CREW];
        if json {
            args.push("--json");
        }
        assert_wrong_command_line(&machine.run(&args));
    }
    assert_eq!(request_records(&s.vm), asked, "nothing asked");
    show_ok(&s.vm, CREW);
}

#[test]
fn remove_with_yes_says_what_went_with_the_group() {
    let (s, machine) = world();
    add_users(&s.vm, CREW, &["bob"]);
    grant_ok(&s.vm, RESOURCE, CREW, "read");
    blackbox::sharing::share_ok(
        &s.vm.api_as(&alice().in_groups(&["staff"])),
        &s.vm,
        APP,
        &json!({ "add": [blackbox::sharing::platform_group(CREW)] }),
    );
    let before = show_ok(&s.vm, CREW);
    let words = said(&words_run(&machine, &["group", "remove", CREW, "--yes"]));
    for named in ["bob", RESOURCE, APP] {
        assert!(
            words.contains(named),
            "in words, what went with the Group names {named}: {words}"
        );
    }
    create_ok(&s.vm, CREW, None);
    add_users(&s.vm, CREW, &["bob"]);
    let printed = json_run(&machine, &["group", "remove", CREW, "--yes"]).ok_json();
    assert_eq!(
        member_keys(&printed["removed"]),
        expected(&["user:bob"]),
        "{printed}"
    );
    assert_eq!(named_by(&before).grants.len(), 1);
}

#[test]
fn grant_revoke_and_grants_take_platform_group_beside_group() {
    let (s, machine) = world();
    json_run(
        &machine,
        &[
            "grant",
            RESOURCE,
            "--platform-group",
            CREW,
            "--access",
            "write",
        ],
    )
    .ok_json();
    json_run(
        &machine,
        &["grant", RESOURCE, "--group", CREW, "--access", "read"],
    )
    .ok_json();
    let grants: Vec<(String, String)> = grants_on(&s.admin(), RESOURCE)
        .into_iter()
        .filter(|(k, _)| k.ends_with(":crew"))
        .collect();
    assert_eq!(
        grants,
        [
            ("group:crew".to_owned(), "read".to_owned()),
            ("platform-group:crew".to_owned(), "write".to_owned())
        ]
    );
    let of = json_run(&machine, &["grants", "--platform-group", CREW]).ok_json();
    assert_eq!(of["source"], "platform", "{of}");
    assert_eq!(of["grants"].as_array().map(Vec::len), Some(1), "{of}");
    // In words, the source wherever both could be meant.
    let words = said(&words_run(&machine, &["grants", "--resource", RESOURCE]));
    assert!(
        words.contains("group crew (directory)") && words.contains("group crew (platform)"),
        "{words}"
    );
    json_run(&machine, &["revoke", RESOURCE, "--platform-group", CREW]).ok_json();
    assert!(
        !grants_on(&s.admin(), RESOURCE)
            .iter()
            .any(|(k, _)| k == "platform-group:crew")
    );
    assert!(
        grants_on(&s.admin(), RESOURCE)
            .iter()
            .any(|(k, _)| k == "group:crew"),
        "the directory's untouched"
    );
    // Both at once is a command line that is not taken.
    assert_wrong_command_line(&machine.run(&[
        "admin",
        "revoke",
        RESOURCE,
        "--group",
        CREW,
        "--platform-group",
        CREW,
    ]));
}

#[test]
fn administrators_share_and_contributors_take_platform_group() {
    let (s, machine) = world();
    // The list is never empty again after its first entry: another entry,
    // so that taking the Group off is taken.
    administrators::change_ok(
        &s.vm,
        &administrator(),
        &administrators::change_body(&[Entry::user(&administrator().id)], &[]),
    );
    json_run(
        &machine,
        &["administrators", "add", "--platform-group", CREW],
    )
    .ok_json();
    assert!(
        administrators::keys(&list_of(&s.vm, &administrator()))
            .contains(&"platform-group:crew".to_owned())
    );
    let words = said(&words_run(&machine, &["administrators"]));
    assert!(words.contains("group crew (platform)"), "{words}");
    json_run(
        &machine,
        &["administrators", "remove", "--platform-group", CREW],
    )
    .ok_json();
    assert!(
        !administrators::keys(&list_of(&s.vm, &administrator()))
            .contains(&"platform-group:crew".to_owned())
    );

    let alice = signed_in_as(&s.vm, &alice().in_groups(&["staff"]));
    for (args, list, present) in [
        (
            vec!["share", APP, "--platform-group", CREW],
            "shared_with",
            true,
        ),
        (
            vec!["unshare", APP, "--platform-group", CREW],
            "shared_with",
            false,
        ),
        (
            vec!["contributors", "add", APP, "--platform-group", CREW],
            "contributors",
            true,
        ),
        (
            vec!["contributors", "remove", APP, "--platform-group", CREW],
            "contributors",
            false,
        ),
    ] {
        let mut with_json = args.clone();
        with_json.push("--json");
        alice.run(&with_json).ok_json();
        let application =
            s.vm.api_as(&blackbox::people::alice().in_groups(&["staff"]))
                .application(APP);
        assert_eq!(
            keys(&application[list]).contains(&"platform-group:crew".to_owned()),
            present,
            "{args:?}: {application}"
        );
    }
    alice
        .run(&["share", APP, "--platform-group", "nowhere", "--json"])
        .json_error(3, "unknown-group");
}

/// The program, its platform database, and [`CREW`] made.
fn host_world() -> Vm {
    let vm = admin::start();
    create_ok(&vm, CREW, None);
    vm
}

#[test]
fn setup_administrator_takes_platform_group_and_refuses_an_unknown_one_with_1() {
    let vm = host_world();
    let finished = run_on_host(
        Some(vm.platform().url()),
        &["--platform-group", CREW, "--json"],
    );
    assert_eq!(code_of(&finished), Some(0), "{}", shown(&finished));
    assert!(
        administrators::keys(&list_of(&vm, &administrator()))
            .contains(&"platform-group:crew".to_owned())
    );
    let before = list_of(&vm, &administrator());
    let refused = run_on_host(
        Some(vm.platform().url()),
        &["--platform-group", "nowhere", "--json"],
    );
    assert_eq!(code_of(&refused), Some(1), "{}", shown(&refused));
    assert_eq!(printed(&refused)["error"]["reason"], "unknown-group");
    assert_eq!(list_of(&vm, &administrator()), before, "nothing added");
}

#[test]
fn connect_oidc_takes_administrator_platform_group() {
    let at = Installation::start_with(&[], &[ada_administrator(), grace()], &[]);
    let admin = at.tool_credential_for(ADA);
    let made = post_as_tool(&at, &admin, "/v1/groups", &json!({ "name": CREW }));
    assert_eq!(made.status, 201, "{}", made.describe());
    let machine = Machine::new();
    at.sign_in_tool(&machine, ADA);
    let run = connect_signed_in(
        &machine,
        &Connection::to(&at.provider)
            .administrators(&[Entry::user(ADA), Entry::platform_group(CREW)]),
    );
    run.expect_code(0);
    assert!(
        administrators::keys(
            &blackbox::tool::bearer(&at.vm, administrators::PATH, &admin)
                .send()
                .json()["administrators"]
        )
        .contains(&"platform-group:crew".to_owned()),
        "the administrators' list holds the Group of the platform"
    );
    let unknown = connect_signed_in(
        &machine,
        &Connection::to(&at.provider)
            .administrators(&[Entry::user(ADA), Entry::platform_group("nowhere")]),
    );
    unknown.json_error(3, "unknown-group");
}

#[test]
fn every_listing_of_entries_in_words_says_each_groups_source() {
    // CONTRACT.md, "Groups of the platform: The tool": "a Group is printed
    // with its source wherever both could be meant, which is every listing
    // of entries".
    let (s, machine) = world();
    s.grant(RESOURCE, CREW, "read");
    grant_ok(&s.vm, RESOURCE, CREW, "write");
    administrators::change_ok(
        &s.vm,
        &administrator(),
        &administrators::change_body(&[Entry::group(CREW), Entry::platform_group(CREW)], &[]),
    );
    let alice_api = s.vm.api_as(&alice().in_groups(&["staff"]));
    let both = json!({ "add": [{ "group": CREW }, blackbox::sharing::platform_group(CREW)] });
    blackbox::sharing::share_ok(&alice_api, &s.vm, APP, &both);
    blackbox::sharing::contributors_ok(&alice_api, &s.vm, APP, &both);
    let directory = format!("group {CREW} (directory)");
    let platform = format!("group {CREW} (platform)");
    // Each listing is checked, and the test says every one that failed.
    let mut failed: Vec<String> = Vec::new();
    for (what, words) in [
        (
            "the Grants of a Resource",
            said(&words_run(&machine, &["grants", "--resource", RESOURCE])),
        ),
        (
            "the administrators' list",
            said(&words_run(&machine, &["administrators"])),
        ),
    ] {
        if !(words.contains(&directory) && words.contains(&platform)) {
            failed.push(format!("{what}: {directory:?} and {platform:?} in {words}"));
        }
    }
    let of_directory = said(&words_run(&machine, &["grants", "--group", CREW]));
    if !(of_directory.contains(&directory) && !of_directory.contains(&platform)) {
        failed.push(format!(
            "the Grants of the directory's Group: {of_directory}"
        ));
    }
    let of_platform = said(&words_run(&machine, &["grants", "--platform-group", CREW]));
    if !(of_platform.contains(&platform) && !of_platform.contains(&directory)) {
        failed.push(format!(
            "the Grants of the Group of the platform: {of_platform}"
        ));
    }
    // Whom the Application is shared with and its Contributors: each of
    // the two Groups is in both lists.
    let alice = signed_in_as(&s.vm, &alice().in_groups(&["staff"]));
    let shown = said(&alice.run(&["show", APP]));
    for named in [&directory, &platform] {
        if shown.matches(named.as_str()).count() < 2 {
            failed.push(format!(
                "`vibe show` names {named:?} among whom it is shared with and among its Contributors: {shown}"
            ));
        }
    }
    assert!(failed.is_empty(), "{}", failed.join("\n"));
}

#[test]
fn taking_away_a_group_of_the_platform_that_does_not_exist_ends_with_3_unknown_group() {
    // CONTRACT.md, "Groups of the platform": `unknown-group` "where one is
    // added and where one is taken away alike". Not run before this round.
    let (s, machine) = world();
    json_run(
        &machine,
        &["revoke", RESOURCE, "--platform-group", "nowhere"],
    )
    .json_error(3, "unknown-group");
    json_run(
        &machine,
        &["administrators", "remove", "--platform-group", "nowhere"],
    )
    .json_error(3, "unknown-group");
    let alice = signed_in_as(&s.vm, &alice().in_groups(&["staff"]));
    alice
        .run(&["unshare", APP, "--platform-group", "nowhere", "--json"])
        .json_error(3, "unknown-group");
    alice
        .run(&[
            "contributors",
            "remove",
            APP,
            "--platform-group",
            "nowhere",
            "--json",
        ])
        .json_error(3, "unknown-group");
}
