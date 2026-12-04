//! Signing the tool in and out, and asking who it is (CONTRACT.md, "The
//! tool: Signing in", "Every command"; ticket "The tool signs in, and lists
//! Resources and Applications": after signing in "who am I" shows the User
//! and their Groups, signing out removes the credential, and an expired or
//! missing credential says to sign in, with its own exit code).

use std::collections::BTreeSet;
use std::thread;
use std::time::Duration;

use blackbox::api::parse_rfc3339;
use blackbox::clock::unix_seconds;
use blackbox::http::keys_of;
use blackbox::people::{administrator, alice, bob, groups_of, solo};
use blackbox::records::event;
use blackbox::scenario::{ADMINISTRATORS, Scenario};
use blackbox::tool::{Machine, NotAnInstallation, Pretender, bearer, closed_address, sign_in_args};
use blackbox::{DOMAIN, Vm, VmOptions, wait};
use serde_json::Value;

const THIRTY_DAYS: i64 = 30 * 24 * 60 * 60;

/// The longest the tool may take to find that nothing listens at a
/// loopback address: far less than its 5 s wait to connect.
const QUICK: Duration = Duration::from_secs(10);

const SIGNED_IN_COMMANDS: [&str; 3] = ["whoami", "resources", "applications"];

fn vm_with(options: VmOptions) -> Vm {
    Vm::start(
        &options
            .stand_in_sign_in()
            .administrators_group(ADMINISTRATORS),
    )
}

fn groups_set(value: &Value) -> BTreeSet<String> {
    value
        .as_array()
        .unwrap_or_else(|| panic!("expected an array of Groups, got {value}"))
        .iter()
        .map(|g| g.as_str().unwrap_or_default().to_owned())
        .collect()
}

fn assert_expires_in(value: &Value, seconds: i64, slack: i64) {
    let at = value
        .as_str()
        .and_then(parse_rfc3339)
        .unwrap_or_else(|| panic!("expected `expires_at` as an RFC 3339 time, got {value}"));
    assert!(
        (at - (unix_seconds() + seconds)).abs() <= slack,
        "expected `expires_at` {seconds} s from now (within {slack} s), got {value}"
    );
}

/// The `sign-in` arguments as `&str`, with `--json` when asked.
fn args(owned: &[String], json: bool) -> Vec<&str> {
    let mut args: Vec<&str> = owned.iter().map(String::as_str).collect();
    if json {
        args.push("--json");
    }
    args
}

/// Fails unless `message` gives the whole `vibe sign-in` command with this
/// installation.
fn assert_says_sign_in_again_to(message: &str, vm_address: &str) {
    for part in ["vibe sign-in", "--domain", DOMAIN, "--connect", vm_address] {
        assert!(
            message.contains(part),
            "expected the message to give the whole `vibe sign-in` command with the installation it was signed in to ({part:?} missing), got {message:?}"
        );
    }
}

#[test]
fn signing_in_prints_the_user_their_groups_and_the_installation() {
    let vm = vm_with(VmOptions::new());
    let machine = Machine::new();
    let printed = machine.sign_in(&vm, &alice().in_groups(&["readers", "staff"]));
    assert_eq!(
        keys_of(&printed),
        [
            "domain",
            "expires_at",
            "groups",
            "platform_administrator",
            "user"
        ],
        "expected {{ user, groups, platform_administrator, domain, expires_at }}, got {printed}"
    );
    assert_eq!(printed["user"], "alice");
    assert_eq!(
        groups_set(&printed["groups"]),
        groups_of(&alice().in_groups(&["readers", "staff"]))
    );
    assert_eq!(printed["platform_administrator"], false);
    assert_eq!(printed["domain"], DOMAIN);
    assert_expires_in(&printed["expires_at"], THIRTY_DAYS, 300);

    let who = machine.run(&["whoami", "--json"]).ok_json();
    assert_eq!(
        keys_of(&who),
        [
            "directory_groups",
            "domain",
            "groups",
            "groups_read",
            "platform_administrator",
            "platform_groups",
            "user"
        ],
        "expected {{ user, groups, groups_read, platform_groups, directory_groups, platform_administrator, domain }} (CONTRACT.md, \"The administrators' list, and Group information that is missing\" and \"Groups of the platform: What a User is told\"), got {who}"
    );
    assert_eq!(who["user"], "alice");
    assert_eq!(
        groups_set(&who["groups"]),
        groups_of(&alice().in_groups(&["readers", "staff"]))
    );
    assert_eq!(who["platform_administrator"], false);
    assert_eq!(who["domain"], DOMAIN);

    // In words.
    let other = Machine::new();
    let owned = sign_in_args(vm.address(), &alice().in_groups(&["readers", "staff"]));
    let words = other.run(&args(&owned, false)).ok_text();
    let who = other.run(&["whoami"]).ok_text();
    for text in [&words, &who] {
        for fact in ["alice", "readers", "staff", DOMAIN] {
            assert!(
                text.contains(fact),
                "expected {fact:?} in the words, got\n{text}"
            );
        }
    }
}

#[test]
fn a_platform_administrator_is_said_to_be_one() {
    let vm = vm_with(VmOptions::new());
    let machine = Machine::new();
    let printed = machine.sign_in(&vm, &administrator());
    assert_eq!(printed["platform_administrator"], true, "{printed}");
    let who = machine.run(&["whoami", "--json"]).ok_json();
    assert_eq!(who["platform_administrator"], true, "{who}");
    assert_eq!(who["user"], administrator().id.as_str());
}

#[test]
fn a_user_with_no_groups_signs_in() {
    let vm = vm_with(VmOptions::new());
    let machine = Machine::new();
    let printed = machine.sign_in(&vm, &solo());
    assert_eq!(printed["groups"], serde_json::json!([]), "{printed}");
    let who = machine.run(&["whoami", "--json"]).ok_json();
    assert_eq!(who["user"], "solo");
    assert_eq!(who["groups"], serde_json::json!([]));
}

#[test]
fn whoami_asks_the_installation() {
    let vm = vm_with(VmOptions::new());
    let machine = Machine::new();
    machine.sign_in(&vm, &alice().in_groups(&["readers", "staff"]));
    let before = vm
        .records()
        .iter()
        .filter(|r| event(r) == "request" && r["user"] == "alice")
        .count();
    machine.run(&["whoami", "--json"]).ok_json();
    let count = || {
        vm.records()
            .iter()
            .filter(|r| event(r) == "request" && r["user"] == "alice")
            .count()
    };
    wait::eventually_every(Duration::from_secs(5), Duration::from_millis(50), || {
        count() > before
    });
    assert!(
        count() > before,
        "expected `vibe whoami` to ask the installation: no new `request` record of alice's"
    );
}

#[test]
fn signing_in_again_replaces_the_credential_and_ends_the_earlier_one() {
    let vm = vm_with(VmOptions::new());
    let machine = Machine::new();
    machine.sign_in(&vm, &alice().in_groups(&["readers", "staff"]));
    let first = machine.kept_credential(&vm);
    machine.sign_in(&vm, &bob().in_groups(&["bob-team"]));
    let second = machine.kept_credential(&vm);
    assert_ne!(first, second, "expected a new credential");
    let answer = bearer(&vm, "/v1/me", &first).send();
    assert_eq!(
        answer.status, 401,
        "expected the earlier credential ended at the installation, got status {}",
        answer.status
    );
    assert!(
        machine.files_holding(&first).is_empty(),
        "expected the earlier credential gone from the machine"
    );
    let who = machine.run(&["whoami", "--json"]).ok_json();
    assert_eq!(who["user"], "bob");
    assert_eq!(
        groups_set(&who["groups"]),
        groups_of(&bob().in_groups(&["bob-team"]))
    );
}

#[test]
fn signing_out_ends_the_credential_and_removes_it() {
    let vm = vm_with(VmOptions::new());
    for json in [true, false] {
        let machine = Machine::new();
        machine.sign_in(&vm, &alice().in_groups(&["readers", "staff"]));
        let credential = machine.kept_credential(&vm);
        let run = machine.run(&args(&["sign-out".to_owned()], json));
        if json {
            let out = run.ok_json();
            assert_eq!(out["signed_out"], true, "{out}");
            assert_eq!(out["ended_at_installation"], true, "{out}");
        } else {
            run.ok_text();
        }
        let answer = bearer(&vm, "/v1/me", &credential).send();
        assert_eq!(
            answer.status, 401,
            "expected the credential ended at the installation"
        );
        assert!(
            machine.files_holding(&credential).is_empty(),
            "expected the credential removed from the machine"
        );
        machine
            .run(&["whoami", "--json"])
            .json_error(4, "not-signed-in");
        // And again: nothing to sign out of.
        let again = machine.run(&["sign-out", "--json"]).ok_json();
        assert_eq!(again["signed_out"], false, "{again}");
    }
}

#[test]
fn signing_out_with_nothing_to_sign_out_of() {
    let machine = Machine::new();
    let out = machine.run(&["sign-out", "--json"]).ok_json();
    assert_eq!(out["signed_out"], false, "{out}");
    machine.run(&["sign-out"]).expect_code(0);
}

#[test]
fn signing_out_when_the_installation_cannot_be_reached_removes_the_credential_all_the_same() {
    let vm = vm_with(VmOptions::new());
    let machine = Machine::new();
    machine.sign_in(&vm, &alice().in_groups(&["readers", "staff"]));
    let credential = machine.kept_credential(&vm);
    drop(vm);
    let run = machine.run(&["sign-out", "--json"]);
    let out = run.ok_json();
    assert_eq!(out["signed_out"], true, "{out}");
    assert_eq!(out["ended_at_installation"], false, "{out}");
    assert!(
        run.elapsed < QUICK,
        "expected sign-out to give up on an installation that refuses the connection at once, it took {:?}",
        run.elapsed
    );
    assert!(
        machine.files_holding(&credential).is_empty(),
        "expected the credential removed from the machine"
    );
    machine
        .run(&["whoami", "--json"])
        .json_error(4, "not-signed-in");
}

#[test]
fn an_installation_without_the_stand_in_refuses_the_sign_in() {
    let vm = Vm::start(&VmOptions::new());
    let machine = Machine::new();
    let owned = sign_in_args(vm.address(), &alice().in_groups(&["readers", "staff"]));
    machine
        .run(&args(&owned, true))
        .json_error(3, "sign-in-refused");
    machine.run(&args(&owned, false)).text_error(3);
    assert!(
        machine.all_files().is_empty(),
        "expected nothing kept, found {:?}",
        machine.all_files()
    );
    machine
        .run(&["whoami", "--json"])
        .json_error(4, "not-signed-in");
}

#[test]
fn a_missing_credential_says_to_sign_in() {
    let machine = Machine::new();
    for command in SIGNED_IN_COMMANDS {
        let message = machine
            .run(&[command, "--json"])
            .json_error(4, "not-signed-in");
        assert!(
            message.contains("vibe sign-in"),
            "expected the message to say to run `vibe sign-in`, got {message:?}"
        );
        let words = machine.run(&[command]).text_error(4);
        assert!(words.contains("vibe sign-in"), "{words:?}");
    }
}

#[test]
fn an_expired_credential_says_to_sign_in_again_to_the_same_installation() {
    let s = Scenario::start_with(&VmOptions::new().tool_credential_lifetime(2));
    let machine = Machine::new();
    let printed = machine.sign_in(&s.vm, &alice().in_groups(&["readers", "staff"]));
    assert_expires_in(&printed["expires_at"], 2, 60);
    machine.run(&["whoami", "--json"]).ok_json();
    thread::sleep(Duration::from_millis(3500));
    let address = s.vm.address().to_string();
    for command in SIGNED_IN_COMMANDS {
        let message = machine
            .run(&[command, "--json"])
            .json_error(4, "sign-in-expired");
        assert_says_sign_in_again_to(&message, &address);
        let words = machine.run(&[command]).text_error(4);
        assert_says_sign_in_again_to(&words, &address);
    }
    // Signing out of an expired credential: it has ended at the
    // installation already.
    let out = machine.run(&["sign-out", "--json"]).ok_json();
    assert_eq!(out["signed_out"], true, "{out}");
    assert_eq!(
        out["ended_at_installation"], true,
        "expected an expired credential to count as ended at the installation, got {out}"
    );
    // Signing in again mends it.
    machine.sign_in(&s.vm, &alice().in_groups(&["readers", "staff"]));
    machine.run(&["whoami", "--json"]).ok_json();
}

#[test]
fn a_credential_signed_out_elsewhere_is_expired_to_the_tool() {
    let vm = vm_with(VmOptions::new());
    let machine = Machine::new();
    machine.sign_in(&vm, &alice().in_groups(&["readers", "staff"]));
    let credential = machine.kept_credential(&vm);
    bearer(&vm, "/v1/tool-credentials/current", &credential)
        .method("DELETE")
        .send()
        .expect_status(204);
    let address = vm.address().to_string();
    for command in SIGNED_IN_COMMANDS {
        let message = machine
            .run(&[command, "--json"])
            .json_error(4, "sign-in-expired");
        assert_says_sign_in_again_to(&message, &address);
    }
    let out = machine.run(&["sign-out", "--json"]).ok_json();
    assert_eq!(out["signed_out"], true, "{out}");
    assert_eq!(
        out["ended_at_installation"], true,
        "expected a credential the installation says has ended already to count as ended there, got {out}"
    );
    machine
        .run(&["whoami", "--json"])
        .json_error(4, "not-signed-in");
}

#[test]
fn an_installation_that_is_not_there_is_unreachable() {
    let machine = Machine::new();
    let nowhere = closed_address();
    let owned = sign_in_args(nowhere, &alice().in_groups(&["readers", "staff"]));
    let run = machine.run(&args(&owned, true));
    run.json_error(1, "unreachable");
    assert!(run.elapsed < QUICK, "took {:?}", run.elapsed);
    machine.run(&args(&owned, false)).text_error(1);
    assert!(
        machine.all_files().is_empty(),
        "expected nothing kept, found {:?}",
        machine.all_files()
    );

    let vm = vm_with(VmOptions::new());
    machine.sign_in(&vm, &alice().in_groups(&["readers", "staff"]));
    drop(vm);
    for command in SIGNED_IN_COMMANDS {
        let run = machine.run(&[command, "--json"]);
        run.json_error(1, "unreachable");
        assert!(run.elapsed < QUICK, "took {:?}", run.elapsed);
        machine.run(&[command]).text_error(1);
    }
}

#[test]
fn something_that_is_not_an_installation_is_an_unexpected_answer() {
    let other = NotAnInstallation::start();
    let machine = Machine::new();
    let owned = sign_in_args(other.address(), &alice().in_groups(&["readers", "staff"]));
    machine
        .run(&args(&owned, true))
        .json_error(1, "unexpected-answer");
    machine.run(&args(&owned, false)).text_error(1);
    assert!(
        machine.all_files().is_empty(),
        "expected nothing kept, found {:?}",
        machine.all_files()
    );
}

#[test]
fn an_installation_that_accepts_the_connection_and_never_answers_is_unreachable_after_30_s() {
    let silent = NotAnInstallation::pretending(Pretender::Silent);
    let machine = Machine::new();
    let owned = sign_in_args(silent.address(), &alice().in_groups(&["readers", "staff"]));
    let run = machine.run(&args(&owned, true));
    run.json_error(1, "unreachable");
    assert!(
        run.elapsed >= Duration::from_secs(28) && run.elapsed < Duration::from_secs(40),
        "expected the tool to wait about 30 s for an answer, then give up; it took {:?}",
        run.elapsed
    );
    assert!(
        machine.all_files().is_empty(),
        "expected nothing kept, found {:?}",
        machine.all_files()
    );
}

#[test]
fn an_answer_larger_than_8_mib_is_an_unexpected_answer() {
    let huge = NotAnInstallation::pretending(Pretender::Huge);
    let machine = Machine::new();
    let owned = sign_in_args(huge.address(), &alice().in_groups(&["readers", "staff"]));
    machine
        .run(&args(&owned, true))
        .json_error(1, "unexpected-answer");
    machine.run(&args(&owned, false)).text_error(1);
    assert!(
        machine.all_files().is_empty(),
        "expected nothing kept, found {:?}",
        machine.all_files()
    );
}
