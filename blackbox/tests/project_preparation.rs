//! The same checks prepare a project for `vibe check` and `vibe deploy`.
//! See CONTRACT.md, "Project checks before a deployment".

use std::fs;

use blackbox::body::sha256_hex;
use blackbox::deploy::{
    BUILDERS, Deployed, commit_all, deploy, deploy_in_words, deploy_project, deploy_with_env,
    node_binary, signed_in, source_flags, source_target, tool_path,
};
use blackbox::load::{BOOM_TS, index_calling_boom};
use blackbox::people::dana;
use blackbox::project::{
    CHECK_TIMEOUT, NOTES_SCHEMA_TS, Report, check, check_args, check_in_words, manifest_ts,
    stand_ins, type_errors,
};
use blackbox::vm::vm;

#[test]
fn check_and_deploy_report_simultaneous_problems_in_the_same_order() {
    let vm = vm();
    let machine = signed_in(&vm);
    let name = "many-problems";
    let project = deploy_project("preparation-problems", name);
    project.write(
        "manifest.ts",
        &manifest_ts(
            name,
            r#"{ missing: { kind: "postgres", access: "read" } },
  static: { directory: "absent" }"#,
        ),
    );
    project.write("src/db/schema.ts", NOTES_SCHEMA_TS);
    project.write("src/wrong.ts", &type_errors(1));
    project.write("src/lib/boom.ts", BOOM_TS);
    project.write("src/index.ts", &index_calling_boom());

    // Only deploy requires a clean repository.
    deploy(&machine, &project.dir, &[]).json_error(1, "uncommitted-changes");
    let checked = Report::failed(&check(&machine, &project.dir));
    commit_all(&project.dir, "all the problems");
    let deployed = Report::failed(&deploy(&machine, &project.dir, &[]));
    assert_eq!(deployed.body, checked.body);
    let problems = checked.problems();
    let labels: Vec<_> = problems
        .iter()
        .map(|p| (p["check"].as_str().unwrap(), p["reason"].as_str().unwrap()))
        .collect();
    assert_eq!(
        labels,
        [
            ("resources", "resource-not-registered"),
            ("migrations", "migrations-behind"),
            ("types", "type-error"),
            ("load", "load-threw"),
            ("static", "static-directory"),
        ]
    );
    for words in [
        check_in_words(&machine, &project.dir).text_error(1),
        deploy_in_words(&machine, &project.dir, &[]).text_error(1),
    ] {
        let mut rest = words.as_str();
        for detail in [
            "missing",
            "src/db/schema.ts",
            "src/wrong.ts",
            "BOOM-IN-LIB-5e1",
            "absent",
        ] {
            rest = rest
                .split_once(detail)
                .unwrap_or_else(|| panic!("missing {detail} in order in {words}"))
                .1;
        }
    }
    vm.api_as(&dana().in_groups(&[BUILDERS]))
        .get_application(name)
        .expect_status(404);
}

#[test]
fn each_command_builds_once_and_deploy_sends_that_bundle() {
    let vm = vm();
    let machine = signed_in(&vm);
    let project = deploy_project("preparation-once", "once-board");
    // Count actual invocations of project tooling. Keep the bundle outside
    // the project to compare it against the Version recorded by the API.
    let script = r#"for arg in "$@"; do
  case "$arg" in
    manifest|generate|--noEmit|bundle)
      echo "$arg" >> "$OBSERVE/calls"
      if [ "$arg" = bundle ]; then
        "$REAL_NODE" "$@" > "$OBSERVE/bundle" || exit $?
        exec cat "$OBSERVE/bundle"
      fi
      break
      ;;
  esac
done
exec "$REAL_NODE" "$@""#;
    let bin = stand_ins(&machine.root().join("observe"), &[("node", script)]);
    let path = format!("{}:{}", bin.display(), tool_path(&machine));
    let node = node_binary();
    let env = [
        ("PATH", path.as_str()),
        ("OBSERVE", bin.to_str().unwrap()),
        ("REAL_NODE", node.to_str().unwrap()),
    ];
    let args = check_args(project.dir.to_str().unwrap(), &[]);
    Report::clean(&machine.run_into_files(&args, &env, CHECK_TIMEOUT));
    let calls = bin.join("calls");
    let expected = "manifest\ngenerate\n--noEmit\nbundle\n";
    assert_eq!(fs::read_to_string(&calls).unwrap(), expected);
    fs::remove_file(&calls).unwrap();
    fs::remove_file(bin.join("bundle")).unwrap();
    let confirmation = source_target(&machine, &project.dir, None, &[]);
    let sent = Deployed::of(&deploy_with_env(
        &machine,
        &project.dir,
        &source_flags(&confirmation),
        &env,
    ));
    assert_eq!(fs::read_to_string(&calls).unwrap(), expected);
    let version = vm
        .api_as(&dana().in_groups(&[BUILDERS]))
        .get_version("once-board", sent.version)
        .expect_status(200)
        .json();
    assert_eq!(
        version["bundle_sha256"],
        sha256_hex(&fs::read(bin.join("bundle")).unwrap())
    );
}
