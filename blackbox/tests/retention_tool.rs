//! The tool's commands for the retention period (CONTRACT.md, "Delete an
//! Application, and restore it within the retention period (#51): The
//! retention period setting (#199)"): `vibe retention`, `vibe admin
//! retention set` and `reset`, words and `--json`; help names; sign-in exit
//! `4`; a bad whole-number input exit `2` before anything is asked; the
//! API's refusals and exit `3`; the delete help and refusal, the restore
//! help, and the repository's commands page, release notes and deployment
//! guide saying the same about the default and a Platform administrator
//! setting another period.
//!
//! Red now: there are no such commands and the wording still promises a
//! fixed 30-day deadline.

use blackbox::admin;
use blackbox::people::{administrator, alice};
use blackbox::project::help_commands;
use blackbox::release::read_repository_file;
use blackbox::retention::{
    self, assert_says_default_and_settable, assert_unknown_setter_words, fence_after_heading,
};
use blackbox::sharing::tool_json;
use blackbox::tool::{Machine, assert_associated_data_removed, assert_delete_help, signed_in_as};

#[test]
fn the_help_names_retention_and_its_commands_have_json() {
    let machine = Machine::new();
    for args in [vec!["--help"], vec!["admin", "--help"]] {
        let help = machine.run(&args);
        help.expect_code(0);
        assert!(
            help_commands(&help.stdout)
                .iter()
                .any(|command| command == "retention"),
            "`vibe {}` names `retention`: {:?}",
            args.join(" "),
            help_commands(&help.stdout)
        );
    }
    for args in [
        vec!["retention", "--help"],
        vec!["admin", "retention", "set", "--help"],
        vec!["admin", "retention", "reset", "--help"],
    ] {
        let help = machine.run(&args);
        help.expect_code(0);
        assert!(help.stdout.contains("--json"), "{}", help.describe());
    }
}

#[test]
fn each_needs_a_sign_in() {
    let machine = Machine::new();
    for args in [
        vec!["retention"],
        vec!["admin", "retention", "set", "5"],
        vec!["admin", "retention", "reset"],
    ] {
        tool_json(&machine, &args).json_error(4, "not-signed-in");
    }
    machine.run(&["retention"]).text_error(4);
}

#[test]
fn vibe_retention_prints_the_api_s_object_and_in_words_who_set_it_and_when() {
    let vm = admin::start();
    let machine = signed_in_as(&vm, &alice());
    let api_answer = vm
        .api_as(&alice())
        .get(retention::PATH)
        .expect_status(200)
        .json();
    let printed = machine.run(&["retention", "--json"]).ok_json();
    assert_eq!(printed, api_answer, "the API's answer with --json");
    let words = machine.run(&["retention"]).ok_text();
    assert!(words.contains("30"), "the number of days: {words}");
    assert!(
        words.to_lowercase().contains("default"),
        "the default: {words}"
    );
    assert!(
        !words.contains(&administrator().id),
        "nobody set the default: {words}"
    );

    let set = retention::set(&vm, 5);
    let set_at = set["set_at"].as_str().unwrap_or_default();
    let date = set_at.get(..10).unwrap_or_default();
    assert!(!date.is_empty(), "{set}");
    let printed = machine.run(&["retention", "--json"]).ok_json();
    assert_eq!(printed, retention::read(&vm, &alice()));
    let words = machine.run(&["retention"]).ok_text();
    assert!(words.contains("5"), "the number of days: {words}");
    assert!(words.contains(&administrator().id), "who set it: {words}");
    assert!(words.contains(date), "when ({set_at}): {words}");
}

#[test]
fn with_an_unknown_setter_vibe_retention_names_unknown_the_date_and_never_default() {
    let vm = admin::start();
    let set = retention::set(&vm, 30);
    let set_at = set["set_at"].as_str().unwrap_or_default().to_owned();
    assert!(!set_at.is_empty(), "{set}");
    let rewritten = admin::rewrite_stored_text(&vm, &administrator().id, "bad\u{7}setter");
    assert!(
        rewritten >= 1,
        "the harness's own check: the setter is stored as written"
    );
    let vm = vm.restart();
    let machine = signed_in_as(&vm, &alice());
    let printed = machine.run(&["retention", "--json"]).ok_json();
    assert_eq!(printed["days"], 30, "{printed}");
    assert!(printed["set_by"].is_null(), "{printed}");
    assert_eq!(printed["set_at"], set_at.as_str(), "{printed}");
    let words = machine.run(&["retention"]).ok_text();
    assert_unknown_setter_words(&words, 30, &set_at, "vibe retention, unknown setter");
}

#[test]
fn set_and_reset_print_the_api_s_answer_and_say_what_holds_and_when_nothing_changed() {
    let vm = admin::start();
    let machine = signed_in_as(&vm, &administrator());
    let first = tool_json(&machine, &["admin", "retention", "set", "5"]).ok_json();
    assert_eq!(first["changed"], true, "{first}");
    assert_eq!(first["days"], 5, "{first}");
    assert_eq!(first["set_by"], administrator().id.as_str(), "{first}");
    assert_eq!(retention::read(&vm, &alice())["days"], 5);

    let again_json = tool_json(&machine, &["admin", "retention", "set", "5"]).ok_json();
    assert_eq!(again_json["changed"], false, "{again_json}");
    assert_eq!(again_json["set_by"], first["set_by"], "{again_json}");
    assert_eq!(again_json["set_at"], first["set_at"], "{again_json}");

    let changed_words = machine.run(&["admin", "retention", "set", "6"]).ok_text();
    assert!(changed_words.contains("6"), "{changed_words}");
    assert!(
        changed_words.to_lowercase().contains("day"),
        "days in the words: {changed_words}"
    );
    assert!(
        !changed_words.to_lowercase().contains("already"),
        "a change does not say already: {changed_words}"
    );
    let unchanged_words = machine.run(&["admin", "retention", "set", "6"]).ok_text();
    assert!(unchanged_words.contains("6"), "{unchanged_words}");
    assert!(
        unchanged_words.to_lowercase().contains("already"),
        "nothing changed says already that period: {unchanged_words}"
    );

    let reset = tool_json(&machine, &["admin", "retention", "reset"]).ok_json();
    assert_eq!(reset["changed"], true, "{reset}");
    assert_eq!(reset["days"], 30, "{reset}");
    assert!(reset["set_by"].is_null(), "{reset}");
    assert!(reset["set_at"].is_null(), "{reset}");
    let reset_unchanged = machine.run(&["admin", "retention", "reset"]).ok_text();
    assert!(reset_unchanged.contains("30"), "{reset_unchanged}");
    assert!(
        reset_unchanged.to_lowercase().contains("default"),
        "{reset_unchanged}"
    );
    assert!(
        reset_unchanged.to_lowercase().contains("already"),
        "nothing changed says already the default: {reset_unchanged}"
    );

    retention::set(&vm, 5);
    let changed_reset = machine.run(&["admin", "retention", "reset"]).ok_text();
    assert!(changed_reset.contains("30"), "{changed_reset}");
    assert!(
        changed_reset.to_lowercase().contains("default"),
        "{changed_reset}"
    );
    assert!(
        !changed_reset.to_lowercase().contains("already"),
        "a change does not say already: {changed_reset}"
    );
}

#[test]
fn a_days_value_that_is_no_whole_number_is_2_before_anything_is_asked() {
    // Not signed in: a `2` shows that nothing was asked (else `4`).
    let machine = Machine::new();
    for value in ["1.5", "ten", "1e3", "+5", "-5"] {
        let run = machine.run(&["admin", "retention", "set", value]);
        run.expect_code(2);
        assert!(
            run.stderr.to_lowercase().contains("days"),
            "the message names days: {}",
            run.describe()
        );
    }
    let run = machine.run(&["admin", "retention", "set"]);
    run.expect_code(2);
    assert!(
        run.stderr.to_lowercase().contains("days"),
        "the message names days: {}",
        run.describe()
    );
}

#[test]
fn a_value_outside_1_to_365_is_the_api_s_refusal_and_not_an_administrator_is_3() {
    let vm = admin::start();
    let admin_machine = signed_in_as(&vm, &administrator());
    for value in ["0", "366"] {
        let message = tool_json(&admin_machine, &["admin", "retention", "set", value])
            .json_error(3, "malformed");
        let plain = message.replace(',', "");
        assert!(
            message.to_lowercase().contains("days") && plain.contains("1") && plain.contains("365"),
            "value {value}: message names days and 1 to 365: {message:?}"
        );
    }
    retention::assert_default(&retention::read(&vm, &alice()));

    let user = signed_in_as(&vm, &alice());
    tool_json(&user, &["admin", "retention", "set", "5"]).json_error(3, "not-an-administrator");
    tool_json(&user, &["admin", "retention", "reset"]).json_error(3, "not-an-administrator");
    user.run(&["admin", "retention", "set", "5"]).text_error(3);
    user.run(&["admin", "retention", "reset"]).text_error(3);
    retention::assert_default(&retention::read(&vm, &alice()));
}

#[test]
fn delete_help_confirmation_and_restore_help_say_30_days_by_default_and_settable() {
    let vm = admin::start();
    vm.api_as(&alice())
        .create_application("board")
        .expect_status(201);
    let machine = signed_in_as(&vm, &alice());
    let delete_help = machine.run(&["delete", "--help"]).ok_text();
    assert_delete_help(&delete_help);
    assert_says_default_and_settable(&delete_help, "vibe delete --help", true);
    let missing = machine.run(&["delete", "board"]).text_error(3);
    assert_says_default_and_settable(&missing, "delete without confirmation", false);
    assert_associated_data_removed(&missing, "delete without confirmation");
    let wrong = machine
        .run(&["delete", "--json", "board", "--confirm", "other"])
        .json_error(3, "confirmation-required");
    assert_says_default_and_settable(&wrong, "delete confirmation-required message", false);
    assert_associated_data_removed(&wrong, "delete confirmation-required message");
    let restore_help = machine.run(&["admin", "restore", "--help"]).ok_text();
    assert_says_default_and_settable(&restore_help, "vibe admin restore --help", false);
}

#[test]
fn the_commands_page_release_notes_and_deploy_readme_say_the_same() {
    let page = read_repository_file("site/content/commands.md");
    let delete = fence_after_heading(&page, "### `vibe delete`", "site/content/commands.md");
    assert_says_default_and_settable(delete, "site/content/commands.md delete entry", true);
    assert_associated_data_removed(delete, "site/content/commands.md delete entry");
    let restore = fence_after_heading(
        &page,
        "### `vibe admin restore`",
        "site/content/commands.md",
    );
    assert_says_default_and_settable(restore, "site/content/commands.md restore entry", false);
    let notes = read_repository_file("docs/releases/next.md");
    assert_says_default_and_settable(&notes, "docs/releases/next.md", false);
    assert_associated_data_removed(&notes, "docs/releases/next.md");
    let readme = read_repository_file("deploy/README.md");
    assert_says_default_and_settable(&readme, "deploy/README.md", false);
    assert_associated_data_removed(&readme, "deploy/README.md");
}
