//! `vibe check`'s fifth check, `load` (CONTRACT.md, "A Version is made only
//! of a bundle that loads: `vibe check`", "The SDK"): the project is built
//! as `vibe deploy` builds it and its bundle loaded once on the Builder's
//! machine; each way a project does not load is a problem of `load` with
//! the refusal's members, the position in the project's source (`file`,
//! `line`, `column`) and in the bundle (`bundle_line`, `bundle_column`).
//! Beside `project_check.rs`.
//!
//! Red now, each test but the last: there is no `load` check, so these
//! projects pass (or fail only `types`). The last passes now and pins that a
//! new project passes.

use blackbox::load::{BOOM_TS, assert_problem_members, index_calling_boom, index_with_top_level};
use blackbox::project::{
    Report, Tree, check, checked_project, manifest_ts, new_project_in_repository, signed_in,
    type_errors,
};
use blackbox::sdk::TempProject;
use blackbox::tool::Machine;
use serde_json::Value;

/// The one `load` problem of a failed check of `project`, of `reason`, with
/// exactly its members; and the project as it was.
fn load_problem(machine: &Machine, project: &TempProject, reason: &str) -> (Report, Value) {
    let before = Tree::of(&project.dir);
    let report = Report::failed(&check(machine, &project.dir));
    assert_eq!(
        before.differences(&Tree::of(&project.dir)),
        Vec::<String>::new(),
        "the check writes nothing in the project"
    );
    let problem = report.problem("load", reason);
    assert_problem_members(&problem, reason);
    (report, problem)
}

fn file_of(problem: &Value) -> &str {
    problem["file"].as_str().unwrap_or_default()
}

#[test]
fn a_throw_in_an_imported_file_is_load_threw_at_that_file_s_line() {
    let (_vm, machine) = signed_in();
    let project = checked_project("load-boom");
    project.write("src/lib/boom.ts", BOOM_TS);
    project.write("src/index.ts", &index_calling_boom());
    let (report, problem) = load_problem(&machine, &project, "load-threw");
    assert!(file_of(&problem).ends_with("src/lib/boom.ts"), "{problem}");
    assert_eq!(problem["line"], 4, "the source's line: {problem}");
    assert_eq!(problem["column"], 9, "{problem}");
    assert!(problem["bundle_line"].is_u64(), "{problem}");
    let error = problem["error"].as_str().unwrap_or_default();
    assert!(
        error.contains("BOOM-IN-LIB-5e1") && error.contains("src/lib/boom.ts"),
        "the stack with the project's files: {error}"
    );
    let printed = &problem["printed"];
    assert_eq!(printed[0]["level"], "log", "{problem}");
    assert_eq!(printed[0]["message"], "BEFORE-BOOM", "{problem}");
    assert_eq!(report.problems().len(), 1, "{}", report.run.describe());
}

#[test]
fn a_websocket_made_behind_a_cast_is_load_threw_with_a_type_error() {
    let (_vm, machine) = signed_in();
    let project = checked_project("load-websocket");
    project.write(
        "src/index.ts",
        &index_with_top_level("new (globalThis as any).WebSocket(\"wss://x\");\n"),
    );
    let (report, problem) = load_problem(&machine, &project, "load-threw");
    assert!(file_of(&problem).ends_with("src/index.ts"), "{problem}");
    assert_eq!(problem["line"], 3, "{problem}");
    assert!(
        problem["error"]
            .as_str()
            .is_some_and(|e| e.contains("TypeError")),
        "{problem}"
    );
    assert!(
        report.of_check("types").is_empty(),
        "the cast passes `types`"
    );
}

#[test]
fn a_function_declared_and_never_defined_is_load_not_defined_with_its_name() {
    let (_vm, machine) = signed_in();
    let project = checked_project("load-declared");
    project.write(
        "src/index.ts",
        &index_with_top_level(
            "declare const neverDefinedAnywhere: () => void;\nneverDefinedAnywhere();\n",
        ),
    );
    let (report, problem) = load_problem(&machine, &project, "load-not-defined");
    assert_eq!(problem["name"], "neverDefinedAnywhere", "{problem}");
    assert!(file_of(&problem).ends_with("src/index.ts"), "{problem}");
    assert_eq!(problem["line"], 4, "{problem}");
    assert!(
        report.of_check("types").is_empty(),
        "`declare` passes `types`"
    );
}

#[test]
fn a_top_level_that_loops_for_ever_is_load_not_finished_at_the_cpu_limit() {
    // Worst case while red: the check passes; once built, about 2 s of CPU.
    let (_vm, machine) = signed_in();
    let project = checked_project("load-loops");
    project.write("src/index.ts", &index_with_top_level("for (;;) {}\n"));
    let (_, problem) = load_problem(&machine, &project, "load-not-finished");
    assert_eq!(problem["limit"], "cpu", "{problem}");
}

#[test]
fn a_default_export_that_is_a_number_is_load_no_handler_naming_define_app() {
    let (_vm, machine) = signed_in();
    let project = checked_project("load-number");
    project.write("src/index.ts", "export default 42;\n");
    let (_, problem) = load_problem(&machine, &project, "load-no-handler");
    let message = problem["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("defineApp") && message.contains("src/index.ts"),
        "the message says `src/index.ts` must export default defineApp(..): {message:?}"
    );
}

#[test]
fn no_default_export_is_build_failed_in_the_load_check() {
    let (_vm, machine) = signed_in();
    let project = checked_project("load-no-default");
    project.write("src/index.ts", "export const notDefault = 1;\n");
    let report = Report::failed(&check(&machine, &project.dir));
    let failed = report.problems_for("build-failed");
    assert!(!failed.is_empty(), "{}", report.run.describe());
    for problem in &failed {
        assert_eq!(problem["check"], "load", "{problem}");
        for member in ["file", "line"] {
            assert!(problem.get(member).is_some(), "`{member}` in {problem}");
        }
    }
}

#[test]
fn load_is_left_out_when_the_manifest_has_a_problem_and_run_when_types_has_one() {
    let (_vm, machine) = signed_in();
    let project = checked_project("load-after-manifest");
    project.write(
        "src/index.ts",
        &index_with_top_level("throw new Error(\"TOP\");\n"),
    );
    project.write(
        "manifest.ts",
        &manifest_ts(
            "checked",
            "{ devops: { kind: \"postgres\", access: \"structure\" } }",
        ),
    );
    let report = Report::failed(&check(&machine, &project.dir));
    assert!(
        !report.of_check("manifest").is_empty(),
        "{}",
        report.run.describe()
    );
    assert!(
        report.of_check("load").is_empty(),
        "`load` left out: {}",
        report.run.describe()
    );

    let project = checked_project("load-after-types");
    project.write(
        "src/index.ts",
        &index_with_top_level("throw new Error(\"TOP\");\n"),
    );
    project.write("src/broken.ts", &type_errors(1));
    let report = Report::failed(&check(&machine, &project.dir));
    assert!(
        !report.of_check("types").is_empty(),
        "{}",
        report.run.describe()
    );
    report.problem("load", "load-threw");
}

#[test]
fn a_new_project_passes_the_five_checks() {
    let (_vm, machine) = signed_in();
    let project = new_project_in_repository(&machine, "five-checks");
    let before = Tree::of(&project.dir);
    Report::clean(&check(&machine, &project.dir));
    assert_eq!(
        before.differences(&Tree::of(&project.dir)),
        Vec::<String>::new()
    );
}
