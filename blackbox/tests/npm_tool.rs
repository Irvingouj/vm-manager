//! Local npm rehearsal for the real Linux tool, outside the npm workspace.

#![cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]

use blackbox::deploy::{self, BUILDERS, DEPLOY_TIMEOUT, path_without_git};
use blackbox::dev::Dev;
use blackbox::local::{Local, OUTSIDER, dev_json, write_dev_json};
use blackbox::mcp::Client;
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

fn npm_tool_folders(mode: &str) {
    let tests = program::manifest_dir();
    let mut driver = Command::new("node");
    driver
        .current_dir(tests.parent().unwrap())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .arg(tests.join("fixtures/npm_tool_windows_folders.mjs"))
        .arg(mode)
        .arg(package_version());
    let result = program::run_to_exit(driver, Duration::from_secs(180)).unwrap();
    assert!(
        result.status.is_some_and(|status| status.success()),
        "{result:?}"
    );
}

#[test]
fn npm_launcher_supplies_windows_user_folder_defaults() {
    npm_tool_folders("windows");
}

#[test]
fn npm_launcher_passes_windows_variables_unchanged_on_posix() {
    npm_tool_folders("posix");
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

    let vm = vm::vm();
    let builder = people::dana().in_groups(&[BUILDERS]);
    local.machine.sign_in(&vm, &builder);
    let dir = project.dir.to_str().unwrap();
    local
        .machine
        .run_into_files(&deploy::deploy_args(dir, &[]), &[], DEPLOY_TIMEOUT)
        .json_error(1, "git-missing");
    let answer = vm.api_as(&builder).get_application(name);
    assert_eq!(answer.status, 404, "{}", answer.describe());

    check_mcp_deploy(&local, &vm, &project.dir, name, &executable);
}

fn check_mcp_deploy(local: &Local, vm: &vm::Vm, dir: &Path, name: &str, executable: &Path) {
    deploy::init_repository(dir);
    let head = deploy::commit_all(dir, "Commit the local project");
    assert_eq!(deploy::status(dir), "");

    let owner = vm.api_as(&people::erin().in_groups(&[BUILDERS]));
    let created = owner.create_application(name);
    created.expect_status(201);
    vm.records_of(&created);
    let application = owner.application(name);
    let versions = owner.versions(name);
    let before = vm.records().len();

    let mut client = Client::local_with_git(local);
    client.secret = Some(local.machine.kept_credential(vm));
    let pid = client.pid();
    assert_eq!(
        std::fs::canonicalize(format!("/proc/{pid}/exe")).unwrap(),
        executable
    );
    let result = client.refused("vibe_deploy", &["--project", dir.to_str().unwrap()]);
    assert_eq!(result["error"]["reason"], "not-a-contributor", "{result}");
    client.ping();
    client.finish();
    let survivors = local.processes_after(Duration::from_secs(1));
    assert!(survivors.is_empty(), "surviving processes: {survivors:?}");

    let after = owner.get_application(name);
    vm.records_of(&after);
    assert_eq!(after.expect_status(200).json(), application);
    assert_eq!(owner.versions(name), versions);
    assert_eq!(deploy::head(dir), head);
    assert_eq!(deploy::status(dir), "");
    for record in vm.records().iter().skip(before) {
        if record["event"] == "request"
            && record["path"]
                .as_str()
                .is_some_and(|path| path.starts_with("/v1/applications"))
        {
            assert_eq!(record["method"], "GET", "unexpected write: {record}");
        }
    }
}
