//! Installing hosted Git: checks that need neither Docker nor an image.
use std::collections::BTreeSet;

use blackbox::release::read_repository_file;
use yaml_rust2::Yaml;
#[path = "support/yaml.rs"]
mod yaml;
use yaml::yaml_of;

const ROOT: &str = "/var/lib/vibe/git-data";

#[test]
fn image_build_checks_that_git_supports_the_option_required_since_2_45() {
    let dockerfile = read_repository_file("Dockerfile").replace("\\\n", " ");
    assert!(
        dockerfile.lines().map(str::trim).any(|line| {
            let command = line.split('#').next().unwrap();
            line.starts_with("RUN ")
                && command
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .windows(2)
                    .any(|args| {
                        matches!(args[0], "git" | "/usr/bin/git") && args[1] == "--no-lazy-fetch"
                    })
        }),
        "exercise Git 2.45's --no-lazy-fetch in the image build"
    );
}

fn source_approval(path: &str) {
    let text = read_repository_file(path)
        .to_lowercase()
        .replace(['`', '*'], "")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let passages: Vec<_> = text
        .match_indices("--allow-source-upload")
        .map(|(at, _)| {
            let start = text.ceil_char_boundary(at.saturating_sub(900));
            let end = text.floor_char_boundary((at + 900).min(text.len()));
            text.get(start..end).expect("bounded UTF-8 passage")
        })
        .collect();
    for alternatives in [
        "--allow-source-upload",
        "--confirm-source",
        "commit",
        "create-",
        "builder",
        "approv|consent|permission|ask|confirm",
        "history",
        "deleted|removed",
        "outside|sibling|other director|other folder|beyond the project",
        "installation",
        "application",
        "contributor",
        "--allow-data-loss",
        "separate|independent|neither|does not|doesn't|distinct|both approvals",
    ] {
        assert!(
            passages
                .iter()
                .any(|passage| alternatives.split('|').any(|word| passage.contains(word))),
            "{path}: explain {alternatives} alongside source approval"
        );
    }
}

#[test]
fn starter_explains_what_the_builder_approves() {
    source_approval("crates/vibe/template/AGENTS.md");
}

#[test]
fn first_deployment_explains_what_the_builder_approves() {
    source_approval("docs/getting-started.md");
}

#[test]
fn command_reference_explains_what_the_builder_approves() {
    source_approval("site/content/commands.md");
}

#[test]
fn runtime_supplies_git_and_prlimit_to_the_numeric_user() {
    let dockerfile = read_repository_file("Dockerfile").replace("\\\n", " ");
    let mut runtime = Vec::new();
    for line in dockerfile.lines().map(str::trim) {
        match line.split_whitespace().next() {
            Some("FROM") => runtime.clear(),
            Some("COPY" | "RUN" | "USER") => runtime.push(line),
            _ => (),
        }
    }
    assert_eq!(
        runtime.iter().rev().find_map(|l| l.strip_prefix("USER ")),
        Some("65532:65532")
    );
    for binary in ["/usr/bin/git", "/usr/bin/prlimit"] {
        assert!(
            runtime.iter().any(|line| line
                .split_whitespace()
                .any(|w| w.trim_matches(['"', '\'', ',']) == binary)),
            "expected {binary} in the runtime image"
        );
    }
}

fn for_loop_header(line: &str) -> Option<(&str, Vec<&str>)> {
    let rest = line.strip_prefix("for ")?;
    let (var, tail) = rest.split_once(" in ")?;
    let items = tail.strip_suffix("; do")?.trim();
    Some((var.trim(), items.split_whitespace().collect()))
}

fn copyright_pairs_in(line: &str, pairs: &mut BTreeSet<(String, String)>) {
    for command in line.split(';') {
        let words: Vec<&str> = command
            .split_whitespace()
            .map(|word| word.trim_matches(['"', '\'', ',', ';']))
            .filter(|word| !word.is_empty())
            .collect();
        if !words
            .iter()
            .any(|word| matches!(*word, "install" | "cp" | "mv"))
        {
            continue;
        }
        let copyrights: Vec<&str> = words
            .iter()
            .copied()
            .filter(|word| word.starts_with('/') && word.ends_with("/copyright"))
            .collect();
        let source = copyrights
            .iter()
            .copied()
            .find(|word| !word.starts_with("/runtime/"));
        let destination = copyrights
            .iter()
            .copied()
            .find(|word| word.starts_with("/runtime/"));
        if let (Some(source), Some(destination)) = (source, destination) {
            pairs.insert((source.to_owned(), destination.to_owned()));
        }
    }
}

fn dockerfile_copyright_pairs(dockerfile: &str) -> BTreeSet<(String, String)> {
    let lines: Vec<&str> = dockerfile.lines().map(str::trim).collect();
    let mut pairs = BTreeSet::new();
    let mut at = 0usize;
    while at < lines.len() {
        let line = lines[at];
        if let Some((variable, items)) = for_loop_header(line) {
            let mut depth = 1usize;
            let mut body = Vec::new();
            let mut end = at + 1;
            while end < lines.len() {
                let inner = lines[end];
                if for_loop_header(inner).is_some() {
                    depth += 1;
                    body.push(inner);
                } else if inner == "done" {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                    body.push(inner);
                } else {
                    body.push(inner);
                }
                end += 1;
            }
            for item in items {
                for statement in &body {
                    let substituted = statement
                        .replace(&format!("${{{variable}}}"), item)
                        .replace(&format!("${variable}"), item);
                    copyright_pairs_in(&substituted, &mut pairs);
                }
            }
            at = end.saturating_add(1);
            continue;
        }
        if !line.starts_with('#') {
            copyright_pairs_in(line, &mut pairs);
        }
        at += 1;
    }
    pairs
}

#[test]
fn runtime_packages_each_added_debian_packages_own_copyright_file() {
    let dockerfile = read_repository_file("Dockerfile");
    let pairs = dockerfile_copyright_pairs(&dockerfile);
    let packages = [
        "git",
        "util-linux",
        "libpcre2-8-0",
        "zlib1g",
        "libsmartcols1",
    ];
    let expected = |package: &str| -> (String, String) {
        (
            format!("/usr/share/doc/{package}/copyright"),
            format!("/runtime/usr/share/doc/{package}/copyright"),
        )
    };
    let wrong_sources: Vec<&(String, String)> = pairs
        .iter()
        .filter(|(source, destination)| {
            let Some(package) = packages
                .iter()
                .copied()
                .find(|package| destination == &expected(package).1)
            else {
                return false;
            };
            source != &expected(package).0
        })
        .collect();
    assert!(
        wrong_sources.is_empty(),
        "expected each added Debian package's copyright to be packaged from its own /usr/share/doc/<package>/copyright, not another package's file; wrong-source pairs: {wrong_sources:?}; all packaged copyright pairs: {pairs:?}"
    );
    let missing: Vec<&str> = packages
        .iter()
        .copied()
        .filter(|package| {
            let (source, destination) = expected(package);
            !pairs.contains(&(source, destination))
        })
        .collect();
    assert!(
        missing.is_empty(),
        "expected the Dockerfile to package each added Debian package's own /usr/share/doc/<package>/copyright to /runtime/usr/share/doc/<package>/copyright; missing: {missing:?}; packaged copyright pairs: {pairs:?}"
    );
}

#[test]
fn compose_separates_durable_git_from_storage_and_scratch() {
    let base = yaml_of("deploy/compose.yaml");
    let service = &base["services"]["vibe"];
    assert!(
        !base["volumes"]["git-data"].is_badvalue(),
        "declare git-data"
    );
    let mounts = service["volumes"].as_vec().unwrap();
    assert_eq!(mounts.len(), 3);
    assert!(mounts.iter().any(|m| match m {
        Yaml::String(s) => s == &format!("git-data:{ROOT}") || s == &format!("git-data:{ROOT}:rw"),
        _ =>
            m["type"].as_str() == Some("volume")
                && m["source"].as_str() == Some("git-data")
                && m["target"].as_str() == Some(ROOT)
                && m["read_only"].as_bool() != Some(true),
    }));
    for (key, value) in [("XDG_DATA_HOME", ROOT), ("TMPDIR", "/tmp")] {
        let env = &service["environment"];
        assert!(
            env[key].as_str() == Some(value)
                || env
                    .as_vec()
                    .is_some_and(|v| v.contains(&Yaml::String(format!("{key}={value}")))),
            "expected {key}={value}"
        );
    }
    assert_eq!(service["read_only"].as_bool(), Some(true));
    assert!(
        service["cap_drop"]
            .as_vec()
            .unwrap()
            .iter()
            .any(|v| v.as_str().is_some_and(|s| s.eq_ignore_ascii_case("all")))
    );
    assert!(
        service["security_opt"]
            .as_vec()
            .unwrap()
            .iter()
            .any(|v| matches!(
                v.as_str(),
                Some("no-new-privileges:true" | "no-new-privileges=true" | "no-new-privileges")
            ))
    );
    assert!(service["user"].is_badvalue() || service["user"].as_str() == Some("65532:65532"));
}

#[test]
fn tmpdir_is_private_bounded_and_hardened() {
    let base = yaml_of("deploy/compose.yaml");
    let tmp = &base["services"]["vibe"]["tmpfs"];
    let spec = match tmp {
        Yaml::Array(items) => {
            assert_eq!(items.len(), 1);
            &items[0]
        }
        _ => tmp,
    };
    let options = spec
        .as_str()
        .and_then(|s| s.strip_prefix("/tmp:"))
        .expect("mount /tmp as tmpfs");
    blackbox::install::assert_git_tmpfs(options);
}

#[test]
fn overlays_keep_git_data_and_the_base_hardening() {
    for path in [
        "deploy/compose.own-postgres.yaml",
        "deploy/compose.own-tls.yaml",
        "deploy/compose.own-proxy.yaml",
    ] {
        let overlay = yaml_of(path);
        let service = &overlay["services"]["vibe"];
        for key in [
            "tmpfs",
            "read_only",
            "user",
            "cap_add",
            "cap_drop",
            "security_opt",
        ] {
            assert!(service[key].is_badvalue(), "{path} overrides {key}");
        }
        let text = read_repository_file(path);
        for raw in text.lines() {
            let line = raw.split('#').next().unwrap().trim();
            // An override may explicitly retain just the named Git volume
            // when dropping bundled Postgres. A reset discards it entirely.
            if raw.starts_with("volumes: !override") {
                assert!(
                    overlay["volumes"]["git-data"].as_hash().is_some()
                        || overlay["volumes"]["git-data"] == Yaml::Null
                );
                continue;
            }
            assert!(
                !line.contains("XDG_DATA_HOME")
                    && !line.contains("TMPDIR")
                    && !line.contains(ROOT)
                    && !line.starts_with("git-data: !reset")
                    && !line.starts_with("volumes: !")
                    && !line.starts_with("environment: !"),
                "{path} replaces Git settings"
            );
        }
    }
}

#[test]
fn backup_instructions_cover_a_consistent_restore_and_external_ownership() {
    let readme = read_repository_file("deploy/README.md").to_lowercase();
    let section = readme
        .split("\n## ")
        .find(|s| {
            s.starts_with("backing up and restoring")
                && s.contains("git-data")
                && s.contains("pending")
        })
        .expect("document a whole git-data backup including pending")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    for alternatives in [
        "stop",
        "writer|writes|writing",
        "whole|entire|all of",
        "external repositor|external git|externally hosted",
        "postgres",
        "same point|same time|together|same snapshot",
        "hidden|dotfile",
        "identity",
        "owner|uid",
        "permission|mode",
        "ref",
        "histor|older|previous",
        "pack",
        "index|indices|.idx",
        "hard link|hardlink|hard-link",
        "restore",
        "before start|before restart|before running|before bringing",
        "external",
        "administrator|admin's",
    ] {
        assert!(
            alternatives.split('|').any(|word| section.contains(word)),
            "Git backup instructions missing {alternatives}"
        );
    }
}
