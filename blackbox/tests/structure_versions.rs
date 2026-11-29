//! A version that is written in more than one file is the same in each:
//! Rust's (the toolchain file, the image's build stage, the workspace's
//! `rust-version`) and Postgres's major (the image Compose starts, the one
//! the local run downloads, the one the harness downloads, the statement
//! parser's). Nothing else says they agree until something is built with
//! the wrong one.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: a failed expectation is a failing test"
)]

use std::fs;
use std::path::Path;

fn read(path: &str) -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    fs::read_to_string(root.join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// What follows `before` on the first line of `path` that has it, up to
/// the first character that is not of a version (a digit or a dot).
fn version_after(path: &str, before: &str) -> String {
    let text = read(path);
    let line = text
        .lines()
        .find(|line| line.contains(before))
        .unwrap_or_else(|| panic!("{path}: no line with {before:?}"));
    let rest = line.split_once(before).unwrap().1;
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
    let toolchain = version_after("rust-toolchain.toml", "channel = \"");
    let image = version_after("Dockerfile", "FROM rust:");
    assert_eq!(
        image, toolchain,
        "the Dockerfile builds with Rust {image}, rust-toolchain.toml pins {toolchain}"
    );
    let least = version_after("Cargo.toml", "rust-version = \"");
    assert!(
        toolchain == least || toolchain.starts_with(&format!("{least}.")),
        "the workspace's rust-version {least} is not the pinned toolchain's {toolchain}"
    );
}

#[test]
fn postgres_is_one_major_version() {
    let compose = version_after("deploy/compose.yaml", "image: postgres:");
    let local = version_after(
        "crates/vibe/src/tool/local/download.rs",
        "const VERSION: &str = \"",
    );
    let parser = version_after("Cargo.toml", "pg_query = \"");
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
