//! The tool's commands of the administrators' list (CONTRACT.md, "The
//! administrators' list, and Group information that is missing: The
//! tool" and "Connecting OIDC names the first"): `vibe admin
//! administrators`, `add` and `remove`, with `--json` and in words; what
//! the tool refuses before it asks (exit code `2`); the API's refusals and
//! their exit codes; and `vibe admin connect-oidc` with the three
//! `--administrator-*` options, without any of them on an empty list
//! (`no-administrator`, exit code `3`), and with `--administrators-group`,
//! which it does not have any more (exit code `2`).
//!
//! Red now: the tool has no `vibe admin administrators`, and `connect-oidc`
//! has no `--administrator-*` options.

use blackbox::admin::{self, json_run, request_records, words_run};
use blackbox::administrators::{
    Entry, MAX_ENTRIES, change_body, change_ok, keys, list_of, options_of,
};
use blackbox::connection::{Connection, connect_args, connect_with_setup, hide, setup_credential};
use blackbox::oidc::{Person, Provider};
use blackbox::people::{administrator, bob, eve};
use blackbox::project::help_commands;
use blackbox::sessions::{ADA, Installation, ada, ada_administrator, oidc_options};
use blackbox::sharing::expected;
use blackbox::tool::{Machine, assert_wrong_command_line, refs, signed_in_as};
use serde_json::json;

const PENDING: &str = "later@example.test";

/// `vibe admin administrators <sub> <the entries' options> [--json]`.
fn command(sub: Option<&str>, entries: &[Entry]) -> Vec<String> {
    let mut args = vec!["administrators".to_owned()];
    args.extend(sub.map(str::to_owned));
    args.extend(options_of(entries));
    args
}

#[test]
fn vibe_admin_help_names_administrators_and_its_help_names_add_and_remove() {
    // Red now: no such command.
    let help = Machine::new().run(&["admin", "--help"]);
    help.expect_code(0);
    assert!(
        help_commands(&help.stdout)
            .iter()
            .any(|c| c == "administrators"),
        "{}",
        help.describe()
    );
    let help = Machine::new().run(&["admin", "administrators", "--help"]);
    help.expect_code(0);
    let listed = help_commands(&help.stdout);
    for sub in ["add", "remove"] {
        assert!(
            listed.iter().any(|c| c == sub),
            "expected `{sub}` among {listed:?}\n{}",
            help.describe()
        );
    }
}

#[test]
fn each_needs_a_sign_in() {
    // Red now: no such command (exit code 2, not 4).
    let machine = Machine::new();
    for args in [
        command(None, &[]),
        command(Some("add"), &[Entry::user("bob")]),
        command(Some("remove"), &[Entry::user("bob")]),
    ] {
        json_run(&machine, &refs(&args)).json_error(4, "not-signed-in");
    }
}

#[test]
fn the_list_with_json_is_what_the_api_answers() {
    // Red now: no such command.
    let vm = admin::start();
    change_ok(
        &vm,
        &administrator(),
        &change_body(
            &[
                Entry::user("bob"),
                Entry::group("ops"),
                Entry::email(PENDING),
            ],
            &[],
        ),
    );
    let machine = signed_in_as(&vm, &administrator());
    let printed = json_run(&machine, &["administrators"]).ok_json();
    assert_eq!(
        printed,
        json!({ "administrators": list_of(&vm, &administrator()) })
    );
}

#[test]
fn add_and_remove_with_json_print_what_the_api_answers() {
    // Red now: no such command.
    let vm = admin::start();
    let machine = signed_in_as(&vm, &administrator());
    let added = json_run(
        &machine,
        &refs(&command(
            Some("add"),
            &[
                Entry::user("bob"),
                Entry::group("ops"),
                Entry::email(PENDING),
            ],
        )),
    )
    .ok_json();
    assert_eq!(
        keys(&added["added"]),
        expected(&["user:bob", "group:ops", &format!("email:{PENDING}")]),
        "{added}"
    );
    assert_eq!(keys(&added["removed"]), Vec::<String>::new());
    assert_eq!(added["administrators"], list_of(&vm, &administrator()));
    let removed = json_run(
        &machine,
        &refs(&command(Some("remove"), &[Entry::user("bob")])),
    )
    .ok_json();
    assert_eq!(keys(&removed["removed"]), expected(&["user:bob"]));
    assert_eq!(keys(&removed["added"]), Vec::<String>::new());
    assert_eq!(
        keys(&removed["administrators"]),
        expected(&["group:ops", &format!("email:{PENDING}")])
    );
}

#[test]
fn in_words_each_entry_is_on_a_line_and_a_pending_address_has_not_signed_in_yet() {
    // Red now: no such command.
    let vm = admin::start();
    let machine = signed_in_as(&vm, &administrator());
    let added = words_run(
        &machine,
        &refs(&command(
            Some("add"),
            &[
                Entry::user("bob"),
                Entry::group("ops"),
                Entry::email(PENDING),
            ],
        )),
    )
    .ok_text();
    for named in ["bob", "ops", PENDING] {
        assert!(
            added.contains(named),
            "what was added names {named}: {added}"
        );
    }
    let words = words_run(&machine, &["administrators"]).ok_text();
    for named in ["bob", "ops"] {
        assert!(
            words.lines().any(|l| l.contains(named)),
            "a line for {named}: {words}"
        );
    }
    let pending = words
        .lines()
        .find(|l| l.contains(PENDING))
        .unwrap_or_else(|| panic!("a line for {PENDING}: {words}"));
    assert!(
        pending.contains("has not signed in yet"),
        "the pending address's line says it has not signed in yet: {pending:?}"
    );
    assert!(
        words.contains(&administrator().id),
        "who added them: {words}"
    );
    // Removed in words names what was removed.
    let removed = words_run(
        &machine,
        &refs(&command(Some("remove"), &[Entry::group("ops")])),
    )
    .ok_text();
    assert!(removed.contains("ops"), "{removed}");
    // Nothing changed is said too: something is printed, exit code 0.
    words_run(
        &machine,
        &refs(&command(Some("remove"), &[Entry::group("ops")])),
    )
    .ok_text();
}

#[test]
fn add_or_remove_with_no_entry_is_exit_code_2_and_nothing_is_asked() {
    // Passes now; pins the promise: today the command is unknown, which is
    // exit code 2 too.
    let vm = admin::start();
    let machine = signed_in_as(&vm, &administrator());
    let asked = request_records(&vm);
    for sub in ["add", "remove"] {
        for json in [true, false] {
            let mut args = vec!["admin", "administrators", sub];
            if json {
                args.push("--json");
            }
            assert_wrong_command_line(&machine.run(&args));
        }
    }
    assert_eq!(request_records(&vm), asked, "nothing asked");
}

#[test]
fn a_value_that_could_be_no_user_id_group_or_address_is_exit_code_2_and_nothing_is_asked() {
    // Red now: GET /v1/administrators at its end is unknown (the exit codes
    // are 2 today because the command is unknown).
    let vm = admin::start();
    let machine = signed_in_as(&vm, &administrator());
    let asked = request_records(&vm);
    let long = "g".repeat(257);
    for sub in ["add", "remove"] {
        for (option, value) in [
            ("--user", ""),
            ("--user", "bo\u{7}b"),
            ("--group", ""),
            ("--group", long.as_str()),
            ("--email", "nobody.example.test"),
            ("--email", "a@b@example.test"),
            ("--email", "@example.test"),
            ("--email", "nobody@"),
        ] {
            let run = machine.run(&["admin", "administrators", sub, option, value, "--json"]);
            assert_wrong_command_line(&run);
        }
    }
    assert_eq!(request_records(&vm), asked, "nothing asked");
    assert_eq!(list_of(&vm, &administrator()), json!([]));
}

#[test]
fn the_api_s_refusals_keep_their_reasons_and_exit_codes() {
    // Red now: no such command.
    let vm = admin::start();
    let not_one = signed_in_as(&vm, &eve().in_groups(&["staff"]));
    json_run(&not_one, &["administrators"]).json_error(3, "not-an-administrator");
    json_run(
        &not_one,
        &refs(&command(Some("add"), &[Entry::user(&eve().id)])),
    )
    .json_error(3, "not-an-administrator");
    let machine = signed_in_as(&vm, &administrator());
    json_run(
        &machine,
        &refs(&command(Some("add"), &[Entry::user(&bob().id)])),
    )
    .ok_json();
    let refused = json_run(
        &machine,
        &refs(&command(Some("remove"), &[Entry::user(&bob().id)])),
    );
    refused.json_error(3, "last-administrator");
    assert_eq!(
        keys(&refused.json()["error"]["entries"]),
        expected(&["user:bob"])
    );
    let many: Vec<Entry> = (1..MAX_ENTRIES)
        .map(|i| Entry::group(&format!("g{i:03}")))
        .collect();
    change_ok(&vm, &administrator(), &change_body(&many, &[]));
    json_run(
        &machine,
        &refs(&command(Some("add"), &[Entry::group("one-more")])),
    )
    .json_error(1, "too-many");
    // In words: nothing on standard output, the reason's message on
    // standard error, the same exit code.
    words_run(&not_one, &["administrators"]).text_error(3);
}

#[test]
fn ambiguous_email_is_exit_code_3() {
    // Red now: no such command.
    let at = Installation::start_with(
        &[],
        &[
            ada_administrator(),
            Person::new("00u-same-1").email("same@example.test"),
            Person::new("00u-same-2").email("same@example.test"),
        ],
        &[],
    );
    at.tool_credential_for("00u-same-1");
    at.tool_credential_for("00u-same-2");
    let machine = Machine::new();
    at.sign_in_tool(&machine, ADA);
    let refused = json_run(
        &machine,
        &refs(&command(Some("add"), &[Entry::email("same@example.test")])),
    );
    refused.json_error(3, "ambiguous-email");
    assert_eq!(
        refused.json()["error"]["entry"],
        json!({ "email": "same@example.test" })
    );
}

#[test]
fn connect_oidc_takes_each_of_the_three_options_several_times() {
    // Red now: connect-oidc has no --administrator-* options.
    let at = Installation::unconnected(Provider::start(&[ada()]), &oidc_options());
    // On the command line in this order, the kinds mixed.
    let named = [
        Entry::user("00u-second"),
        Entry::group("sre"),
        Entry::email("two@example.test"),
        Entry::user("00u-first"),
        Entry::group("it-team"),
        Entry::email("one@example.test"),
    ];
    let printed = at.connect(&Connection::to(&at.provider).administrators(&named));
    // The addresses, then the ids, then the Groups, each in the order of
    // the command line; added in the order sent.
    assert_eq!(
        keys(&printed["administrators"]),
        expected(&[
            "email:two@example.test",
            "email:one@example.test",
            "user:00u-second",
            "user:00u-first",
            "group:sre",
            "group:it-team",
        ]),
        "{printed}"
    );
    assert!(
        printed.get("administrators_group").is_none(),
        "no administrators_group: {printed}"
    );
}

#[test]
fn connect_oidc_without_an_administrator_on_an_empty_list_is_no_administrator_exit_code_3() {
    // Red now: --administrators-group is still required (exit code 2).
    let at = Installation::unconnected(Provider::start(&[ada()]), &oidc_options());
    let setup = setup_credential(at.vm.platform());
    let none = Connection::to(&at.provider).administrators(&[]);
    let run = connect_with_setup(&Machine::new(), &at.vm, &setup, &none, true);
    let run = hide(&run, &[setup.expose(), none.secret().expose()]);
    run.json_error(3, "no-administrator");
    assert_eq!(
        blackbox::connection::installation_of(&at.vm).json()["sign_in"],
        "none"
    );
    // The same setup credential connects once one is named.
    let named = Connection::to(&at.provider).administrators(&[Entry::user(ADA)]);
    let run = connect_with_setup(&Machine::new(), &at.vm, &setup, &named, true);
    hide(&run, &[setup.expose(), named.secret().expose()]).ok_json();
}

#[test]
fn connect_oidc_without_an_administrator_over_a_list_with_entries_is_taken() {
    // Red now: --administrators-group is still required.
    let at = Installation::start_with(&[], &[ada_administrator()], &[]);
    let printed = at.connect(&Connection::to(&at.provider).administrators(&[]));
    assert!(
        keys(&printed["administrators"])
            .contains(&format!("group:{}", blackbox::scenario::ADMINISTRATORS)),
        "the list is as it was: {printed}"
    );
}

#[test]
fn connect_oidc_has_no_administrators_group_option_any_more() {
    // Red now: it is the option the tool takes.
    let at = Installation::unconnected(Provider::start(&[ada()]), &oidc_options());
    let setup = setup_credential(at.vm.platform());
    let connection = Connection::to(&at.provider).administrators(&[]);
    let mut args = connect_args(at.vm.address(), &connection, true);
    args.extend([
        "--administrators-group".to_owned(),
        "platform-admins".to_owned(),
    ]);
    let run = Machine::new().run_with_env(
        &refs(&args),
        &[
            ("VIBE_SETUP_CREDENTIAL", setup.expose()),
            ("VIBE_OIDC_CLIENT_SECRET", connection.secret().expose()),
        ],
    );
    let run = hide(&run, &[setup.expose(), connection.secret().expose()]);
    assert_wrong_command_line(&run);
    assert_eq!(
        blackbox::connection::installation_of(&at.vm).json()["sign_in"],
        "none"
    );
}
