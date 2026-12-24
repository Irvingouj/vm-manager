//! `scripts/gate.sh`'s closing lines (CONTRACT.md, "The first release: The
//! scripts that make it"): when it went on past a failing step
//! (`--no-fail-fast`), it says at its end which failed, a line `== gate: npm
//! test failed` and a line `== gate: cargo test failed`, each only when that
//! step failed; its exit code is 0 only when every step passed.
//!
//! Driven as `release_gate_hosted.rs` drives `gate-hosted.sh`: the real
//! script with `cargo` and `npm` stand-ins first on the `PATH`.

use std::time::Duration;

use blackbox::release::{GateStandIns, Rule};

const GATE_TIMEOUT: Duration = Duration::from_secs(60);
const NPM_FAILED: &str = "== gate: npm test failed";
const CARGO_FAILED: &str = "== gate: cargo test failed";

#[test]
fn the_locked_workspace_and_each_native_executable_get_separate_scopes() {
    let stand_ins = GateStandIns::new(&[], &[]);
    stand_ins
        .run_with(
            "gate.sh",
            &["--no-fail-fast", "--offline"],
            GATE_TIMEOUT,
            &[("VIBE_TEST_SCOPE_CAP", "892M")],
        )
        .expect_ok();
    stand_ins.assert_scopes(1, 2);
    let calls = stand_ins.calls("cargo");
    let test = calls.iter().find(|line| line.starts_with("test ")).unwrap();
    let mut args: Vec<_> = test.split_whitespace().collect();
    args.sort();
    assert_eq!(
        args,
        [
            "--locked",
            "--no-fail-fast",
            "--offline",
            "--workspace",
            "test"
        ]
    );
}

#[test]
fn a_refused_workspace_or_executable_scope_never_falls_back() {
    for (denied, tests) in [("test --workspace", 0), ("bin/first", 1)] {
        let stand_ins = GateStandIns::new(&[], &[]);
        let ran = stand_ins.run_with(
            "gate.sh",
            &["--no-fail-fast"],
            GATE_TIMEOUT,
            &[("DENY_SCOPE_FOR", denied)],
        );
        assert!(ran.code.is_some_and(|code| code != 0), "{}", ran.describe());
        assert!(ran.said().contains("scope refused"), "{}", ran.describe());
        assert!(ran.said().contains(CARGO_FAILED), "{}", ran.describe());
        stand_ins.assert_scopes(tests, 0);
    }
}

#[test]
fn missing_systemd_run_stops_before_cargo_test() {
    let stand_ins = GateStandIns::new(&[], &[]);
    let bin = stand_ins.bin();
    std::fs::remove_file(bin.join("systemd-run")).unwrap();
    for name in [
        "bash", "sh", "dirname", "basename", "cat", "sed", "awk", "grep", "tr", "cut", "head",
        "tail", "sort", "uname", "mktemp", "rm", "tee", "env", "readlink", "realpath", "chmod",
        "mkdir", "timeout",
    ] {
        std::os::unix::fs::symlink(format!("/usr/bin/{name}"), bin.join(name)).unwrap();
    }
    let ran = stand_ins.run_with(
        "gate.sh",
        &[],
        GATE_TIMEOUT,
        &[("PATH", bin.to_str().unwrap())],
    );
    assert!(ran.code.is_some_and(|code| code != 0), "{}", ran.describe());
    assert!(ran.said().contains("systemd-run"), "{}", ran.describe());
    stand_ins.assert_scopes(0, 0);
}

#[test]
fn an_infinite_scope_cap_is_refused_before_cargo_test() {
    let stand_ins = GateStandIns::new(&[], &[]);
    let ran = stand_ins.run_with(
        "gate.sh",
        &[],
        GATE_TIMEOUT,
        &[("VIBE_TEST_SCOPE_CAP", "infinity")],
    );
    assert!(ran.code.is_some_and(|code| code != 0), "{}", ran.describe());
    assert!(
        ran.said().contains("VIBE_TEST_SCOPE_CAP"),
        "{}",
        ran.describe()
    );
    assert!(
        !stand_ins
            .calls("cargo")
            .iter()
            .any(|c| c.starts_with("test "))
    );
}

#[test]
fn targeted_tests_use_the_requested_threads_and_report_the_limit_on_failure() {
    for denied in ["never-match", "release_gate_steps"] {
        let stand_ins = GateStandIns::new(&[], &[]);
        let home = blackbox::release::Folder::new("capped-home");
        let ran = stand_ins.run_with(
            "test-capped.sh",
            &["release_gate_steps"],
            GATE_TIMEOUT,
            &[
                ("HOME", home.path().to_str().unwrap()),
                ("CARGO_BUILD_JOBS", "3"),
                ("VIBE_TEST_THREADS", "2"),
                ("VIBE_TEST_SCOPE_CAP", "892M"),
                ("FAIL_FIRST_TEST", "yes"),
                ("DENY_SCOPE_FOR", denied),
            ],
        );
        assert!(ran.code.is_some_and(|code| code != 0), "{}", ran.describe());
        assert!(ran.said().contains("limit 892M"), "{}", ran.describe());
        if denied == "release_gate_steps" {
            assert!(ran.said().contains("scope refused"), "{}", ran.describe());
            stand_ins.assert_scopes(0, 0);
        } else {
            stand_ins.assert_scopes(1, 0);
            let calls = stand_ins.calls("cargo");
            assert!(
                calls.iter().any(|call| {
                    call.starts_with("test ")
                        && !call.contains("--no-run")
                        && call.contains("--test release_gate_steps")
                        && call.split_whitespace().any(|arg| arg == "--test-threads=2")
                }),
                "{calls:?}"
            );
        }
    }
}

#[test]
fn with_no_fail_fast_the_gate_says_at_its_end_which_of_npm_test_and_cargo_test_failed() {
    let cargo_fails = || {
        vec![Rule::new(
            "test --workspace",
            101,
            "error: test failed, to rerun pass `-p blackbox --test a`\n",
        )]
    };
    let npm_fails = || vec![Rule::new("test", 1, "npm test failed\n")];
    for (cargo, npm, npm_failed, cargo_failed) in [
        (vec![], vec![], false, false),
        (vec![], npm_fails(), true, false),
        (cargo_fails(), vec![], false, true),
        (cargo_fails(), npm_fails(), true, true),
    ] {
        let stand_ins = GateStandIns::new(&cargo, &npm);
        let ran = stand_ins.run("gate.sh", &["--no-fail-fast"], GATE_TIMEOUT);
        let case = format!("npm test failing: {npm_failed}, cargo test failing: {cargo_failed}");
        assert_eq!(
            ran.code == Some(0),
            !npm_failed && !cargo_failed,
            "expected the exit code to be 0 only when every step passed ({case})\n{}",
            ran.describe()
        );
        assert!(
            stand_ins
                .calls("cargo")
                .iter()
                .any(|c| c.starts_with("test --workspace")),
            "expected cargo test run whatever npm's tests did, with --no-fail-fast ({case})"
        );
        let lines: Vec<&str> = ran.stdout.lines().chain(ran.stderr.lines()).collect();
        for (line, failed) in [(NPM_FAILED, npm_failed), (CARGO_FAILED, cargo_failed)] {
            assert_eq!(
                lines.iter().any(|l| l.trim_end() == line),
                failed,
                "expected the line {line:?} {} ({case})\n{}",
                if failed {
                    "at the gate's end"
                } else {
                    "not printed"
                },
                ran.describe()
            );
        }
        // At its end: in the stream that has a closing line, nothing but
        // closing lines after it.
        for stream in [&ran.stdout, &ran.stderr] {
            let kept: Vec<&str> = stream.lines().filter(|l| !l.trim().is_empty()).collect();
            if let Some(first) = kept
                .iter()
                .position(|l| l.starts_with("== gate:") && l.ends_with("failed"))
            {
                assert!(
                    kept[first..].iter().all(|l| l.starts_with("== gate:")),
                    "expected the closing lines at the gate's end ({case}); after the first come {:?}",
                    &kept[first..]
                );
            }
        }
    }
}
