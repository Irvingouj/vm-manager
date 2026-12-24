//! Exercise the ignored-test launcher with fake Cargo, Docker and systemd.

use std::time::Duration;

use blackbox::release::{GateStandIns, names_in, repository_root};

const TIMEOUT: Duration = Duration::from_secs(60);

#[test]
fn install_targets_run_alone_with_the_built_image_and_continue_only_when_asked() {
    let targets: Vec<_> = names_in(&repository_root().join("blackbox/tests"))
        .into_iter()
        .filter(|name| name.starts_with("install_") && name.ends_with(".rs"))
        .map(|name| name.trim_end_matches(".rs").to_owned())
        .collect();
    assert!(targets.len() > 1);
    for (args, fail, count) in [
        (&["--offline"][..], "no", targets.len()),
        (&["--offline"][..], "yes", 1),
        (&["--offline", "--no-fail-fast"][..], "yes", targets.len()),
    ] {
        let stand_ins = GateStandIns::new(&[], &[]);
        let ran = stand_ins.run_with(
            "install-gate.sh",
            args,
            TIMEOUT,
            &[("FAIL_FIRST_TEST", fail)],
        );
        assert!(ran.code.is_some(), "{}", ran.describe());
        assert_eq!(ran.ok(), fail == "no", "{}", ran.describe());
        stand_ins.assert_scopes(count, 0);
        let docker = stand_ins.calls("docker");
        let images = stand_ins.calls("image");
        assert_eq!(images.len(), count);
        for image in images {
            assert!(
                !image.is_empty()
                    && docker
                        .iter()
                        .any(|call| call.contains("build") && call.contains(&image)),
                "{image:?} not built by {docker:?}"
            );
        }
        let mut seen = Vec::new();
        for call in stand_ins
            .calls("cargo")
            .iter()
            .filter(|call| call.starts_with("test "))
        {
            let (cargo, harness) = call.split_once(" -- ").unwrap();
            let mut flags: Vec<_> = harness.split_whitespace().collect();
            flags.sort();
            assert_eq!(flags, ["--ignored", "--test-threads=1"]);
            let words: Vec<_> = cargo.split_whitespace().collect();
            for flag in ["--locked", "--offline"] {
                assert!(words.contains(&flag), "{call}");
            }
            assert!(
                words.windows(2).any(|pair| pair == ["-p", "blackbox"]),
                "{call}"
            );
            let files: Vec<_> = words
                .windows(2)
                .filter(|pair| pair[0] == "--test")
                .collect();
            assert_eq!(files.len(), 1, "{call}");
            seen.push(files[0][1].to_owned());
        }
        seen.sort();
        if count == 1 {
            assert!(targets.contains(&seen[0]));
        } else {
            assert_eq!(seen, targets);
        }
    }
}

#[test]
fn a_refused_install_scope_stops_before_the_ignored_tests() {
    let stand_ins = GateStandIns::new(&[], &[]);
    let ran = stand_ins.run_with(
        "install-gate.sh",
        &[],
        TIMEOUT,
        &[("DENY_SCOPE_FOR", "install_")],
    );
    assert!(ran.code.is_some_and(|code| code != 0), "{}", ran.describe());
    assert!(ran.said().contains("scope refused"), "{}", ran.describe());
    stand_ins.assert_scopes(0, 0);
}
