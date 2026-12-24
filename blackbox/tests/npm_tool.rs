//! Local npm rehearsal for the real Linux tool, outside the npm workspace.

#![cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]

use blackbox::{program, release::package_version, tool::Machine};
use std::{process::Command, time::Duration};

#[test]
fn offline_install_runs_only_the_matching_native_tool() {
    let machine = Machine::new();
    let tests = program::manifest_dir();
    let mut driver = Command::new("node");
    driver
        .current_dir(machine.cwd())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", machine.home())
        .env("TMPDIR", machine.root())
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
        .arg(package_version());
    let result = program::run_to_exit(driver, Duration::from_secs(300)).unwrap();
    assert!(
        result.status.is_some_and(|status| status.success()),
        "{result:?}"
    );
}
