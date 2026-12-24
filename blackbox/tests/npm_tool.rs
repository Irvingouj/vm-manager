//! Local npm rehearsal for the real Linux tool, outside the npm workspace.

#![cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]

use blackbox::deploy::{self, BUILDERS, DEPLOY_TIMEOUT, path_without_git};
use blackbox::dev::Dev;
use blackbox::local::{Local, OUTSIDER, dev_json, write_dev_json};
use blackbox::tool::Machine;
use blackbox::{people, postgres, program, project, release::package_version, vm};
use serde_json::json;
use std::{path::Path, process::Command, time::Duration};

fn offline_postgres_bin() -> String {
    postgres::offline_binaries()
        .bin
        .canonicalize()
        .unwrap()
        .into_os_string()
        .into_string()
        .unwrap()
}

#[test]
fn offline_install_runs_only_the_matching_native_tool() {
    let mut local = Local::new_with_bin(offline_postgres_bin());
    let machine = &local.machine;
    let path = path_without_git(machine);
    let tests = program::manifest_dir();
    let mut driver = Command::new("node");
    driver
        .current_dir(machine.cwd())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("VIBE_TEST_NODE_ONLY_PATH", &path)
        .env("HOME", machine.home())
        .envs(local.env())
        .env("npm_config_userconfig", machine.home().join("user.npmrc"))
        .env(
            "npm_config_globalconfig",
            machine.home().join("global.npmrc"),
        )
        .env("npm_config_cache", machine.home().join("cache"))
        .env("npm_config_offline", "true")
        .env("npm_config_ignore_scripts", "true")
        .env("npm_config_update_notifier", "false")
        .arg(tests.join("fixtures/npm_tool.mjs"))
        .arg(tests.parent().unwrap().join("scripts/npm-tool/pack.mjs"))
        .arg(program::vm_binary())
        .arg(package_version())
        .arg(tests.parent().unwrap().join("node_modules"));
    // The registry trial has 510 seconds, in addition to packing, the
    // two-archive install and the interruption checks.
    let result = program::run_to_exit(driver, Duration::from_secs(840)).unwrap();
    let survivors = local.processes_after(Duration::from_secs(1));
    assert!(
        survivors.is_empty(),
        "surviving processes: {survivors:?}\n{result:?}"
    );
    assert!(
        result.status.is_some_and(|status| status.success()),
        "{result:?}"
    );

    let install = machine.cwd().join("équipe locale");
    local
        .machine
        .use_installed_tool(install.join("node_modules/.bin/vibe"));
    local.machine.use_tool_path(&path);
    let name = "npm-cpu";
    let project = project::new_project_in_repository(&local.machine, name);
    project.write("src/index.ts", include_str!("../fixtures/npm_cpu.ts"));
    let mut file = dev_json(&project.dir);
    file["limits"] = json!({ "request-cpu": 100 });
    write_dev_json(&project.dir, &file);

    let dev = Dev::start(&local, &project.dir, name);
    let environ = std::fs::read(format!("/proc/{}/environ", dev.pid())).unwrap();
    assert!(
        environ
            .split(|byte| *byte == 0)
            .filter_map(|entry| entry.strip_prefix(b"PATH="))
            .eq([path.as_bytes()]),
        "installed dev must have exactly the Node-only PATH"
    );
    let executable = std::fs::canonicalize(format!("/proc/{}/exe", dev.pid())).unwrap();
    let package = install
        .join("node_modules/@vibe-local/tool-linux-x64")
        .canonicalize()
        .unwrap();
    assert!(
        executable.starts_with(&package),
        "expected the installed tool under {package:?}, running {executable:?}"
    );

    let mut browser = dev.browser();
    browser.choose(OUTSIDER);
    let busy = browser.get("/busy");
    assert_eq!(busy.status, 500, "{}", busy.describe());
    assert_eq!(
        busy.header("x-vm-limit"),
        Some("cpu"),
        "{}",
        busy.describe()
    );
    for (path, body) in [("/wait", "waited"), ("/healthy", "healthy outsider")] {
        let answer = browser.get(path);
        assert_eq!(answer.status, 200, "{}", answer.describe());
        assert_eq!(answer.header("x-vm-limit"), None, "{}", answer.describe());
        assert_eq!(answer.text(), body, "{}", answer.describe());
    }

    dev.stop("INT").expect_code(0);
    let survivors = local.processes_after(Duration::from_secs(1));
    assert!(survivors.is_empty(), "surviving processes: {survivors:?}");

    check_deploy_without_git(&local.machine, &project.dir, name);
}

fn check_deploy_without_git(machine: &Machine, dir: &Path, name: &str) {
    let vm = vm::vm();
    let builder = people::dana().in_groups(&[BUILDERS]);
    machine.sign_in(&vm, &builder);
    let dir = dir.to_str().unwrap();
    machine
        .run_into_files(&deploy::deploy_args(dir, &[]), &[], DEPLOY_TIMEOUT)
        .json_error(1, "git-missing");
    let answer = vm.api_as(&builder).get_application(name);
    assert_eq!(answer.status, 404, "{}", answer.describe());
}
