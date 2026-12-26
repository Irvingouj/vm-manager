//! Built-in Git is the only destination the platform manages (CONTRACT.md,
//! "No external Git destination", product decision #201): external Git
//! settings are ignored, pushes carry no destination, source rejects
//! confirmation, and the schema has no external binding or destination.

use std::fs;
use std::time::Duration;

use blackbox::Vm;
use blackbox::admin::{self, platform_sql};
use blackbox::deploy::{
    BUILDERS, DEPLOY_TIMEOUT, Deployed, commit_all, deploy, deploy_project, head, signed_in,
    source_flags, source_target, tool_path,
};
use blackbox::people::dana;
use blackbox::sdk::TempProject;
use blackbox::tool::set_mode;
use serde_json::json;

const APP: &str = "board";
const START_WAIT: Duration = Duration::from_secs(30);

#[test]
fn external_git_configuration_is_ignored_and_never_contacted() {
    let scratch = TempProject::new("no-external-config");
    let missing = scratch.dir.join("missing-bindings.json");
    let mut options = admin::options().env("VIBE_GIT_BINDINGS", missing.to_str().unwrap());
    let vm = match Vm::try_start(&options, START_WAIT) {
        Ok(vm) => vm,
        Err(diagnostic) => {
            panic!("an invalid VIBE_GIT_BINDINGS path must not affect startup: {diagnostic}")
        }
    };
    let machine = signed_in(&vm);
    let project = deploy_project("ignored-config-deploy", APP);
    let deployed = deploy(
        &machine,
        &project.dir,
        &source_flags(&source_target(&machine, &project.dir, None, &[])),
    );
    let deployed = Deployed::of(&deployed);
    assert_eq!(deployed.git_commit, head(&project.dir));
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let id = owner.application(APP)["application_id"]
        .as_i64()
        .expect("hosted deploy created an Application id");
    let trap = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    trap.set_nonblocking(true).unwrap();
    let credential = scratch.dir.join("external-token");
    fs::write(&credential, "external-token-only\n").unwrap();
    set_mode(&credential, 0o600);
    let bindings = scratch.dir.join("bindings.json");
    let binding = json!({
        "revision": 1,
        "bindings": [{
            "application": APP,
            "application_id": id,
            "repository": format!(
                "https://127.0.0.1:{}/team/board.git",
                trap.local_addr().unwrap().port()
            ),
            "credential_file": credential.to_str().unwrap(),
        }],
    });
    fs::write(&bindings, serde_json::to_vec(&binding).unwrap()).unwrap();
    set_mode(&bindings, 0o600);
    let platform = vm.platform().clone();
    options = admin::options()
        .platform(&platform)
        .env("VIBE_GIT_BINDINGS", bindings.to_str().unwrap());
    drop(vm);
    let vm = match Vm::try_start(&options, START_WAIT) {
        Ok(vm) => vm,
        Err(diagnostic) => panic!(
            "an external-looking VIBE_GIT_BINDINGS file must not affect startup: {diagnostic}"
        ),
    };
    let machine = signed_in(&vm);
    project.write("later.txt", "after the binding file appeared");
    let next = commit_all(&project.dir, "Second hosted commit");
    let target = source_target(&machine, &project.dir, Some(APP), &[]);
    let path = tool_path(&machine);
    let mut args = vec![
        "push",
        APP,
        "--project",
        project.dir.to_str().unwrap(),
        "--json",
    ];
    args.extend_from_slice(&source_flags(&target));
    let pushed = machine.run_into_files(
        &args,
        &[
            ("PATH", &path),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
        ],
        DEPLOY_TIMEOUT,
    );
    assert_eq!(pushed.ok_json()["git_commit"], next);
    let owner = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let history = owner
        .get(&format!("/v1/applications/{APP}/pushes"))
        .expect_status(200)
        .json();
    let pushes = history["pushes"].as_array().unwrap();
    assert_eq!(pushes.len(), 2);
    assert_eq!(pushes[0]["git_commit"], next);
    assert!(history.get("destination").is_none(), "{history}");
    assert_eq!(
        trap.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );

    // Expiry cleanup removes only the hosted source; it never contacts the
    // configured external-looking repository either.
    admin::delete(&owner, APP);
    let vm = admin::expire_and_restart(vm, APP);
    let sql = platform_sql(&vm);
    blackbox::wait::until(
        "the expired Application's hosted source is cleaned up",
        Duration::from_secs(30),
        Duration::from_millis(150),
        || {
            (sql.value("SELECT count(*) FROM applications WHERE name='board'")
                .as_deref()
                == Some("0"))
            .then_some(())
        },
    );
    assert_eq!(
        trap.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn database_step_30_has_no_external_git_bindings_or_destination_columns() {
    let vm = admin::start();
    let sql = platform_sql(&vm);
    assert_eq!(
        sql.value(
            "SELECT count(*) FROM information_schema.tables
             WHERE table_schema='public' AND table_name='external_git_bindings'"
        )
        .as_deref(),
        Some("0"),
        "external_git_bindings must not exist"
    );
    assert_eq!(
        sql.value(
            "SELECT count(*) FROM information_schema.columns
             WHERE table_schema='public'
               AND column_name IN ('external_repository', 'external_generation',
                 'external_revision', 'external_snapshot')"
        )
        .as_deref(),
        Some("0"),
        "hosted Git tables must have no external destination columns"
    );
    assert_eq!(
        sql.value("SELECT count(*) FROM structure_steps WHERE number=30")
            .as_deref(),
        Some("1"),
        "hosted Git migration step 30 must remain applied"
    );
    assert_eq!(
        sql.value("SELECT max(number) FROM structure_steps")
            .as_deref(),
        Some("30")
    );
    assert_eq!(
        sql.value(
            "SELECT count(*) FROM information_schema.tables
             WHERE table_schema='public'
               AND table_name IN ('hosted_git_pushes', 'hosted_git_store')"
        )
        .as_deref(),
        Some("2"),
        "built-in hosted Git tables remain"
    );
}
