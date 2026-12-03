//! Grants to any holder from the tool (CONTRACT.md, "A Grant is given to a
//! person, a Group or everyone: The tool"), with the stand-in: `vibe admin
//! grant|revoke|grants` with `--user`, `--email`, `--everyone` (and
//! `--group` as before): `--json` prints the API's answer; in words, a
//! pending address is said as such and `grants` marks each holder with its
//! kind; none or two of the four is exit code `2`; `--everyone --access
//! write` asks a person: with standard input not a terminal it asks nothing
//! (exit `3`, `confirmation-needed`, the page's address printed, nothing
//! changed), at a terminal the Resource's name typed makes it (exit `0`)
//! and another text or the input's end makes nothing (exit `3`); `--yes`
//! and `--confirm` are no options (exit `2`).
//!
//! Red now: the tool has no `--user`, `--email` or `--everyone`.

use blackbox::admin::{json_run, words_run};
use blackbox::holders::{Holder, grants_on, set_ok};
use blackbox::scenario::{RESOURCE, Scenario};
use blackbox::terminal::Typed;
use blackbox::tool::{Machine, administrator_beside_resource, assert_wrong_command_line};
use serde_json::Value;

fn world() -> (Scenario, Machine) {
    administrator_beside_resource()
}

/// The options that say who: `--group sre`, `--user bob`, `--email
/// ana@example.test` or `--everyone`.
fn who(holder: &Holder) -> Vec<String> {
    match holder {
        Holder::Everyone => vec!["--everyone".to_owned()],
        other => vec![format!("--{}", other.kind()), other.who().to_owned()],
    }
}

fn run_json(machine: &Machine, args: &[String]) -> blackbox::tool::Run {
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    json_run(machine, &refs)
}

fn grant_args(holder: &Holder, access: &str) -> Vec<String> {
    let mut args = vec!["grant".to_owned(), RESOURCE.to_owned()];
    args.extend(who(holder));
    args.extend(["--access".to_owned(), access.to_owned()]);
    args
}

#[test]
fn grant_revoke_and_grants_with_json_print_what_the_api_answers_for_each_holder() {
    let (s, machine) = world();
    for holder in [
        Holder::user("bob"),
        Holder::email("ana@example.test"),
        Holder::Everyone,
        Holder::group("sre"),
    ] {
        let printed = run_json(&machine, &grant_args(&holder, "read")).ok_json();
        assert_eq!(
            blackbox::holders::holder_key(&printed).as_deref(),
            Some(holder.key().as_str()),
            "{printed}"
        );
        assert_eq!(printed["access"], "read", "{printed}");
        let mut args = vec!["grants".to_owned()];
        args.extend(who(&holder));
        let of = run_json(&machine, &args).ok_json();
        assert_eq!(
            of["grants"].as_array().map(Vec::len),
            Some(1),
            "the Grants of {holder:?}: {of}"
        );
    }
    assert_eq!(grants_on(&s.admin(), RESOURCE).len(), 4);
    for holder in [
        Holder::user("bob"),
        Holder::email("ana@example.test"),
        Holder::Everyone,
    ] {
        let mut args = vec!["revoke".to_owned(), RESOURCE.to_owned()];
        args.extend(who(&holder));
        let printed = run_json(&machine, &args).ok_json();
        assert_eq!(printed["changed"], true, "{printed}");
        assert_eq!(printed["was"], "read", "{printed}");
    }
    assert_eq!(
        grants_on(&s.admin(), RESOURCE),
        [("group:sre".to_owned(), "read".to_owned())]
    );
}

#[test]
fn in_words_a_pending_address_is_said_and_grants_marks_each_holder() {
    let (s, machine) = world();
    let pending = words_run(
        &machine,
        &[
            "grant",
            RESOURCE,
            "--email",
            "ana@example.test",
            "--access",
            "read",
        ],
    )
    .ok_text();
    assert!(
        pending.contains("ana@example.test"),
        "the address, and that the person holds it from their first sign-in: {pending}"
    );
    let everyone = words_run(
        &machine,
        &["grant", RESOURCE, "--everyone", "--access", "read"],
    )
    .ok_text();
    assert!(!everyone.trim().is_empty(), "{everyone}");
    set_ok(&s.admin(), RESOURCE, &Holder::group("sre"), "read");
    set_ok(&s.admin(), RESOURCE, &Holder::user("bob"), "write");
    let listed = words_run(&machine, &["grants", "--resource", RESOURCE]).ok_text();
    for line in [
        "group sre (directory)",
        "user bob",
        "pending ana@example.test",
        "everyone",
    ] {
        assert!(listed.contains(line), "a line with {line:?}: {listed}");
    }
}

#[test]
fn none_or_two_of_the_four_or_a_value_none_of_its_kind_could_be_is_exit_code_2() {
    let (s, machine) = world();
    for args in [
        vec!["grant", RESOURCE, "--access", "read"],
        vec![
            "grant", RESOURCE, "--user", "bob", "--group", "sre", "--access", "read",
        ],
        vec![
            "grant",
            RESOURCE,
            "--everyone",
            "--email",
            "a@example.test",
            "--access",
            "read",
        ],
        vec!["grant", RESOURCE, "--email", "no-at", "--access", "read"],
        vec!["grant", RESOURCE, "--user", "", "--access", "read"],
        vec!["revoke", RESOURCE],
        vec!["revoke", RESOURCE, "--user", "bob", "--everyone"],
        vec!["grants"],
        vec!["grants", "--resource", RESOURCE, "--user", "bob"],
        vec!["grants", "--email", "a@b@example.test"],
    ] {
        let mut all = vec!["admin"];
        all.extend(args.iter().copied());
        assert_wrong_command_line(&machine.run(&all));
    }
    assert!(grants_on(&s.admin(), RESOURCE).is_empty(), "nothing asked");
}

#[test]
fn write_to_everyone_without_a_terminal_asks_nothing_and_is_exit_code_3() {
    let (s, machine) = world();
    let run = run_json(&machine, &grant_args(&Holder::Everyone, "write"));
    let message = run.json_error(3, "confirmation-needed");
    let printed = run.json();
    let page = printed["error"]["page"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    assert!(
        page.ends_with(&format!("/admin/resources/{RESOURCE}/everyone-write")),
        "the page's address: {printed}"
    );
    assert!(!message.is_empty());
    let words = words_run(
        &machine,
        &["grant", RESOURCE, "--everyone", "--access", "write"],
    );
    words.expect_code(3);
    assert!(
        words.stderr.contains(&page),
        "in words, the page's address it prints\n{}",
        words.describe()
    );
    assert!(
        grants_on(&s.admin(), RESOURCE).is_empty(),
        "nothing changed"
    );
}

#[test]
fn no_option_supplies_the_name() {
    let (s, machine) = world();
    for extra in [&["--yes"][..], &["--confirm", RESOURCE], &["-y"]] {
        let mut all = vec![
            "admin",
            "grant",
            RESOURCE,
            "--everyone",
            "--access",
            "write",
        ];
        all.extend_from_slice(extra);
        assert_wrong_command_line(&machine.run(&all));
    }
    assert!(
        grants_on(&s.admin(), RESOURCE).is_empty(),
        "nothing changed"
    );
}

#[test]
fn at_a_terminal_typing_the_name_makes_it() {
    let (s, machine) = world();
    let run = machine.run_on_terminal(
        &[
            "admin",
            "grant",
            RESOURCE,
            "--everyone",
            "--access",
            "write",
            "--json",
        ],
        &Typed::Line(RESOURCE.to_owned()),
    );
    run.expect_code(0);
    assert!(
        run.stderr.contains(RESOURCE),
        "the terminal shows what it means and asks for the name\n{}",
        run.describe()
    );
    let printed: Value = run.json();
    assert_eq!(printed["everyone"], true, "{printed}");
    assert_eq!(printed["access"], "write", "{printed}");
    assert_eq!(
        grants_on(&s.admin(), RESOURCE),
        [("everyone".to_owned(), "write".to_owned())]
    );
}

#[test]
fn at_a_terminal_another_text_or_the_input_s_end_makes_nothing() {
    let (s, machine) = world();
    for typed in [
        Typed::Line(String::new()),
        Typed::Line("yes".to_owned()),
        Typed::Line(format!("{RESOURCE} ")),
        Typed::Line(RESOURCE.to_uppercase()),
        Typed::End,
    ] {
        let run = machine.run_on_terminal(
            &[
                "admin",
                "grant",
                RESOURCE,
                "--everyone",
                "--access",
                "write",
            ],
            &typed,
        );
        assert_eq!(run.code, Some(3), "{typed:?}\n{}", run.describe());
        assert!(
            run.stderr.to_lowercase().contains("nothing"),
            "{typed:?}: the message says that nothing was changed\n{}",
            run.describe()
        );
    }
    assert!(
        grants_on(&s.admin(), RESOURCE).is_empty(),
        "nothing changed"
    );
}
