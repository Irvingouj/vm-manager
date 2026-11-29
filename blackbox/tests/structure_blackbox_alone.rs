//! `blackbox` depends on no product crate (AGENTS.md, "How code gets
//! written"): it reaches the program only by starting the real `vibe` and
//! talking to it, so a test cannot assert on what an outsider cannot see.
//!
//! Read from `Cargo.lock`, which names every package with what it depends
//! on: nothing `blackbox` reaches, directly or through another package, is
//! a package of this repository (one with no `source`: the workspace's own
//! crates and the vendored runtime). Nothing is built and nothing is
//! fetched for it.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "test code: a failed expectation is a failing test"
)]

use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

/// A package of the lock file: whether it comes from outside (it has a
/// `source`), and the names of what it depends on.
struct Package {
    from_outside: bool,
    depends_on: Vec<String>,
}

/// The lock file's packages by name. Two versions of one name are one
/// entry holding what either depends on: more is reached, never less.
fn packages(lock: &str) -> BTreeMap<String, Package> {
    let mut all: BTreeMap<String, Package> = BTreeMap::new();
    for block in lock.split("[[package]]").skip(1) {
        let mut name = None;
        let mut from_outside = false;
        let mut depends_on = Vec::new();
        let mut in_dependencies = false;
        for line in block.lines() {
            let line = line.trim();
            if let Some(value) = line.strip_prefix("name = ") {
                name = Some(value.trim_matches('"').to_owned());
            } else if line.starts_with("source = ") {
                from_outside = true;
            } else if line.starts_with("dependencies = [") {
                in_dependencies = true;
            } else if in_dependencies {
                if line.starts_with(']') {
                    in_dependencies = false;
                } else if let Some(first) = line.trim_matches(['"', ',']).split(' ').next() {
                    // `"name"`, `"name version"` or `"name version (source)"`.
                    depends_on.push(first.to_owned());
                }
            }
        }
        let name = name.expect("a package of the lock file has no name");
        match all.entry(name) {
            Entry::Vacant(vacant) => {
                vacant.insert(Package {
                    from_outside,
                    depends_on,
                });
            }
            // One of this repository's own under a name is enough to count.
            Entry::Occupied(mut held) => {
                let package = held.get_mut();
                package.from_outside &= from_outside;
                package.depends_on.extend(depends_on);
            }
        }
    }
    all
}

#[test]
fn blackbox_reaches_no_package_of_this_repository() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent().unwrap();
    let lock = fs::read_to_string(root.join("Cargo.lock")).unwrap();
    let packages = packages(&lock);
    assert!(
        packages.contains_key("blackbox") && packages.contains_key("vibe"),
        "Cargo.lock was not read: it names neither `blackbox` nor `vibe`"
    );
    assert!(
        !packages["vibe"].from_outside && packages["serde_json"].from_outside,
        "Cargo.lock was misread: which packages have a source"
    );

    let mut reached = BTreeSet::new();
    let mut next = vec!["blackbox".to_owned()];
    while let Some(name) = next.pop() {
        for other in &packages[&name].depends_on {
            if reached.insert(other.clone()) {
                next.push(other.clone());
            }
        }
    }
    assert!(
        reached.len() > 50,
        "the dependences were not followed: only {} packages reached",
        reached.len()
    );
    let own: Vec<&String> = reached
        .iter()
        .filter(|name| !packages[*name].from_outside)
        .collect();
    assert!(
        own.is_empty(),
        "blackbox depends on packages of this repository: {own:?}. It must reach the program \
         only from outside (AGENTS.md, \"How code gets written\")."
    );
}

#[test]
fn a_dependence_on_a_package_of_this_repository_is_seen() {
    let lock = "\
[[package]]
name = \"blackbox\"
version = \"0.0.0\"
dependencies = [
 \"outside\",
]

[[package]]
name = \"outside\"
version = \"1.0.0\"
source = \"registry+https://github.com/rust-lang/crates.io-index\"
dependencies = [
 \"vibe 0.1.0\",
]

[[package]]
name = \"vibe\"
version = \"0.1.0\"
";
    let packages = packages(lock);
    assert!(packages["outside"].from_outside);
    assert!(!packages["vibe"].from_outside);
    assert_eq!(packages["outside"].depends_on, ["vibe"]);
}
