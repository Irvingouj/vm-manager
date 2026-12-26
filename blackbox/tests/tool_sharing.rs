//! The tool's commands of Contributors and sharing (CONTRACT.md,
//! "Contributors and sharing: The tool"): `vibe show`, `vibe share`,
//! `vibe unshare`, `vibe contributors add` and `vibe contributors remove`, what
//! they print and how they end; `vibe applications` with what is shared;
//! `vibe deploy`'s `visible_to`; the instruction file of a new project.
//!
//! Acceptance criteria: "The tool's output after a deploy or a share names
//! who can now see the Application"; "The tool's list of Applications for
//! a person is exactly those they contribute to or that are shared with
//! them".

use std::time::Duration;

use blackbox::deploy::{BUILDERS, deploy_approved_in_words, deploy_ok, deploy_project, signed_in};
use blackbox::people::{administrator, alice, bob, dana};
use blackbox::project::{help_commands, new_project, paragraphs, squashed, vm_commands_in};
use blackbox::scenario::vm;
use blackbox::sessions::{ADA, GRACE, Installation, ada, grace};
use blackbox::sharing::{
    BOARD, MAX_ENTRIES_A_REQUEST, MAX_SHARED_WITH, TRACED, add, assert_change_printed,
    assert_opens, contributors_ok, create_unshared, entry_named, expected, group, keys, share_ok,
    tool_json, user,
};
use blackbox::tool::{Machine, Run, bearer, signed_in_as};
use blackbox::{User, Vm, fixture_bundle, wait};
use serde_json::{Value, json};

const APP: &str = BOARD;

/// The program of [`blackbox::sharing::with_board`] and a machine signed in
/// as alice.
fn with_board() -> (Vm, Machine) {
    let vm = blackbox::sharing::with_board();
    let machine = signed_in_as(&vm, &alice().in_groups(&["staff"]));
    (vm, machine)
}

#[test]
fn vm_help_lists_show_share_unshare_and_contributors() {
    let help = Machine::new().run(&["--help"]);
    help.expect_code(0);
    let listed = help_commands(&help.stdout);
    for command in ["show", "share", "unshare", "contributors"] {
        assert!(
            listed.iter().any(|c| c == command),
            "expected `vibe --help` to list `{command}`, it lists {listed:?}"
        );
    }
}

#[test]
fn each_command_needs_a_sign_in() {
    let vm = vm();
    create_unshared(&vm, &alice().in_groups(&["staff"]), APP, TRACED);
    let machine = Machine::new();
    for args in [
        vec!["show", APP],
        vec!["share", APP, "--user", "bob"],
        vec!["unshare", APP, "--user", "bob"],
        vec!["contributors", "add", APP, "--user", "bob"],
        vec!["contributors", "remove", APP, "--user", "bob"],
    ] {
        tool_json(&machine, &args).json_error(4, "not-signed-in");
    }
}

#[test]
fn the_four_that_change_something_need_an_entry_and_an_application() {
    let (_vm, machine) = with_board();
    for args in [
        vec!["share", APP],
        vec!["unshare", APP],
        vec!["contributors", "add", APP],
        vec!["contributors", "remove", APP],
        vec!["share", "--user", "bob"],
        vec!["contributors", "add", "--group", "finance"],
        vec!["show"],
        vec!["contributors", "add", APP, "--everyone"],
        vec!["contributors", "remove", APP, "--everyone"],
        vec!["share", APP, "--user"],
        vec!["contributors", APP, "--user", "bob"],
    ] {
        let run = tool_json(&machine, &args);
        assert_eq!(
            run.code,
            Some(2),
            "expected exit code 2 for `vibe {}`\n{}",
            args.join(" "),
            run.describe()
        );
    }
}

#[test]
fn vm_share_prints_what_it_changed_and_who_can_see_it_now() {
    let (vm, machine) = with_board();
    let run = tool_json(
        &machine,
        &[
            "share", APP, "--user", "bob", "--group", "finance", "--user", "carol",
        ],
    );
    let printed = assert_change_printed(&run, APP);
    assert_eq!(
        keys(&printed["added"]),
        expected(&["user:bob", "group:finance", "user:carol"]),
        "{}",
        run.describe()
    );
    assert_eq!(printed["removed"], json!([]), "{}", run.describe());
    assert_eq!(
        keys(&printed["visible_to"]["contributors"]),
        expected(&["user:alice"])
    );
    assert_eq!(
        keys(&printed["visible_to"]["shared_with"]),
        expected(&["user:bob", "group:finance", "user:carol"])
    );
    assert_opens(&vm, &bob(), APP, "bob, after `vibe share`");
    // The same again: nothing changed, the same who can see it.
    let again = assert_change_printed(&tool_json(&machine, &["share", APP, "--user", "bob"]), APP);
    assert_eq!(again["added"], json!([]));
    assert_eq!(again["visible_to"], printed["visible_to"]);
}

#[test]
fn vm_unshare_prints_what_it_removed_and_bob_can_no_longer_open_it() {
    let (vm, machine) = with_board();
    share_ok(
        &vm.api_as(&alice().in_groups(&["staff"])),
        &vm,
        APP,
        &add(&[user("bob"), blackbox::sharing::everyone()]),
    );
    let run = tool_json(
        &machine,
        &[
            "unshare",
            APP,
            "--everyone",
            "--user",
            "bob",
            "--user",
            "zed",
        ],
    );
    let printed = assert_change_printed(&run, APP);
    assert_eq!(printed["added"], json!([]));
    assert_eq!(
        {
            let mut removed = keys(&printed["removed"]);
            removed.sort();
            removed
        },
        expected(&["everyone", "user:bob"]),
        "only what this command changed: zed was not there\n{}",
        run.describe()
    );
    assert_eq!(printed["visible_to"]["shared_with"], json!([]));
    // A removed entry is shown as it was kept: added by alice, through the
    // API, before this command.
    for key in ["user:bob", "everyone"] {
        assert_eq!(
            blackbox::sharing::entry_named(&printed["removed"], key)["added_by"],
            "alice",
            "{key} in `removed`\n{}",
            run.describe()
        );
    }
    blackbox::sharing::assert_cannot_open(&vm, &bob(), APP, "bob, after `vibe unshare`");
}

#[test]
fn vm_contributors_add_and_remove_print_what_changed_and_who_can_see_it() {
    let (vm, machine) = with_board();
    let added = assert_change_printed(
        &tool_json(
            &machine,
            &[
                "contributors",
                "add",
                APP,
                "--user",
                "bob",
                "--group",
                "finance",
            ],
        ),
        APP,
    );
    assert_eq!(
        keys(&added["added"]),
        expected(&["user:bob", "group:finance"])
    );
    assert_eq!(
        keys(&added["visible_to"]["contributors"]),
        expected(&["user:alice", "user:bob", "group:finance"])
    );
    let bobs = signed_in_as(&vm, &bob());
    let removed = assert_change_printed(
        &tool_json(
            &bobs,
            &[
                "contributors",
                "remove",
                APP,
                "--user",
                "alice",
                "--group",
                "finance",
            ],
        ),
        APP,
    );
    assert_eq!(
        keys(&removed["removed"]),
        expected(&["user:alice", "group:finance"])
    );
    assert_eq!(
        keys(&removed["visible_to"]["contributors"]),
        expected(&["user:bob"])
    );
}

#[test]
fn in_words_a_change_names_who_can_see_the_application_now() {
    let (vm, machine) = with_board();
    contributors_ok(
        &vm.api_as(&alice().in_groups(&["staff"])),
        &vm,
        APP,
        &add(&[group("board-keepers")]),
    );
    let run = machine.run(&[
        "share",
        APP,
        "--user",
        "bob",
        "--group",
        "finance",
        "--everyone",
    ]);
    let words = run.ok_text();
    for named in ["alice", "board-keepers", "bob", "finance"] {
        assert!(
            words.contains(named),
            "expected the words to name {named:?} among who can see it now\n{}",
            run.describe()
        );
    }
    assert!(
        words.to_ascii_lowercase().contains("everyone"),
        "expected the words to say everyone who can sign in can see it\n{}",
        run.describe()
    );
    // Unshared from all: visible to its Contributors only.
    let run = machine.run(&[
        "unshare",
        APP,
        "--user",
        "bob",
        "--group",
        "finance",
        "--everyone",
    ]);
    let words = run.ok_text().to_ascii_lowercase();
    assert!(
        words.contains("contributors only"),
        "expected the words to say it is visible to its Contributors only\n{}",
        run.describe()
    );
}

#[test]
fn vm_show_prints_the_application_as_the_api_answers_it() {
    let (vm, machine) = with_board();
    share_ok(
        &vm.api_as(&alice().in_groups(&["staff"])),
        &vm,
        APP,
        &add(&[user("bob"), group("finance")]),
    );
    let shown = tool_json(&machine, &["show", APP]).ok_json();
    assert_eq!(
        shown,
        vm.api_as(&alice().in_groups(&["staff"])).application(APP),
        "expected `vibe show --json` to print the Application as the API answers it"
    );
    let words = machine.run(&["show", APP]).ok_text();
    for named in [APP, "board.vm.test", "alice", "bob", "finance"] {
        assert!(
            words.contains(named),
            "expected the words of `vibe show` to name {named:?}\n{words}"
        );
    }
    // To someone it is shared with: who maintains it, and that only its
    // Contributors see whom it is shared with.
    let bobs = signed_in_as(&vm, &bob());
    let shown = tool_json(&bobs, &["show", APP]).ok_json();
    assert!(shown["shared_with"].is_null(), "{shown}");
    let words = bobs.run(&["show", APP]).ok_text();
    assert!(
        words.contains("alice") && !words.contains("finance"),
        "expected bob to see the Contributors and not whom it is shared with\n{words}"
    );
    assert!(
        words.to_ascii_lowercase().contains("contributors"),
        "expected the words to say only its Contributors see that list\n{words}"
    );
}

#[test]
fn refusals_keep_the_apis_reasons_and_end_with_their_exit_codes() {
    let (vm, machine) = with_board();
    let bobs = signed_in_as(&vm, &bob());
    tool_json(&bobs, &["show", APP]).json_error(3, "not-shared");
    tool_json(&bobs, &["share", APP, "--user", "bob"]).json_error(3, "not-a-contributor");
    tool_json(&bobs, &["contributors", "add", APP, "--user", "bob"])
        .json_error(3, "not-a-contributor");
    tool_json(&machine, &["show", "nothing-here"]).json_error(3, "not-found");
    tool_json(&machine, &["share", "nothing-here", "--user", "bob"]).json_error(3, "not-found");
    // An address nobody is known by is no refusal any more: it is kept
    // pending (CONTRACT.md, "A Grant is given to a person, a Group or
    // everyone: Naming a person by their address, in every list"), and
    // taken away again so that the bound below is reached as before.
    let pending = tool_json(&machine, &["share", APP, "--email", "bob@example.test"]).ok_json();
    assert_eq!(
        keys(&pending["added"]),
        expected(&["email:bob@example.test"]),
        "{pending}"
    );
    let gone = tool_json(&machine, &["unshare", APP, "--email", "bob@example.test"]).ok_json();
    assert_eq!(
        keys(&gone["removed"]),
        expected(&["email:bob@example.test"]),
        "{gone}"
    );
    tool_json(
        &machine,
        &["contributors", "remove", APP, "--user", "alice"],
    )
    .json_error(3, "last-contributor");
    // too-many is one of "the rest": exit code 1.
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    for round in 0..(MAX_SHARED_WITH / MAX_ENTRIES_A_REQUEST) {
        let batch: Vec<Value> = (0..MAX_ENTRIES_A_REQUEST)
            .map(|n| user(&format!("p{round}-{n}")))
            .collect();
        share_ok(&api, &vm, APP, &add(&batch));
    }
    tool_json(&machine, &["share", APP, "--user", "one-more"]).json_error(1, "too-many");
    // Without --json the message is on standard error.
    let run = bobs.run(&["share", APP, "--user", "bob"]);
    run.text_error(3);
}

#[test]
fn vm_applications_lists_those_contributed_to_and_those_shared_saying_which() {
    let vm = vm();
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    for name in ["kept-by-bob", "shared-to-bob", "not-for-bob"] {
        create_unshared(&vm, &alice().in_groups(&["staff"]), name, TRACED);
    }
    contributors_ok(&api, &vm, "kept-by-bob", &add(&[user("bob")]));
    share_ok(&api, &vm, "shared-to-bob", &add(&[group("finance")]));
    let bob_in_finance = bob().in_groups(&["finance"]);
    let machine = signed_in_as(&vm, &bob_in_finance);
    let listed = tool_json(&machine, &["applications"]).ok_json();
    let pairs: Vec<(String, Value)> = listed["applications"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            (
                a["name"].as_str().unwrap().to_owned(),
                a["contributor"].clone(),
            )
        })
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("kept-by-bob".to_owned(), json!(true)),
            ("shared-to-bob".to_owned(), json!(false)),
        ],
        "{listed}"
    );
    let words = machine.run(&["applications"]).ok_text();
    assert!(
        words.contains("kept-by-bob")
            && words.contains("shared-to-bob")
            && !words.contains("not-for-bob"),
        "{words}"
    );
    assert!(
        words.to_ascii_lowercase().contains("shared"),
        "expected the words to say which Applications are shared with the User\n{words}"
    );
}

#[test]
fn vm_deploy_names_whom_the_application_is_shared_with() {
    let vm = vm();
    let machine = signed_in(&vm);
    let name = "deployed-board";
    let project = deploy_project("sharing-deploy", name);
    let first = deploy_ok(&machine, &project.dir);
    assert_eq!(keys(&json!(first.contributors)), expected(&["user:dana"]));
    assert_eq!(first.shared_with, Vec::<Value>::new());
    let words = deploy_approved_in_words(&machine, &project.dir, &[]).ok_text();
    assert!(
        words.contains("vibe share") && words.to_ascii_lowercase().contains("contributors only"),
        "expected the words to say it is visible to its Contributors only and that `vibe share` shares it\n{words}"
    );
    share_ok(
        &vm.api_as(&dana().in_groups(&[BUILDERS])),
        &vm,
        name,
        &add(&[group("finance"), user("bob")]),
    );
    let shared = deploy_ok(&machine, &project.dir);
    assert_eq!(
        keys(&json!(shared.shared_with)),
        expected(&["group:finance", "user:bob"])
    );
    let words = deploy_approved_in_words(&machine, &project.dir, &[]).ok_text();
    for named in ["dana", "finance", "bob"] {
        assert!(
            words.contains(named),
            "expected the deploy's words to name {named:?} among who can see it\n{words}"
        );
    }
}

#[test]
fn the_instruction_file_says_who_can_see_an_application_and_names_the_commands() {
    let machine = Machine::new();
    let dir = machine.root().join("new-app");
    new_project(&machine, "new-app", &dir);
    let text = std::fs::read_to_string(dir.join("AGENTS.md")).unwrap();
    let named = vm_commands_in(&text);
    for command in ["share", "unshare", "contributors", "show"] {
        assert!(
            named.iter().any(|c| c == command),
            "expected AGENTS.md to name `vibe {command}`, it names {named:?}"
        );
    }
    let flat = squashed(&text);
    assert!(
        flat.contains("vibe contributors add"),
        "expected AGENTS.md to name `vibe contributors add`\n{text}"
    );
    let paragraphs = paragraphs(&text);
    assert!(
        paragraphs.iter().any(|p| {
            let lower = squashed(p).to_lowercase();
            lower.contains("contributors only") && lower.contains("shared")
        }),
        "expected a paragraph saying a deployed Application is visible to its Contributors only until it is shared\n{text}"
    );
    assert!(
        paragraphs.iter().any(|p| {
            let lower = squashed(p).to_lowercase();
            lower.contains("everyone") && lower.contains("ask") && lower.contains("builder")
        }),
        "expected a paragraph saying to ask the Builder before sharing with everyone\n{text}"
    );
    assert!(
        paragraphs.iter().any(|p| {
            let lower = squashed(p).to_lowercase();
            lower.contains("who can see") && lower.contains("share") && lower.contains("builder")
        }),
        "expected a paragraph saying to tell the Builder who can see it after a deploy or a share\n{text}"
    );
}

/// With OIDC: `--email` shows as the person's `user`, with `name` and
/// `email`; the words name each person by name and email, and say beside
/// an id that the platform never saw that person sign in.
#[test]
fn with_oidc_an_email_shows_as_the_person_and_an_id_never_seen_is_said_so() {
    let at = Installation::start_with(&[], &[ada(), grace()], &[]);
    let ada_credential = at.tool_credential_for(ADA);
    bearer(&at.vm, "/v1/applications", &ada_credential)
        .method("POST")
        .json(&json!({ "name": APP }))
        .send()
        .expect_status(201);
    let body = blackbox::source::verified_version_body_bearer(
        &at.vm,
        &ada_credential,
        APP,
        &blackbox::api::version_body(&fixture_bundle(TRACED)),
    );
    bearer(
        &at.vm,
        &format!("/v1/applications/{APP}/versions"),
        &ada_credential,
    )
    .method("POST")
    .json(&body)
    .send()
    .expect_status(201);
    // Grace signs in once (the Application is not shared with her yet).
    let mut browser = at.browser_as(GRACE);
    browser.navigate(&at.app_url(APP, "/"));
    let machine = Machine::new();
    at.sign_in_tool(&machine, ADA);
    let run = tool_json(
        &machine,
        &[
            "share",
            APP,
            "--email",
            "Grace@Example.test",
            "--user",
            "00u-typo",
        ],
    );
    let printed = assert_change_printed(&run, APP);
    let added = &printed["added"];
    assert_eq!(
        keys(added),
        vec![format!("user:{GRACE}"), "user:00u-typo".to_owned()],
        "{}",
        run.describe()
    );
    let grace_entry = blackbox::sharing::entry_named(added, &format!("user:{GRACE}"));
    assert_eq!(grace_entry["name"], "Grace Hopper", "{grace_entry}");
    assert_eq!(grace_entry["email"], "grace@example.test", "{grace_entry}");
    assert_eq!(grace_entry["added_by"], ADA, "{grace_entry}");
    let typo = blackbox::sharing::entry_named(added, "user:00u-typo");
    assert!(
        typo["name"].is_null() && typo["email"].is_null(),
        "a person never seen has `name` and `email` null: {typo}"
    );
    let words_run = machine.run(&["share", APP, "--user", "00u-typo"]);
    let words = words_run.ok_text();
    assert!(
        words.contains("Grace Hopper") && words.contains("grace@example.test"),
        "expected the words to name Grace by her name and email\n{words}"
    );
    assert!(
        words.contains("Ada Lovelace"),
        "expected the words to name the Contributor Ada by name\n{words}"
    );
    let typo_line = words
        .lines()
        .find(|l| l.contains("00u-typo"))
        .unwrap_or_else(|| panic!("expected the words to name 00u-typo\n{words}"))
        .to_ascii_lowercase();
    assert!(
        typo_line.contains("never")
            || typo_line.contains("not signed in")
            || typo_line.contains("not seen"),
        "expected the words to say beside 00u-typo that the platform never saw them sign in, got {typo_line:?}\n{words}"
    );
}

/// The `request` records of the platform's API (`/v1/...`) made as `id`.
fn api_requests_of(vm: &Vm, id: &str) -> Vec<Value> {
    vm.records()
        .into_iter()
        .filter(|r| {
            r["event"] == "request"
                && r["user"] == id
                && r["path"].as_str().is_some_and(|p| p.starts_with("/v1/"))
        })
        .collect()
}

/// Runs `vibe <args> --json` as the machine's User (`id`) and fails unless
/// it made exactly one request of the API, a `POST` to `path`, and no read
/// of the Application; returns the run.
fn run_as_one_request(vm: &Vm, machine: &Machine, id: &str, args: &[&str], path: &str) -> Run {
    // Every request the harness made as `id` before has its record in the
    // log once this one's is: each is written before its answer, so in
    // the order they were made.
    let marker = vm.api_as(&User::new(id)).me();
    marker.expect_status(200);
    let marker_id = marker.request_id();
    vm.wait_for_record("the `request` record of the harness's own request", |r| {
        r["event"] == "request" && r["request"] == marker_id.as_str()
    });
    let before = api_requests_of(vm, id);
    let posts = |records: &[Value]| {
        records
            .iter()
            .filter(|r| r["method"] == "POST" && r["path"] == path)
            .count()
    };
    let run = tool_json(machine, args);
    let after = wait::within(Duration::from_secs(10), Duration::from_millis(50), || {
        let after = api_requests_of(vm, id);
        if posts(&after) == posts(&before) {
            Err(())
        } else {
            Ok(after)
        }
    })
    .unwrap_or_else(|()| {
        panic!(
            "expected a `request` record of `POST {path}` for `vibe {}`\n{}",
            args.join(" "),
            run.describe()
        )
    });
    let made = after.get(before.len()..).unwrap_or_default();
    assert_eq!(
        made.len(),
        1,
        "expected `vibe {}` to be one request of the API, it made {made:?}",
        args.join(" ")
    );
    assert!(
        !made
            .iter()
            .any(|r| r["method"] == "GET" && r["path"] == format!("/v1/applications/{APP}")),
        "expected `vibe {}` not to read the Application first: {made:?}",
        args.join(" ")
    );
    run
}

#[test]
fn each_change_is_one_request_and_prints_what_the_api_answered_it_added_and_removed() {
    let (vm, machine) = with_board();
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    share_ok(&api, &vm, APP, &add(&[user("bob"), group("finance")]));
    let sharing = format!("/v1/applications/{APP}/sharing");
    let contributors = format!("/v1/applications/{APP}/contributors");

    let run = run_as_one_request(
        &vm,
        &machine,
        "alice",
        &[
            "share",
            APP,
            "--user",
            "carol",
            "--user",
            "bob",
            "--everyone",
        ],
        &sharing,
    );
    let printed = assert_change_printed(&run, APP);
    let now = api.application(APP);
    assert_eq!(
        printed["added"],
        json!([
            entry_named(&now["shared_with"], "user:carol"),
            entry_named(&now["shared_with"], "everyone")
        ]),
        "`added` is what the API answered: the entries as kept, not bob, who was there\n{}",
        run.describe()
    );
    assert_eq!(printed["removed"], json!([]), "{}", run.describe());
    assert_eq!(printed["visible_to"]["shared_with"], now["shared_with"]);
    assert_eq!(printed["visible_to"]["contributors"], now["contributors"]);

    let before = api.application(APP);
    let run = run_as_one_request(
        &vm,
        &machine,
        "alice",
        &[
            "unshare", APP, "--group", "finance", "--user", "zed", "--user", "bob",
        ],
        &sharing,
    );
    let printed = assert_change_printed(&run, APP);
    assert_eq!(
        printed["removed"],
        json!([
            entry_named(&before["shared_with"], "user:bob"),
            entry_named(&before["shared_with"], "group:finance")
        ]),
        "`removed` is what the API answered: each as it was kept, in the order added\n{}",
        run.describe()
    );
    assert_eq!(printed["added"], json!([]), "{}", run.describe());

    let run = run_as_one_request(
        &vm,
        &machine,
        "alice",
        &["contributors", "add", APP, "--user", "bob"],
        &contributors,
    );
    let printed = assert_change_printed(&run, APP);
    let now = api.application(APP);
    assert_eq!(
        printed["added"],
        json!([entry_named(&now["contributors"], "user:bob")]),
        "{}",
        run.describe()
    );

    // alice takes herself off: the API answers `shared_with` null to her
    // now, and so does the tool, whose words say only its Contributors see
    // whom it is shared with.
    let alices = entry_named(&now["contributors"], "user:alice").clone();
    let run = run_as_one_request(
        &vm,
        &machine,
        "alice",
        &["contributors", "remove", APP, "--user", "alice"],
        &contributors,
    );
    let printed = assert_change_printed(&run, APP);
    assert_eq!(printed["removed"], json!([alices]), "{}", run.describe());
    assert!(
        printed["visible_to"]["shared_with"].is_null(),
        "expected `visible_to.shared_with` null for someone no longer a Contributor\n{}",
        run.describe()
    );
    assert_eq!(
        keys(&printed["visible_to"]["contributors"]),
        expected(&["user:bob"])
    );
}

#[test]
fn in_words_a_contributor_who_took_themselves_off_is_told_only_contributors_see_whom_it_is_shared_with()
 {
    let (vm, machine) = with_board();
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    contributors_ok(&api, &vm, APP, &add(&[user("bob")]));
    share_ok(&api, &vm, APP, &add(&[group("night-shift")]));
    let run = machine.run(&["contributors", "remove", APP, "--user", "alice"]);
    let words = run.ok_text();
    let lower = words.to_ascii_lowercase();
    assert!(
        words.contains("bob"),
        "expected the words to name its Contributors\n{}",
        run.describe()
    );
    assert!(
        !words.contains("night-shift"),
        "expected the words not to say whom it is shared with, which she no longer sees\n{}",
        run.describe()
    );
    assert!(
        lower.contains("only") && lower.contains("contributors"),
        "expected the words to say only its Contributors see whom it is shared with\n{}",
        run.describe()
    );
}

#[test]
fn vm_versions_is_exit_code_3_for_someone_it_is_only_shared_with() {
    let (vm, machine) = with_board();
    share_ok(
        &vm.api_as(&alice().in_groups(&["staff"])),
        &vm,
        APP,
        &add(&[user("bob")]),
    );
    let bobs = signed_in_as(&vm, &bob());
    assert_opens(&vm, &bob(), APP, "bob, shared with");
    tool_json(&bobs, &["versions", APP]).json_error(3, "not-a-contributor");
    bobs.run(&["versions", APP]).text_error(3);
    // A Platform administrator who is not a Contributor reads them.
    let admins = signed_in_as(&vm, &administrator());
    tool_json(&admins, &["versions", APP]).ok_json();
    tool_json(&machine, &["versions", APP]).ok_json();
}
