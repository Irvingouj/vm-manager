//! The tool's commands for the limits (CONTRACT.md, "Limits per request":
//! "The tool"): `vibe limits`, `vibe admin limits set` and `reset`, words
//! and `--json`; the tool's own exit code `2` before anything is asked;
//! the API's refusals; `vibe --help` and `vibe admin --help` name them.
//!
//! Red now: there are no such commands.

use blackbox::admin;
use blackbox::limits::{LIMITS, one, set};
use blackbox::people::{administrator, alice};
use blackbox::project::help_commands;
use blackbox::sharing::tool_json;
use blackbox::tool::{Machine, signed_in_as};

#[test]
fn the_help_names_limits() {
    let machine = Machine::new();
    for args in [vec!["--help"], vec!["admin", "--help"]] {
        let help = machine.run(&args);
        help.expect_code(0);
        assert!(
            help_commands(&help.stdout).iter().any(|c| c == "limits"),
            "`vibe {}` names `limits`: {:?}",
            args.join(" "),
            help_commands(&help.stdout)
        );
    }
}

#[test]
fn each_needs_a_sign_in() {
    let machine = Machine::new();
    for args in [
        vec!["limits"],
        vec!["admin", "limits", "set", "request-time", "60"],
        vec!["admin", "limits", "reset", "request-time"],
    ] {
        tool_json(&machine, &args).json_error(4, "not-signed-in");
    }
}

#[test]
fn vm_limits_prints_the_api_s_answer_and_a_line_a_limit_in_words() {
    let vm = admin::start();
    set(&vm, "request-time", 60);
    let machine = signed_in_as(&vm, &alice());
    let printed = tool_json(&machine, &["limits"]).ok_json();
    let api = vm.api_request("/v1/limits").as_user(&alice()).send().json();
    assert_eq!(printed, api, "the API's answer with --json");
    let words = machine.run(&["limits"]).ok_text();
    for l in LIMITS {
        let line = words
            .lines()
            .find(|line| line.contains(l.name))
            .unwrap_or_else(|| panic!("a line for {} in:\n{words}", l.name));
        assert!(
            line.contains(l.unit) || l.unit == "mebibytes" && line.contains("MiB"),
            "{line}"
        );
    }
    let time = words
        .lines()
        .find(|l| l.contains("request-time"))
        .unwrap_or_default();
    assert!(
        time.contains("60") && time.contains("30") && time.contains(&administrator().id),
        "the set limit's value, its default and who set it: {time:?}"
    );
}

#[test]
fn set_and_reset_print_the_api_s_answer_and_say_what_holds_in_words() {
    let vm = admin::start();
    let machine = signed_in_as(&vm, &administrator());
    let first = tool_json(
        &machine,
        &["admin", "limits", "set", "statement-rows", "500"],
    )
    .ok_json();
    assert_eq!(first["changed"], true, "{first}");
    assert_eq!(first["value"], 500, "{first}");
    assert_eq!(one(&vm, "statement-rows")["value"], 500);
    let again = machine
        .run(&["admin", "limits", "set", "statement-rows", "500"])
        .ok_text();
    assert!(again.contains("500"), "{again}");
    let reset = tool_json(&machine, &["admin", "limits", "reset", "statement-rows"]).ok_json();
    assert_eq!(reset["changed"], true, "{reset}");
    assert_eq!(reset["value"], 10_000, "{reset}");
    let words = machine
        .run(&["admin", "limits", "reset", "statement-rows"])
        .ok_text();
    assert!(words.contains("10"), "what the limit already was: {words}");
    let said = machine
        .run(&["admin", "limits", "set", "statement-rows", "600"])
        .ok_text();
    assert!(
        said.contains("600") && said.contains("next request"),
        "{said}"
    );
}

#[test]
fn a_name_that_is_no_limit_s_and_a_value_that_is_no_whole_number_are_2_before_anything_is_asked() {
    // Not signed in: a `2` shows that nothing was asked (else `4`).
    let machine = Machine::new();
    for args in [
        vec!["admin", "limits", "set", "no-such-limit", "5"],
        vec!["admin", "limits", "set", "request-time", "1.5"],
        vec!["admin", "limits", "set", "request-time", "ten"],
        vec!["admin", "limits", "set", "request-time", "1e3"],
        vec!["admin", "limits", "reset", "no-such-limit"],
    ] {
        let run = machine.run(&args);
        run.expect_code(2);
    }
    let run = machine.run(&["admin", "limits", "set", "no-such-limit", "5"]);
    assert!(
        run.stderr.contains("request-time") && run.stderr.contains("statement-size"),
        "the message names the limits: {}",
        run.describe()
    );
}

#[test]
fn a_value_outside_the_range_is_the_api_s_refusal_and_a_user_is_3() {
    let vm = admin::start();
    let machine = signed_in_as(&vm, &administrator());
    tool_json(&machine, &["admin", "limits", "set", "request-time", "301"])
        .json_error(3, "malformed");
    let user = signed_in_as(&vm, &alice());
    tool_json(&user, &["admin", "limits", "set", "request-time", "60"])
        .json_error(3, "not-an-administrator");
    tool_json(&user, &["admin", "limits", "reset", "request-time"])
        .json_error(3, "not-an-administrator");
    assert!(one(&vm, "request-time")["set_by"].is_null());
}
