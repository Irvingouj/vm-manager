//! The command on the installation's host (CONTRACT.md, "The
//! administrators' list, and Group information that is missing: On the
//! installation's host"): `vibe setup administrator` adds to the list with
//! no sign-in, no setup credential and no identity provider, whether the
//! program runs or not; a running program follows within 5 seconds with no
//! restart; it never removes; `added_by` is `host`; an entry that is there
//! is not added again; its `--json`; exit code `2` with no option, `1` with
//! nothing added for `ambiguous-email` and `too-many`; `2` for a value that
//! is none of its kind, nothing added and the database not opened; `vibe
//! setup` alone is what it was.
//!
//! Red now: `vibe setup` has no `administrator`.

use std::time::Duration;

use blackbox::admin;
use blackbox::administrators::{
    BY_HOST, Entry, MAX_ENTRIES, add_on_host, change_body, change_ok, code_of, entry_named, keys,
    list_of, printed, run_on_host, shown,
};
use blackbox::connection::setup_credential;
use blackbox::http::keys_of;
use blackbox::oidc::Person;
use blackbox::people::{administrator, bob, carol};
use blackbox::sessions::{ADA, Installation, ada};
use blackbox::sharing::expected;
use blackbox::tool::bearer;
use blackbox::{Platform, Vm, wait};

/// What the contract gives a running program to follow the command, and a
/// second more for a loaded machine.
const FOLLOWED_WITHIN: Duration = Duration::from_secs(6);

/// Fails unless the run ended with `0`; what it printed.
fn added_ok(finished: &blackbox::program::Finished) -> serde_json::Value {
    assert_eq!(
        code_of(finished),
        Some(0),
        "expected `vibe setup administrator` to end with 0\n{}",
        shown(finished)
    );
    printed(finished)
}

#[test]
fn it_adds_with_no_sign_in_and_a_running_program_follows_within_5_seconds() {
    // Red now: no such command.
    let vm = admin::start();
    assert!(!blackbox::administrators::is_administrator(&vm, &bob()));
    let out = added_ok(&add_on_host(vm.platform().url(), &[Entry::user("bob")]));
    assert_eq!(keys_of(&out), ["added", "administrators"], "{out}");
    assert_eq!(keys(&out["added"]), expected(&["user:bob"]), "{out}");
    assert_eq!(out["added"][0]["added_by"], BY_HOST, "{out}");
    let followed = wait::eventually_every(FOLLOWED_WITHIN, Duration::from_millis(100), || {
        vm.api_as(&bob()).me().json()["platform_administrator"] == true
    });
    assert!(
        followed,
        "expected bob to be a Platform administrator of the running program within {FOLLOWED_WITHIN:?}, with no restart"
    );
    assert_eq!(
        keys(&list_of(&vm, &bob())),
        expected(&["user:bob"]),
        "the list as the API answers it"
    );
}

#[test]
fn it_works_with_the_program_not_running_and_on_a_fresh_platform_database() {
    // Red now: no such command.
    let platform = Platform::fresh();
    let out = added_ok(&add_on_host(platform.url(), &[Entry::group("ops")]));
    assert_eq!(keys(&out["administrators"]), expected(&["group:ops"]));
    let vm = Vm::start(&admin::options().platform(&platform));
    let ops = carol().in_groups(&["ops"]);
    assert!(blackbox::administrators::is_administrator(&vm, &ops));
    let entry = entry_named(&list_of(&vm, &ops), "group:ops").clone();
    assert_eq!(entry["added_by"], BY_HOST, "{entry}");
    // Stopped, and added to again.
    let platform = vm.platform().clone();
    drop(vm);
    added_ok(&add_on_host(platform.url(), &[Entry::user("bob")]));
    let vm = Vm::start(&admin::options().platform(&platform));
    assert_eq!(
        keys(&list_of(&vm, &administrator())),
        expected(&["group:ops", "user:bob"])
    );
}

#[test]
fn it_never_removes_and_an_entry_that_is_there_is_not_added_again() {
    // Red now: no such command.
    let vm = admin::start();
    change_ok(
        &vm,
        &administrator(),
        &change_body(&[Entry::group("ops"), Entry::user("carol")], &[]),
    );
    let before = list_of(&vm, &administrator());
    let out = added_ok(&add_on_host(
        vm.platform().url(),
        &[Entry::user("carol"), Entry::user("bob")],
    ));
    assert_eq!(
        keys(&out["added"]),
        expected(&["user:bob"]),
        "carol was there: {out}"
    );
    assert_eq!(
        keys(&out["administrators"]),
        expected(&["group:ops", "user:carol", "user:bob"]),
        "nothing removed: {out}"
    );
    assert_eq!(
        entry_named(&out["administrators"], "user:carol"),
        entry_named(&before, "user:carol"),
        "carol's entry as it was"
    );
    let again = added_ok(&add_on_host(vm.platform().url(), &[Entry::user("bob")]));
    assert_eq!(keys(&again["added"]), Vec::<String>::new(), "{again}");
}

#[test]
fn with_no_option_it_is_exit_code_2_and_without_the_database_it_names_vibe_database_url() {
    // Red now: no such command (exit code 2 here for that reason; the
    // second half is red).
    let platform = Platform::fresh();
    for args in [&[][..], &["--json"][..]] {
        let finished = run_on_host(Some(platform.url()), args);
        assert_eq!(code_of(&finished), Some(2), "{}", shown(&finished));
    }
    let finished = run_on_host(None, &["--user", "bob"]);
    assert_eq!(code_of(&finished), Some(1), "{}", shown(&finished));
    assert!(
        finished.stderr.contains("VIBE_DATABASE_URL"),
        "{}",
        shown(&finished)
    );
}

#[test]
fn a_value_that_is_none_of_its_kind_is_exit_code_2_and_nothing_is_added() {
    // Red now: no such command (exit code 2 here for that reason; the list
    // and the database not opened are what stays to hold).
    let vm = admin::start();
    change_ok(
        &vm,
        &administrator(),
        &change_body(&[Entry::group("ops")], &[]),
    );
    let before = list_of(&vm, &administrator());
    let long = "u".repeat(257);
    let cases: [(&str, &str); 7] = [
        ("--user", ""),
        ("--group", ""),
        ("--user", &long),
        ("--group", "ops\u{1}x"),
        ("--email", ""),
        ("--email", "no-at.example.test"),
        ("--email", "two@at@example.test"),
    ];
    for (option, value) in cases {
        let finished = run_on_host(Some(vm.platform().url()), &[option, value, "--json"]);
        assert_eq!(
            code_of(&finished),
            Some(2),
            "{option} {:?}\n{}",
            value.get(..40).unwrap_or(value),
            shown(&finished)
        );
        // Beside a database nobody listens for: still `2`, as it is not
        // opened.
        let nowhere = run_on_host(
            Some("postgres://nobody@127.0.0.1:1/nothing"),
            &[option, value],
        );
        assert_eq!(code_of(&nowhere), Some(2), "{option}\n{}", shown(&nowhere));
    }
    assert_eq!(list_of(&vm, &administrator()), before, "nothing added");
}

#[test]
fn vibe_setup_with_no_more_words_still_prints_a_setup_credential() {
    // Passes now; pins the promise.
    let platform = Platform::fresh();
    setup_credential(&platform);
}

#[test]
fn too_many_is_exit_code_1_and_nothing_is_added() {
    // Red now: no such command.
    let vm = admin::start();
    let many: Vec<Entry> = (0..MAX_ENTRIES)
        .map(|i| Entry::group(&format!("g{i:03}")))
        .collect();
    change_ok(&vm, &administrator(), &change_body(&many, &[]));
    let before = list_of(&vm, &administrator());
    let finished = add_on_host(vm.platform().url(), &[Entry::user("bob")]);
    assert_eq!(code_of(&finished), Some(1), "{}", shown(&finished));
    assert_eq!(printed(&finished)["error"]["reason"], "too-many");
    assert_eq!(list_of(&vm, &administrator()), before, "nothing added");
}

#[test]
fn with_oidc_a_known_address_is_the_person_an_unknown_one_pending_and_two_people_ambiguous() {
    // Red now: no such command.
    let at = Installation::start_with(
        &[],
        &[
            ada(),
            Person::new("00u-host-1").email("shared@example.test"),
            Person::new("00u-host-2").email("shared@example.test"),
        ],
        &[],
    );
    let ada_credential = at.tool_credential_for(ADA);
    at.tool_credential_for("00u-host-1");
    at.tool_credential_for("00u-host-2");
    let url = at.vm.platform().url().to_owned();
    let refused = add_on_host(
        &url,
        &[
            Entry::user("someone-new"),
            Entry::email("shared@example.test"),
        ],
    );
    assert_eq!(code_of(&refused), Some(1), "{}", shown(&refused));
    assert_eq!(printed(&refused)["error"]["reason"], "ambiguous-email");
    let out = added_ok(&add_on_host(
        &url,
        &[
            Entry::email("ada@example.test"),
            Entry::email("not.yet@example.test"),
        ],
    ));
    assert_eq!(
        keys(&out["added"]),
        expected(&[&format!("user:{ADA}"), "email:not.yet@example.test"]),
        "{out}"
    );
    assert!(
        !keys(&out["administrators"]).contains(&"user:someone-new".to_owned()),
        "the refused run added nothing: {out}"
    );
    let followed = wait::eventually_every(FOLLOWED_WITHIN, Duration::from_millis(100), || {
        bearer(&at.vm, "/v1/me", &ada_credential).send().json()["platform_administrator"] == true
    });
    assert!(followed, "Ada is an administrator of the running program");
}

#[test]
fn an_address_whose_person_s_provider_did_not_check_it_is_added_pending_not_as_theirs() {
    // Red now: no such command.
    let at = Installation::start_with(
        &[],
        &[
            ada(),
            Person::new("00u-host-unchecked")
                .email("unchecked@example.test")
                .email_verified(false),
        ],
        &[],
    );
    at.tool_credential_for("00u-host-unchecked");
    let out = added_ok(&add_on_host(
        at.vm.platform().url(),
        &[Entry::email("unchecked@example.test")],
    ));
    assert_eq!(
        keys(&out["added"]),
        expected(&["email:unchecked@example.test"]),
        "pending, as nobody's: {out}"
    );
    assert_eq!(
        entry_named(&out["added"], "email:unchecked@example.test")["pending"],
        true,
        "{out}"
    );
    assert!(
        !keys(&out["administrators"]).contains(&"user:00u-host-unchecked".to_owned()),
        "not the person: {out}"
    );
}
