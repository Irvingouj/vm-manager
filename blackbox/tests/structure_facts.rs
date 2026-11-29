//! A fact that is written in more than one file is the same in each. These
//! are the ones no build ties together: the program is Rust, the SDK's
//! tooling is JavaScript, a fixture project is a folder of plain files, and
//! the release's image is named in a workflow, a script and the harness.
//!
//! - The names no Application may take: `crates/vibe/src/origin.rs` and the
//!   SDK's check of a Manifest (`sdk/tooling/manifest.js`), which refuses
//!   before the API would.
//! - The `tsconfig.json` a new project is given (`crates/vibe/template/`)
//!   and the copies the fixture projects carry: the fixtures stand for what
//!   `vibe new` writes, so they are held to it.
//! - The exact versions of the tools the npm workspace pins, one each
//!   wherever a `package.json` pins one exactly.
//! - The image a release publishes.
//!
//! Files only: nothing is built or started.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice,
    reason = "test code: a failed expectation is a failing test"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn read(path: &str) -> String {
    fs::read_to_string(root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// The texts between double quotes in `text`.
fn quoted(text: &str) -> Vec<String> {
    text.split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

/// The first line of `path` that has `mark`.
fn line_with(path: &str, mark: &str) -> String {
    read(path)
        .lines()
        .find(|line| line.contains(mark))
        .unwrap_or_else(|| panic!("{path}: no line with {mark:?}"))
        .to_owned()
}

/// The files named `name` under `folder`, outside what is installed or
/// built.
fn files_named(folder: &Path, name: &str, into: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let last = path.file_name().unwrap().to_str().unwrap().to_owned();
        if path.is_dir() {
            if last != "node_modules" && last != "target" && !last.starts_with('.') {
                files_named(&path, name, into);
            }
        } else if last == name {
            into.push(path);
        }
    }
}

#[test]
fn the_sdk_reserves_the_names_the_program_reserves() {
    let origin = read("crates/vibe/src/origin.rs");
    // `pub const API_NAME: &str = "api";` and its like, by name.
    let named: BTreeMap<&str, String> = origin
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("pub const ")?;
            let (name, value) = rest.split_once(": &str = ")?;
            Some((name, quoted(value).into_iter().next()?))
        })
        .collect();
    let list = line_with("crates/vibe/src/origin.rs", "pub const RESERVED_NAMES");
    let list = &list[list.find("= [").unwrap() + 3..list.rfind(']').unwrap()];
    let program: BTreeSet<String> = list
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| match part.strip_prefix('"') {
            Some(text) => text.trim_end_matches('"').to_owned(),
            None => named
                .get(part)
                .unwrap_or_else(|| panic!("origin.rs: {part} is not a text constant"))
                .clone(),
        })
        .collect();
    let sdk: BTreeSet<String> = quoted(&line_with(
        "sdk/tooling/manifest.js",
        "const RESERVED = new Set(",
    ))
    .into_iter()
    .collect();
    assert!(
        program.len() >= 3,
        "origin.rs: the reserved names were not read: {program:?}"
    );
    assert_eq!(
        program, sdk,
        "the names no Application may take differ between crates/vibe/src/origin.rs (left) \
         and sdk/tooling/manifest.js (right): `vibe check` and the API would disagree about \
         a name. Change both."
    );
}

#[test]
fn a_fixture_project_has_the_tsconfig_a_new_project_is_given() {
    let given = read("crates/vibe/template/tsconfig.json");
    let mut copies = Vec::new();
    files_named(
        &root().join("blackbox/fixtures"),
        "tsconfig.json",
        &mut copies,
    );
    files_named(
        &root().join("blackbox/sdk-types/projects"),
        "tsconfig.json",
        &mut copies,
    );
    assert!(
        copies.len() >= 5,
        "the fixture projects were not found: {copies:?}"
    );
    let differing: Vec<_> = copies
        .iter()
        .filter(|path| fs::read_to_string(path).unwrap() != given)
        .collect();
    assert!(
        differing.is_empty(),
        "these fixture projects' tsconfig.json is not the one `vibe new` writes \
         (crates/vibe/template/tsconfig.json): {differing:?}. A fixture stands for a real \
         project: when the template's file changes, copy it to each."
    );
}

#[test]
fn a_tool_pinned_exactly_is_one_version_everywhere() {
    let mut manifests = Vec::new();
    for folder in ["sdk", "blackbox"] {
        files_named(&root().join(folder), "package.json", &mut manifests);
    }
    let mut pins: BTreeMap<&str, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    for manifest in &manifests {
        let text = fs::read_to_string(manifest).unwrap();
        for tool in ["drizzle-orm", "esbuild", "typescript"] {
            let mark = format!("\"{tool}\": \"");
            let Some(at) = text.find(&mark) else { continue };
            let version: String = text[at + mark.len()..]
                .chars()
                .take_while(|c| *c != '"')
                .collect();
            // A range (the SDK's peer dependence) is not a pin.
            if version.chars().all(|c| c.is_ascii_digit() || c == '.') {
                let shown = manifest.strip_prefix(root()).unwrap().display().to_string();
                pins.entry(tool)
                    .or_default()
                    .entry(version)
                    .or_default()
                    .push(shown);
            }
        }
    }
    assert_eq!(pins.len(), 3, "the pins were not found: {pins:?}");
    for (tool, versions) in &pins {
        assert_eq!(
            versions.len(),
            1,
            "{tool} is pinned at more than one version: {versions:?}. One version, in every \
             package.json and in package-lock.json."
        );
    }
}

#[test]
fn the_released_image_has_one_name() {
    let after = |path: &str, mark: &str| {
        let line = line_with(path, mark);
        let rest = line.split_once(mark).unwrap().1;
        rest.trim()
            .trim_matches('"')
            .trim_end_matches("\";")
            .to_owned()
    };
    let workflow = after(".github/workflows/release.yml", "      IMAGE: ");
    let script = after("scripts/release-check.sh", "image=");
    let harness = after("blackbox/src/release.rs", "pub const IMAGE: &str = ");
    assert!(
        workflow.contains('/'),
        "the workflow's image was not read: {workflow:?}"
    );
    assert_eq!(
        (workflow.as_str(), workflow.as_str()),
        (script.as_str(), harness.as_str()),
        "the image's name differs between .github/workflows/release.yml ({workflow}), \
         scripts/release-check.sh ({script}) and blackbox/src/release.rs ({harness})"
    );
}

#[test]
fn the_released_tool_has_one_list_of_targets() {
    // `            target: x86_64-unknown-linux-gnu` in the workflow's matrix.
    let workflow: BTreeSet<String> = read(".github/workflows/release.yml")
        .lines()
        .filter_map(|line| line.trim().strip_prefix("target: "))
        .map(|target| target.trim().to_owned())
        .collect();
    // `for target in x86_64-unknown-linux-gnu aarch64-apple-darwin; do`.
    let script: BTreeSet<String> = line_with("scripts/release-check.sh", "for target in ")
        .split_once("for target in ")
        .unwrap()
        .1
        .trim_end_matches("; do")
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    assert!(
        workflow.len() >= 2 && workflow.iter().all(|t| t.contains('-')),
        "the workflow's targets were not read: {workflow:?}"
    );
    assert_eq!(
        workflow, script,
        "the tool's targets differ between .github/workflows/release.yml ({workflow:?}) and \
         scripts/release-check.sh ({script:?}): make the two lists the same"
    );
}
