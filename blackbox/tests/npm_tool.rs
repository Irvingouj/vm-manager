//! Local npm rehearsal for the real Linux tool, outside the npm workspace.

#![cfg(all(target_os = "linux", target_arch = "x86_64", target_env = "gnu"))]

use blackbox::{local::Local, postgres, program, release::package_version};
use std::{path::PathBuf, process::Command, time::Duration};

fn offline_postgres_bin() -> String {
    let bin = std::env::var_os("VIBE_TEST_PG_BIN")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            let archive = postgres::archive_of(postgres::MAJOR).expect("set VIBE_TEST_PG_BIN");
            postgres::cache_dir()
                .unwrap()
                .join(format!("postgres-{}-{}", archive.version, archive.platform))
                .join("bin")
        });
    for name in ["postgres", "initdb", "pg_ctl"] {
        assert!(
            bin.join(name).is_file(),
            "missing {name} in {}; set VIBE_TEST_PG_BIN to a local Postgres {} bin directory",
            bin.display(),
            postgres::MAJOR
        );
    }
    bin.canonicalize()
        .unwrap()
        .into_os_string()
        .into_string()
        .unwrap()
}

#[test]
fn offline_install_runs_only_the_matching_native_tool() {
    let local = Local::new_with_bin(offline_postgres_bin());
    let machine = &local.machine;
    let tests = program::manifest_dir();
    let mut driver = Command::new("node");
    driver
        .current_dir(machine.cwd())
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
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
}
