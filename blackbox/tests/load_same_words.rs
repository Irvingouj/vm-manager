//! The same words for one bundle that does not load, wherever it is
//! refused (CONTRACT.md, "A Version is made only of a bundle that loads:
//! `vibe check`": "The `reason`, the `message` and `error` are the same
//! words `vibe deploy` shows for the installation's refusal of the same
//! bundle"; "The local run": "refused with the same `reason` and members as
//! `vibe check`'s problem").
//!
//! One project whose top level calls a function of `src/lib/boom.ts` that
//! throws: `vibe check`'s problem, `vibe request`'s refusal and the API's
//! refusal of the bundle the SDK's tooling builds of it. Positions apart:
//! the tool says the project's `file`, `line` and `column` and shows the
//! stack with the project's files, the installation the bundle's lines, so
//! `error` is compared by its first line (the thrown value's message).
//!
//! Red now: the check has no `load`, `vibe request` makes the request, and
//! the installation takes the bundle.

use std::fs;

use blackbox::api::version_body;
use blackbox::load::{BOOM_TS, assert_refused};
use blackbox::local::{Local, OUTSIDER, local_project};
use blackbox::people::alice;
use blackbox::project::{Report, check, signed_in};
use blackbox::sdk::build;
use serde_json::Value;

const NAME: &str = "same-words";

fn first_line(error: &Value) -> &str {
    error
        .as_str()
        .unwrap_or_default()
        .lines()
        .next()
        .unwrap_or_default()
}

#[test]
fn check_request_and_the_api_say_the_same_reason_message_and_error() {
    let (vm, checking) = signed_in();
    let local = Local::new();
    let project = local_project(&local.machine, NAME, &[]);
    let good = fs::read_to_string(project.path("src/index.ts")).unwrap();
    project.write("src/lib/boom.ts", BOOM_TS);
    project.write(
        "src/index.ts",
        &format!("import {{ boom }} from \"./lib/boom.ts\";\nboom();\n{good}"),
    );

    let checked = Report::failed(&check(&checking, &project.dir)).problem("load", "load-threw");

    let run = local.request(&project.dir, "/", OUTSIDER, &["--timeout", "60"]);
    run.json_error(1, "load-threw");
    let requested = run.json()["error"].clone();

    let built = build(&project.dir).unwrap_or_else(|e| panic!("{e}"));
    let api = vm.api_as(&alice().in_groups(&["staff"]));
    api.create_application(NAME).expect_status(201);
    let answer = api.send_version_verified(NAME, &version_body(&built.bundle));
    let refused = assert_refused(&answer, "load-threw");

    for (what, other) in [("vibe request", &requested), ("the API", &refused)] {
        assert_eq!(checked["reason"], other["reason"], "{what}");
        assert_eq!(checked["message"], other["message"], "{what}: the message");
        assert_eq!(
            first_line(&checked["error"]),
            first_line(&other["error"]),
            "{what}: the error's message"
        );
    }
    assert_eq!(
        checked["error"], requested["error"],
        "the tool's two errors"
    );
}
