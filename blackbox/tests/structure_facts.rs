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

mod support;
use support::{read, root};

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

// ---------------------------------------------------------------- the host's words in the SDK
//
// The words the host says to Application code are written in Rust (the
// gateway), and again in the SDK's `index.d.ts`, where Application code is
// typed against them. Nothing ties the two, so these tests do: a word the
// host can say and the types lack makes a correct program not compile (the
// template's own advice once needed a cast for `host-not-listed`); a word the
// types have and the host never says is a branch that never runs.

/// The text of `text` before its tests (`#[cfg(test)]`), where fake words may
/// stand.
fn before_tests(text: &str) -> &str {
    text.split("#[cfg(test)]").next().unwrap()
}

/// Every `const NAME: &str = "value";` of `text`, by name.
fn text_constants(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let (head, value) = line.split_once(": &str = ")?;
            let name = head.split_whitespace().last()?;
            if !head.contains("const ") {
                return None;
            }
            Some((name.to_owned(), quoted(value).into_iter().next()?))
        })
        .collect()
}

/// The words quoted right after each occurrence of `before` in `text` (white
/// space between them allowed).
fn quoted_after(text: &str, before: &str) -> BTreeSet<String> {
    text.split(before)
        .skip(1)
        .filter_map(|rest| {
            let rest = rest.trim_start().strip_prefix('"')?;
            Some(rest.split('"').next()?.to_owned())
        })
        .collect()
}

/// The words that follow `after` inside the `export type NAME = ...;` of
/// `index.d.ts`: its text up to the first empty line.
fn declared_words(name: &str, after: &str) -> BTreeSet<String> {
    let dts = read("sdk/index.d.ts");
    let at = dts
        .find(&format!("export type {name} ="))
        .unwrap_or_else(|| panic!("sdk/index.d.ts: no `export type {name} =`"));
    let body = &dts[at..];
    let end = body
        .find("\n\n")
        .unwrap_or_else(|| panic!("sdk/index.d.ts: {name} does not end"));
    quoted_after(&body[..end], after)
}

/// The gateway's source (the files that make the answers Application code
/// reads) and the runner's host calls, before their tests.
fn answering_sources() -> Vec<(String, String)> {
    let mut files = Vec::new();
    support::rust_files(&root().join("crates/vibe/src/gateway"), &mut files);
    files.push(root().join("crates/vibe/src/runner/host.rs"));
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let text = fs::read_to_string(&path).unwrap();
            (
                path.strip_prefix(root()).unwrap().display().to_string(),
                before_tests(&text).to_owned(),
            )
        })
        .collect()
}

#[test]
fn the_sdk_types_every_reason_the_host_refuses_with_and_no_other() {
    let mut host = BTreeSet::new();
    // `Self::new("not-declared", ...)`, also over two lines.
    let gateway = read("crates/vibe/src/gateway/mod.rs");
    let gateway = before_tests(&gateway);
    host.extend(quoted_after(gateway, "Self::new("));
    // `pub const GRANTS_UNKNOWN: &str = "grants-unknown";` and its like. Not
    // refusals Application code receives: the three the constants' own
    // comments say are the `host-call` record's words (`malformed` and
    // `limit` are `{ error: { kind } }`, `unavailable` is the same).
    const RECORD_ONLY: [&str; 3] = ["MALFORMED", "LIMIT", "UNAVAILABLE"];
    for (name, word) in text_constants(gateway) {
        let public = gateway.contains(&format!("pub const {name}: &str"));
        if public && !RECORD_ONLY.contains(&name.as_str()) {
            host.insert(word);
        }
    }
    // `no-request` is the boundary's.
    let boundary = text_constants(&read("crates/vibe/src/boundary.rs"));
    host.insert(boundary["NO_REQUEST_REASON"].clone());
    // The four of a call to the outside: `const NOT_HTTPS: &str = "not-https";`.
    let fetch = read("crates/vibe/src/gateway/fetch.rs");
    let outbound = text_constants(before_tests(&fetch));
    assert_eq!(
        outbound.len(),
        4,
        "gateway/fetch.rs: the refusal reasons of a call were not read: {outbound:?}"
    );
    host.extend(outbound.into_values());
    assert!(
        host.len() >= 14,
        "the host's refusal reasons were not read: {host:?}"
    );

    let sdk = declared_words("Refusal", "reason:");
    let missing: Vec<_> = host.difference(&sdk).collect();
    let extra: Vec<_> = sdk.difference(&host).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "the refusal reasons differ between the gateway (crates/vibe/src/gateway/mod.rs, \
         boundary.rs, fetch.rs) and `Refusal` in sdk/index.d.ts. The host says, and the types \
         lack: {missing:?}. The types have, and the host never says: {extra:?}. Change \
         both, and blackbox/CONTRACT.md's list of reasons."
    );
}

#[test]
fn the_sdk_types_every_kind_of_failure_the_host_answers_with_and_no_other() {
    let mut host = BTreeSet::new();
    for (file, text) in answering_sources() {
        // `"kind": "unavailable"`, and `"kind": NO_TRANSACTION` through its
        // constant.
        let constants = text_constants(&text);
        host.extend(quoted_after(&text, "\"kind\":"));
        for rest in text.split("\"kind\":").skip(1) {
            let name: String = rest
                .trim_start()
                .chars()
                .take_while(|c| c.is_ascii_uppercase() || *c == '_')
                .collect();
            if !name.is_empty() {
                let word = constants
                    .get(&name)
                    .unwrap_or_else(|| panic!("{file}: \"kind\": {name} is no text constant"));
                host.insert(word.clone());
            }
        }
    }
    assert!(
        host.len() >= 16,
        "the host's kinds of failure were not read: {host:?}"
    );
    let sdk = declared_words("OperationErrorKind", "|");
    let missing: Vec<_> = host.difference(&sdk).collect();
    let extra: Vec<_> = sdk.difference(&host).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "the kinds of failure differ between the gateway (crates/vibe/src/gateway/, \
         runner/host.rs) and `OperationErrorKind` in sdk/index.d.ts. The host says, and the \
         types lack: {missing:?}. The types have, and the host never says: {extra:?}. Change \
         both, and the contract."
    );
}

#[test]
fn the_sdk_types_every_limit_the_host_names_and_no_other() {
    let mut host = BTreeSet::new();
    for (_, text) in answering_sources() {
        // `"limit": "transactions"` and `limit("headers")`.
        host.extend(quoted_after(&text, "\"limit\":"));
        host.extend(quoted_after(
            &text.replace(" limit(", "\u{0}limit("),
            "\u{0}limit(",
        ));
    }
    // `Limit::name` of a statement: `Self::Rows => "rows",`.
    let executor = read("crates/vibe/src/executor/mod.rs");
    let limit = executor
        .split("impl Limit {")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("executor/mod.rs: no `impl Limit`");
    host.extend(quoted_after(limit, "=>"));
    assert!(host.len() >= 8, "the host's limits were not read: {host:?}");
    let sdk = declared_words("LimitWord", "|");
    let missing: Vec<_> = host.difference(&sdk).collect();
    let extra: Vec<_> = sdk.difference(&host).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "the limits differ between the gateway and executor (crates/vibe/src/) and `LimitWord` \
         in sdk/index.d.ts. The host names, and the types lack: {missing:?}. The types have, \
         and the host never names: {extra:?}. Change both, and the contract."
    );
}

#[test]
fn the_sdk_package_ships_its_code_and_not_its_own_checks() {
    // `sdk/package.json`'s `files` names what `npm pack` puts in the package;
    // the SDK's own checks (check.js, the structure it checks against, the
    // tsconfig of its strict check) stay out. A new file of the SDK that is
    // not named there would be missing from the package, so each is either
    // named or one of these.
    const CHECKS: [&str; 4] = [
        "check.js",
        "check-own-structure.d.ts",
        "tsconfig.check.json",
        "package.json",
    ];
    let package: serde_json::Value = serde_json::from_str(&read("sdk/package.json")).unwrap();
    let files: BTreeSet<String> = package["files"]
        .as_array()
        .expect("sdk/package.json: no `files`")
        .iter()
        .map(|file| file.as_str().unwrap().to_owned())
        .collect();
    for check in CHECKS {
        assert!(
            !files.contains(check),
            "sdk/package.json: `files` names {check}, which is the SDK's own check"
        );
    }
    let mut unnamed = Vec::new();
    for entry in fs::read_dir(root().join("sdk")).unwrap() {
        let name = entry.unwrap().file_name().to_str().unwrap().to_owned();
        if !name.starts_with('.')
            && name != "node_modules"
            && !CHECKS.contains(&name.as_str())
            && !files.contains(&name)
        {
            unnamed.push(name);
        }
    }
    assert!(
        unnamed.is_empty(),
        "sdk/ holds {unnamed:?}, which neither `files` of sdk/package.json names nor is one of \
         the SDK's own checks: name it, or add it to this test's list of checks"
    );
}
