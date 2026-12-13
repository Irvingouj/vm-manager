//! The administrator's tool reads one value on a pipe, and only metadata
//! comes back. A bad input must not even reach the installation.

use blackbox::admin;
use blackbox::people::{administrator, bob, installer};
use blackbox::secrets::{APP, Dummy, NAME, collection, create};
use blackbox::terminal::Typed;
use blackbox::tool::{Machine, Run, assert_wrong_command_line, signed_in_as};
use serde_json::json;

const SET: &[&str] = &[
    "admin",
    "secret",
    "set",
    APP,
    NAME,
    "--host",
    "api.example.com",
    "--kind",
    "bearer",
    "--json",
];
const REMOVE: &[&str] = &["admin", "secret", "remove", APP, NAME, "--json"];
const LIST: &[&str] = &["secrets", APP, "--json"];

fn check_output(run: &Run, marker: &Dummy) {
    for (source, text) in run.texts() {
        marker.absent(&source, &text);
    }
}

#[test]
fn a_pipe_with_or_without_a_final_line_end_and_no_value_in_output_or_files() {
    let vm = admin::start();
    create(&vm, APP);
    let machine = signed_in_as(&vm, &administrator());
    let owner = signed_in_as(&vm, &installer());
    let metadata = json!({"name":NAME,"host":"api.example.com","kind":"bearer"});
    let key = Dummy::fresh();
    for ending in ["", "\n", "\r\n"] {
        let set = machine.run_with_stdin(SET, format!("{}{ending}", key.value()).as_bytes());
        check_output(&set, &key);
        assert_eq!(set.ok_json(), metadata);
    }
    machine
        .run_with_stdin(SET, format!("{}\r\n", "!".repeat(4096)).as_bytes())
        .expect_code(0);
    let words = machine.run_with_stdin(&SET[..SET.len() - 1], key.value().as_bytes());
    check_output(&words, &key);
    assert!(words.ok_text().contains(NAME));
    for reader in [&machine, &owner] {
        let list = reader.run(LIST);
        check_output(&list, &key);
        assert_eq!(list.ok_json(), json!({"secrets":[metadata]}));
        let words = reader.run(&["secrets", APP]);
        check_output(&words, &key);
        let text = words.ok_text();
        for field in [NAME, "api.example.com", "bearer"] {
            assert!(text.contains(field), "missing {field}");
        }
    }
    for changed in [true, false] {
        let removed = machine.run(REMOVE);
        check_output(&removed, &key);
        assert_eq!(removed.ok_json(), json!({"name":NAME,"changed":changed}));
    }
    assert_eq!(owner.run(LIST).ok_json(), json!({"secrets":[]}));
    for user in [&machine, &owner] {
        assert!(user.files_holding(key.value()).is_empty());
    }
    key.absent_from_log(&vm);
}

#[test]
fn invalid_input_is_refused_before_contacting_the_installation() {
    let vm = admin::start();
    create(&vm, APP);
    let machine = signed_in_as(&vm, &administrator());
    let key = Dummy::fresh();
    machine
        .run_with_stdin(SET, key.value().as_bytes())
        .expect_code(0);
    // A completed request is a barrier for reading the program's log.
    let barrier = || {
        vm.records_of(&vm.api_as(&installer()).get(&collection(APP)));
        admin::request_records(&vm)
    };
    let before = barrier();
    for input in [
        String::new(),
        "\n".to_owned(),
        "\r\n".to_owned(),
        format!("{}\n\n", key.value()),
        format!("{}\nsecond", key.value()),
        format!("{}\r", key.value()),
        "x".repeat(4097),
    ] {
        let run = machine.run_with_stdin(SET, input.as_bytes());
        check_output(&run, &key);
        assert!(
            run.code.is_some_and(|code| code != 0),
            "invalid stdin accepted or timed out"
        );
    }
    let terminal = machine.run_on_terminal(SET, &Typed::Line("terminal-input".into()));
    assert!(
        terminal.code.is_some_and(|code| code != 0),
        "terminal accepted or timed out"
    );
    for extra in [&["--value", "argument"][..], &["argument"][..]] {
        assert_wrong_command_line(
            &machine.run_with_stdin(&[SET, extra].concat(), key.value().as_bytes()),
        );
    }
    assert_eq!(
        barrier(),
        before + 1,
        "only the barrier should have reached the API"
    );
    key.absent_from_log(&vm);
}

#[test]
fn all_three_commands_need_sign_in_and_only_an_administrator_can_write() {
    let vm = admin::start();
    create(&vm, APP);
    let key = Dummy::fresh();
    let none = Machine::new();
    for run in [
        none.run(LIST),
        none.run(REMOVE),
        none.run_with_stdin(SET, key.value().as_bytes()),
    ] {
        check_output(&run, &key);
        run.json_error(4, "not-signed-in");
    }
    let owner = signed_in_as(&vm, &installer());
    for run in [
        owner.run(REMOVE),
        owner.run_with_stdin(SET, key.value().as_bytes()),
    ] {
        check_output(&run, &key);
        run.json_error(3, "not-an-administrator");
    }
    signed_in_as(&vm, &bob())
        .run(LIST)
        .json_error(3, "not-a-contributor");
    key.absent_from_log(&vm);
}
