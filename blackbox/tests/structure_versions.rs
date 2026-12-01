//! A version that is written in more than one file is the same in each:
//! Rust's (the toolchain file, the image's build stage, the workspace's
//! `rust-version`) and Postgres's major (the image Compose starts, the one
//! the local run downloads, the one the harness downloads, the statement
//! parser's). Nothing else says they agree until something is built with
//! the wrong one.

mod support;
use support::read;

#[path = "support/manifest.rs"]
mod manifest;

/// What follows `before` on the first line of `path` that has it, up to
/// the first character that is not of a version (a digit or a dot).
fn version_after(path: &str, before: &str) -> String {
    let text = read(path);
    let line = text
        .lines()
        .find(|line| line.contains(before))
        .unwrap_or_else(|| panic!("{path}: no line with {before:?}"));
    // A pin (`"=18.1.0"`) has the version after its `=`.
    let rest = line.split_once(before).unwrap().1.trim_start_matches('=');
    let version: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    assert!(!version.is_empty(), "{path}: no version after {before:?}");
    version
}

fn major(version: &str) -> &str {
    version.split('.').next().unwrap()
}

#[test]
fn rust_is_one_version() {
    let toolchain = manifest::toolchain_channel(&read("rust-toolchain.toml")).unwrap();
    let image = version_after("Dockerfile", "FROM rust:");
    assert_eq!(
        image, toolchain,
        "the Dockerfile builds with Rust {image}, rust-toolchain.toml pins {toolchain}"
    );
    let least = manifest::rust_version(&read("Cargo.toml")).unwrap();
    assert!(
        toolchain == least || toolchain.starts_with(&format!("{least}.")),
        "the workspace's rust-version {least} is not the pinned toolchain's {toolchain}"
    );
}

/// The release tests' `blackbox::release::VERSION` (what the release page
/// and the published files are named by) is the package `vibe`'s version,
/// which `scripts/release-check.sh` holds to the other places that write it.
#[test]
fn the_release_tests_name_the_package_s_version() {
    let package = version_after("crates/vibe/Cargo.toml", "version = \"");
    let tests = version_after("blackbox/src/release.rs", "pub const VERSION: &str = \"");
    assert_eq!(
        tests, package,
        "blackbox/src/release.rs says VERSION {tests}, the package vibe is {package}"
    );
}

/// The page of the tool's commands (`site/content/commands.md`) names the
/// version of the program its help was captured from, which
/// `site/scripts/capture-commands.sh` writes from `vibe --version`: it is
/// the package `vibe`'s, so a release that changes the version captures the
/// page again. `scripts/release-check.sh` says the same before a release.
#[test]
fn the_commands_page_names_the_package_s_version() {
    const MARK: &str = "Every command of the tool `vibe` ";
    assert!(
        read("site/scripts/capture-commands.sh").contains(&format!("{MARK}%s")),
        "site/scripts/capture-commands.sh no longer writes {MARK:?} before the version: \
         change MARK here and in scripts/release-check.sh"
    );
    let package = version_after("crates/vibe/Cargo.toml", "version = \"");
    let page = version_after("site/content/commands.md", MARK);
    assert_eq!(
        page, package,
        "site/content/commands.md was captured from vibe {page}, the package vibe is \
         {package}: run site/scripts/capture-commands.sh <a built vibe> again"
    );
}

#[test]
fn postgres_is_one_major_version() {
    let compose = version_after("deploy/compose.yaml", "image: postgres:");
    let local = version_after(
        "crates/vibe/src/tool/local/download.rs",
        "const VERSION: &str = \"",
    );
    let parser = manifest::workspace_dependency(&read("Cargo.toml"), "pg_query")
        .and_then(|dep| dep.version().map(|v| v.trim_start_matches('=').to_owned()))
        .unwrap();
    let harness = read("blackbox/src/postgres.rs");
    assert_eq!(
        major(&local),
        major(&compose),
        "the local run downloads Postgres {local}, Compose starts postgres:{compose}"
    );
    assert_eq!(
        major(&parser),
        major(&compose),
        "the statement parser is Postgres {parser}'s, Compose starts postgres:{compose}"
    );
    assert!(
        harness.contains(&format!("\"{local}\"")),
        "the harness (blackbox/src/postgres.rs) does not download Postgres {local}, the \
         version the local run downloads"
    );
}
