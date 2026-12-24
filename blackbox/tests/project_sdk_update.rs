//! CONTRACT.md, "Updating an existing project's SDK". Only the check uses
//! a signed-in machine. npm works in a standalone project, never in a
//! workspace member or through the workspace's link to @vm/sdk.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use blackbox::program::run_to_exit;
use blackbox::project::{
    CHECK_TIMEOUT, KillOnDrop, OLD_TSCONFIG, PACKAGES, Report, Tree, check, check_in_words,
    checked_project, new_project, npm_install, pids_in, read_json, sdk_before_the_declarations,
    sdk_before_the_load_check, sdk_version, signed_in, stand_ins, still_running_after,
    tarball_path,
};
use blackbox::tool::{Machine, Run};
use flate2::{Compression, write::GzEncoder};
use serde_json::{Value, json};

const SDK: &str = "node_modules/@vm/sdk";
const UPDATE: &[&str] = &["sdk", "update", "--json"];

fn write_package(dir: &Path, package: &Value) {
    fs::write(
        dir.join("package.json"),
        serde_json::to_vec(package).unwrap(),
    )
    .unwrap();
}

/// The earlier template used DOM and a 0.0.0 tarball with no globals.
/// Pack the rig's older SDK locally so npm starts with a real lock and
/// installed package. Keep the new tarball out of the project for comparison.
fn legacy_project(machine: &Machine, dir: &Path) -> Value {
    new_project(machine, "board", dir);
    let mut package = read_json(dir, "package.json");
    let bundled = package["dependencies"]["@vm/sdk"]
        .as_str()
        .unwrap()
        .strip_prefix("file:")
        .unwrap();
    fs::rename(dir.join(bundled), machine.root().join("from-new.tgz")).unwrap();
    let fixture = machine.root().join("fixture");
    sdk_before_the_declarations(&fixture);
    let legacy = tarball_path("0.0.0");
    let file = fs::File::create(dir.join(&legacy)).unwrap();
    let mut tar = tar::Builder::new(GzEncoder::new(file, Compression::fast()));
    tar.append_dir_all("package", fixture.join(SDK)).unwrap();
    tar.into_inner().unwrap().finish().unwrap();
    package["dependencies"]["@vm/sdk"] = json!(format!("file:{legacy}"));
    fs::write(dir.join("tsconfig.json"), OLD_TSCONFIG).unwrap();
    fs::write(dir.join("src/custom.ts"), "export const custom = 42;\n").unwrap();
    write_package(dir, &package);
    npm_install(dir);
    assert_eq!(
        read_json(&dir.join(SDK), "package.json")["version"],
        "0.0.0"
    );
    assert!(!dir.join(SDK).join("globals.d.ts").exists());
    assert_eq!(
        read_json(dir, "package-lock.json")["packages"][SDK]["version"],
        "0.0.0"
    );
    package["scripts"] = json!({"postinstall": "echo ran > lifecycle-ran"});
    package["custom"] = json!({"preserve": [1, true, "yes"]});
    write_package(dir, &package);
    package
}

fn assert_installed(dir: &Path, expected: &Value, version: &str) {
    assert_eq!(&read_json(dir, "package.json"), expected);
    let lock = read_json(dir, "package-lock.json");
    let dependency = &expected["dependencies"]["@vm/sdk"];
    assert_eq!(&lock["packages"][""]["dependencies"]["@vm/sdk"], dependency);
    assert_eq!(&lock["packages"][SDK]["resolved"], dependency);
    assert_eq!(lock["packages"][SDK]["version"], version);
    let installed = read_json(&dir.join(SDK), "package.json");
    assert_eq!(installed["version"], version);
    let pin = expected["dependencies"]["drizzle-orm"].as_str().unwrap();
    assert_eq!(lock["packages"]["node_modules/drizzle-orm"]["version"], pin);
    assert_eq!(
        lock["packages"][SDK]["peerDependencies"]["drizzle-orm"], pin,
        "sdk update must lock the SDK peer to the project's exact Drizzle pin"
    );
    assert_eq!(
        installed["peerDependencies"]["drizzle-orm"], pin,
        "sdk update must install the SDK with the same Drizzle peer as the lock"
    );
    assert!(dir.join(SDK).join("globals.d.ts").is_file());
    assert!(!dir.join("lifecycle-ran").exists());
}

#[test]
fn one_command_upgrades_a_legacy_install_and_repeating_it_repairs_a_missing_install() {
    let machine = Machine::new();
    let dir = machine.cwd().join("my board");
    let mut package = legacy_project(&machine, &dir);
    let old = dir.join(tarball_path("0.0.0"));
    let old_bytes = fs::read(&old).unwrap();
    let source = Tree::of(&dir.join("src"));
    let (_vm, checker) = signed_in();
    Report::passed(&check(&checker, &dir));

    let version = sdk_version();
    let bundled = tarball_path(&version);
    package["dependencies"]["@vm/sdk"] = json!(format!("file:{bundled}"));
    // npm resolves peers again during update. Reuse just the cache populated
    // by npm_install, keeping the unsigned machine's HOME and config isolated.
    let mut command = Command::new("npm");
    command.current_dir(&dir).args(["config", "get", "cache"]);
    let cache = run_to_exit(command, Duration::from_secs(30)).unwrap();
    assert!(
        cache.status.is_some_and(|s| s.success()),
        "{}",
        cache.stderr
    );
    let cache = cache.stdout.trim_end();
    assert!(Path::new(cache).is_absolute());
    let offline = [("npm_config_offline", "true"), ("npm_config_cache", cache)];
    let result = machine
        .run_into_files(
            &[
                "sdk",
                "update",
                "--project",
                "my board",
                "--timeout",
                "60",
                "--json",
            ],
            &offline,
            CHECK_TIMEOUT,
        )
        .ok_json();
    assert_eq!(result["ok"], true);
    assert_eq!(result["version"], version);
    let notes = result["release_notes"].as_str().unwrap();
    assert!(
        notes.starts_with("https://") && notes.contains("release"),
        "{notes}"
    );
    assert_installed(&dir, &package, &version);
    assert!(
        fs::read(dir.join(&bundled)).unwrap()
            == fs::read(machine.root().join("from-new.tgz")).unwrap()
    );
    let report = Report::passed(&check(&checker, &dir));
    assert!(
        report.notes_for("sdk-version").is_empty(),
        "{}",
        report.run.describe()
    );
    assert_eq!(
        report.notes_for("browser-types")[0]["declarations"],
        "in-sdk"
    );

    // The dependency already names this tarball: do not skip npm.
    fs::remove_dir_all(dir.join(SDK)).unwrap();
    let words = machine
        .run_into_files_in(&dir, &["sdk", "update"], &offline, CHECK_TIMEOUT)
        .ok_text();
    assert!(words.contains(&version) && words.contains(notes), "{words}");
    assert_installed(&dir, &package, &version);
    assert!(fs::read(old).unwrap() == old_bytes);
    assert_eq!(
        fs::read_to_string(dir.join("tsconfig.json")).unwrap(),
        OLD_TSCONFIG
    );
    assert!(source.differences(&Tree::of(&dir.join("src"))).is_empty());
}

#[test]
fn check_names_the_update_once_for_legacy_and_for_another_build_of_the_same_base() {
    let (_vm, machine) = signed_in();
    let project = checked_project("sdk-version");
    sdk_before_the_load_check(&project.dir);
    let sdk = project.dir.join(SDK);
    let mut package = read_json(&sdk, "package.json");
    let other = format!(
        "{}-sdk.h{}",
        package["version"].as_str().unwrap(),
        "f".repeat(64)
    );
    for version in ["0.0.0", &other] {
        package["version"] = json!(version);
        write_package(&sdk, &package);
        let report = Report::passed(&check(&machine, &project.dir));
        let notes = report.notes_for("sdk-version");
        assert_eq!(notes.len(), 1, "{}", report.run.describe());
        let message = notes[0]["message"].as_str().unwrap();
        assert!(message.contains("vibe sdk update"), "{message}");
        let lower = message.to_lowercase();
        assert!(
            !lower.contains("older") && !lower.contains("newer"),
            "{message}"
        );
        let words = check_in_words(&machine, &project.dir).ok_text();
        assert_eq!(words.matches("vibe sdk update").count(), 1, "{words}");
    }
}

#[test]
fn check_rejects_another_major_before_running_its_tooling() {
    let (_vm, machine) = signed_in();
    let project = checked_project("sdk-incompatible");
    sdk_before_the_load_check(&project.dir);
    let sdk = project.dir.join(SDK);
    let mut package = read_json(&sdk, "package.json");
    package["version"] = json!("1.0.0");
    write_package(&sdk, &package);
    project.write("node_modules/@vm/sdk/tooling/main.js",
        "import { writeFileSync } from 'node:fs'; writeFileSync(new URL('ran', import.meta.url), 'ran');\n");
    let run = check(&machine, &project.dir);
    assert!(!sdk.join("tooling/ran").exists(), "{}", run.describe());
    let message = run.json_error(1, "sdk-incompatible");
    assert!(message.contains("vibe sdk update"), "{message}");
    let words = check_in_words(&machine, &project.dir).text_error(1);
    assert!(words.contains("vibe sdk update"), "{words}");
}

fn failure(run: &Run) -> String {
    let body = run.expect_code(1).json();
    assert_ne!(body["ok"], true);
    assert!(
        body["error"]["reason"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "{body}"
    );
    let message = body["error"]["message"].as_str().unwrap();
    assert!(!message.trim().is_empty());
    message.to_owned()
}

#[test]
fn a_non_project_is_refused_even_with_a_package_json() {
    let machine = Machine::new();
    write_package(&machine.cwd(), &json!({"dependencies": {}}));
    let before = Tree::of(&machine.cwd());
    machine.run(UPDATE).json_error(1, "not-a-project");
    assert!(before.differences(&Tree::of(&machine.cwd())).is_empty());
}

/// A successful stand-in makes a refusal after npm started observable.
fn refused_before_npm(machine: &Machine) {
    let bin = stand_ins(
        &machine.root().join("bin"),
        &[("npm", "echo ran > npm-ran")],
    );
    let before = Tree::of(machine.root());
    let run = machine.run_with_env(UPDATE, &[("PATH", bin.to_str().unwrap())]);
    failure(&run);
    assert_eq!(
        before.differences(&Tree::of(machine.root())),
        Vec::<String>::new()
    );
}

#[test]
fn malformed_package_metadata_is_not_replaced() {
    let machine = Machine::new();
    new_project(&machine, "board", &machine.cwd());
    fs::remove_dir_all(machine.cwd().join(PACKAGES)).unwrap();
    for invalid in ["{", "[]", r#"{"dependencies":"wrong"}"#] {
        fs::write(machine.cwd().join("package.json"), invalid).unwrap();
        refused_before_npm(&machine);
    }
}

#[test]
fn links_at_each_step_of_the_tarball_destination_are_refused_without_writing_through_them() {
    for relative in [".vibe", PACKAGES, &tarball_path(&sdk_version())] {
        let machine = Machine::new();
        new_project(&machine, "board", &machine.cwd());
        let path = machine.cwd().join(relative);
        let outside = machine.root().join("outside");
        if path.is_dir() {
            fs::remove_dir_all(&path).unwrap();
            fs::create_dir(&outside).unwrap();
        } else {
            if path.exists() {
                fs::remove_file(&path).unwrap();
            }
            fs::write(&outside, "keep").unwrap();
        }
        symlink(outside, path).unwrap();
        refused_before_npm(&machine);
    }
}

#[test]
fn an_npm_failure_is_not_success_and_says_how_to_retry() {
    let machine = Machine::new();
    new_project(&machine, "board", &machine.cwd());
    let bin = stand_ins(
        &machine.root().join("bin"),
        &[("npm", "echo ran > npm-ran\nexit 17")],
    );
    let run = machine.run_with_env(UPDATE, &[("PATH", bin.to_str().unwrap())]);
    let message = failure(&run);
    assert!(machine.cwd().join("npm-ran").exists(), "{}", run.describe());
    assert!(
        message.contains("vibe sdk update") || message.contains("npm install"),
        "{message}"
    );
}

#[test]
fn npm_exiting_zero_without_installing_is_not_an_update() {
    let machine = Machine::new();
    new_project(&machine, "board", &machine.cwd());
    let bin = stand_ins(
        &machine.root().join("bin"),
        &[("npm", "echo ran > npm-ran\nexit 0")],
    );
    let run = machine.run_with_env(UPDATE, &[("PATH", bin.to_str().unwrap())]);
    failure(&run);
    assert!(machine.cwd().join("npm-ran").exists(), "{}", run.describe());
    assert!(!machine.cwd().join(SDK).exists());
}

#[test]
fn timeout_stops_npm_and_its_child() {
    let machine = Machine::new();
    new_project(&machine, "board", &machine.cwd());
    let bin = stand_ins(
        &machine.root().join("bin"),
        &[(
            "npm",
            "echo $$ > pids\n/bin/sleep 60 &\necho $! >> pids\nwait",
        )],
    );
    let env = [("PATH", bin.to_str().unwrap())];
    let pids = machine.cwd().join("pids");
    let _cleanup = KillOnDrop(pids.clone());
    let args = |seconds| ["sdk", "update", "--timeout", seconds, "--json"];
    for invalid in ["0", "3601"] {
        machine.run_with_env(&args(invalid), &env).expect_code(2);
        assert!(!pids.exists());
    }
    let run = machine.run_into_files(&args("1"), &env, Duration::from_secs(15));
    failure(&run);
    assert!(run.elapsed < Duration::from_secs(10), "{}", run.describe());
    let started = pids_in(&pids);
    assert_eq!(started.len(), 2, "{}", run.describe());
    assert!(still_running_after(&started, Duration::from_secs(1)).is_empty());
}
