//! A project whose SDK is from before "A Version is made only of a bundle
//! that loads" (CONTRACT.md, that chapter, "The SDK": "is checked, built,
//! deployed and run locally all the same, by every command"; its tooling
//! maps no position, so a `load` problem says the bundle's place only:
//! `file`, `line` and `column` null, `bundle_line` and `bundle_column`
//! there, and the words name `.vibe/packages/`).
//!
//! The SDK is the rig's `project::sdk_before_the_load_check`: no
//! `tooling/positions.js`, and a `tooling/main.js` that answers what it did
//! not know with its usage line and exit code `1`.
//!
//! Red now, expected: the tool asks that SDK for what it does not have, and
//! every command fails with a failure of the tool.

use std::fs;

use blackbox::deploy::{commit_all, deploy, init_repository};
use blackbox::local::{Local, OUTSIDER, local_project};
use blackbox::project::{Report, check, check_in_words, sdk_before_the_load_check};
use blackbox::scenario::Scenario;
use blackbox::sdk::TempProject;
use blackbox::tool::Machine;

const NAME: &str = "old-sdk-board";

/// A project made by `vibe new` on the local run's machine, with the older
/// SDK.
fn old_project(local: &Local) -> TempProject {
    let project = local_project(&local.machine, NAME, &[]);
    sdk_before_the_load_check(&project.dir);
    project
}

/// Makes the project's top level throw.
fn throw_at_load(project: &TempProject) {
    let good = fs::read_to_string(project.path("src/index.ts")).unwrap();
    project.write(
        "src/index.ts",
        &format!("{good}\nif (Date.now() > 0) throw new Error(\"OLD-SDK-BOOM\");\n"),
    );
}

fn checking(scenario: &Scenario) -> Machine {
    blackbox::deploy::signed_in(&scenario.vm)
}

#[test]
fn a_new_project_with_the_older_sdk_passes_the_check() {
    let scenario = Scenario::start();
    let local = Local::new();
    let project = old_project(&local);
    let report = Report::passed(&check(&checking(&scenario), &project.dir));
    assert!(report.problems().is_empty(), "{}", report.run.describe());
}

#[test]
fn a_top_level_that_throws_is_load_threw_at_the_bundle_s_place_only() {
    let scenario = Scenario::start();
    let machine = checking(&scenario);
    let local = Local::new();
    let project = old_project(&local);
    throw_at_load(&project);
    let report = Report::failed(&check(&machine, &project.dir));
    assert_eq!(report.problems().len(), 1, "{}", report.run.describe());
    let problem = report.problem("load", "load-threw");
    for member in ["file", "line", "column"] {
        assert!(problem[member].is_null(), "`{member}` null: {problem}");
    }
    for member in ["bundle_line", "bundle_column"] {
        assert!(problem[member].is_u64(), "`{member}` a number: {problem}");
    }
    let words = check_in_words(&machine, &project.dir).stderr;
    let message = problem["message"].as_str().unwrap_or_default();
    assert!(
        message.contains(".vibe/packages/") || words.contains(".vibe/packages/"),
        "the message or the words name `.vibe/packages/`: {message:?}\n{words}"
    );
}

#[test]
fn a_project_with_the_older_sdk_deploys_and_is_answered_locally() {
    let scenario = Scenario::start();
    let machine = checking(&scenario);
    let local = Local::new();
    let project = old_project(&local);
    init_repository(&project.dir);
    commit_all(&project.dir, "an older SDK");
    let deployed = deploy(&machine, &project.dir, &["--allow-source-upload"]).ok_json();
    assert_eq!(deployed["version"], 1, "{deployed}");
    let run = local.request(&project.dir, "/", OUTSIDER, &["--timeout", "60"]);
    let answered = run.ok_json();
    assert_eq!(answered["status"], 200, "{answered}");
}

#[test]
fn vm_request_on_the_older_sdk_that_throws_ends_1_with_load_threw_and_no_file() {
    let local = Local::new();
    let project = old_project(&local);
    throw_at_load(&project);
    let run = local.request(&project.dir, "/", OUTSIDER, &["--timeout", "60"]);
    run.json_error(1, "load-threw");
    let error = run.json()["error"].clone();
    assert!(error["file"].is_null(), "`file` null: {error}");
}
