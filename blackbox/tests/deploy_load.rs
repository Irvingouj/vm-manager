//! `vibe deploy` of a project that does not load (CONTRACT.md, "A Version is
//! made only of a bundle that loads: `vibe deploy`"): the deploy finds it at
//! step 6 by the `load` check, ends `check-failed` (exit code `1`) with the
//! check's report, and creates nothing on the installation. Beside
//! `deploy_checks.rs`.
//!
//! Red now: there is no `load` check, and the installation takes the
//! bundle, so the deploy succeeds and the Application is made.

use blackbox::deploy::{
    BUILDERS, commit_all, deploy, deploy_approved, deploy_project, project_tree, signed_in,
};
use blackbox::load::{BOOM_TS, assert_problem_members, index_calling_boom, index_with_top_level};
use blackbox::people::dana;
use blackbox::project::{Report, check};
use blackbox::scenario::Scenario;

#[test]
fn a_project_that_does_not_load_ends_check_failed_and_nothing_is_created() {
    let scenario = Scenario::start();
    let machine = signed_in(&scenario.vm);
    let name = "boom-board";
    let project = deploy_project("deploy-load-boom", name);
    project.write("src/lib/boom.ts", BOOM_TS);
    project.write("src/index.ts", &index_calling_boom());
    commit_all(&project.dir, "throws at load");
    let before = project_tree(&project.dir);
    let run = deploy(&machine, &project.dir, &[]);
    let report = Report::failed(&run);
    let problem = report.problem("load", "load-threw");
    assert_problem_members(&problem, "load-threw");
    assert!(
        problem["file"]
            .as_str()
            .is_some_and(|f| f.ends_with("src/lib/boom.ts")),
        "{problem}"
    );
    assert_eq!(problem["line"], 4, "{problem}");
    let checked = Report::failed(&check(&machine, &project.dir));
    assert_eq!(
        report.problems(),
        checked.problems(),
        "the deploy's report is the check's"
    );
    assert_eq!(
        before.differences(&project_tree(&project.dir)),
        Vec::<String>::new(),
        "nothing written in the project"
    );
    let answer = scenario
        .vm
        .api_as(&dana().in_groups(&[BUILDERS]))
        .get_application(name);
    assert_eq!(answer.status, 404, "nothing created\n{}", answer.describe());
}

/// At most this many deploys of the project that throws by chance. A retry
/// bounded by tries, not a wait: each try is a deploy, and none sleeps. A
/// try loads twice (the check, then the installation), so it ends with the
/// installation's refusal one time in four: (3/4)^60 is under 1 in 10^7.
const TRIES: usize = 60;

/// Red now: there is no `load` check and the installation takes every
/// bundle, so all 60 tries deploy and the test fails having seen no
/// refusal. Worst case: 60 deploys of a small project, about 3 s each on
/// the development machine, so about 3 minutes.
#[test]
fn the_installation_s_own_refusal_reaches_vm_deploy_with_the_project_s_position() {
    let scenario = Scenario::start();
    let machine = signed_in(&scenario.vm);
    let name = "chance-board";
    let project = deploy_project("deploy-load-chance", name);
    project.write(
        "src/index.ts",
        &index_with_top_level("if (Math.random() < 0.5) throw new Error(\"by chance\");\n"),
    );
    let api = scenario.vm.api_as(&dana().in_groups(&[BUILDERS]));
    let mut deployed = 0;
    let mut refused = None;
    for attempt in 0..TRIES {
        commit_all(&project.dir, &format!("try {attempt}"));
        let run = deploy_approved(&machine, &project.dir, &[]);
        if run.code == Some(0) {
            deployed += 1;
            continue;
        }
        let body = run.json();
        match body["error"]["reason"].as_str() {
            Some("check-failed") => {}
            Some("load-threw") => {
                run.expect_code(1);
                refused = Some(body["error"].clone());
                break;
            }
            _ => panic!(
                "expected a deploy, `check-failed` or `load-threw`\n{}",
                run.describe()
            ),
        }
    }
    let Some(error) = refused else {
        panic!("no deploy of {TRIES} ended with the installation's refusal ({deployed} deployed)");
    };
    assert!(
        error["file"]
            .as_str()
            .is_some_and(|f| f.ends_with("src/index.ts")),
        "{error}"
    );
    assert_eq!(
        error["line"], 3,
        "the throw's line in src/index.ts: {error}"
    );
    assert!(error["bundle_line"].is_u64(), "{error}");
    assert_eq!(
        api.versions(name).len(),
        deployed,
        "a refused try made no Version"
    );
}
