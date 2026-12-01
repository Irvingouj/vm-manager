//! The executable is three crates of ours, and they depend one way
//! (`docs/architecture/module-map.md`, "The crates and modules of the
//! program"): `vibe-protocol` on no other crate of ours, `vibe-engine` on
//! the protocol and never on the program, and `vibe` on the protocol, naming
//! the engine in `main.rs` alone. Cargo holds most of it; this holds it as
//! well, from the manifests, the lock file and the sources, so that a change
//! of a manifest that would let the boundary go is a failure that says so.
//!
//! Nothing is built: the files are read.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

mod support;
use support::{read, root, rust_files, without_comments};

#[path = "support/manifest.rs"]
mod manifest;

const PROTOCOL: &str = "vibe-protocol";
const ENGINE: &str = "vibe-engine";
const PROGRAM: &str = "vibe";

/// The packages of the vendored runtime (`vendor/`, `vendor/VENDORED.md`).
const VENDORED: [&str; 4] = [
    "openworkers-runtime-v8",
    "openworkers-serde-v8",
    "openworkers-glue-v8",
    "openworkers-wintertc",
];

/// The public items of `vibe-engine`: the entry the executable calls when it
/// is started as an engine process, and what that entry answers; and
/// whether the runtime has a startup snapshot, which `vibe --version` says.
/// Its `lib.rs` says them in `pub use`s; every module is private.
const ENGINE_PUBLIC: [&str; 3] = ["EngineProcessError", "has_startup_snapshot", "run"];

/// The lock file's packages of this repository (no `source`) by name, each
/// with the names it depends on.
fn own_packages() -> BTreeMap<String, Vec<String>> {
    let lock = read("Cargo.lock");
    manifest::lock_packages(&lock)
        .into_iter()
        .filter(|package| package.source.is_none())
        .map(|package| {
            let names = package
                .dependencies
                .iter()
                .filter_map(|d| d.split(' ').next().map(str::to_owned))
                .collect();
            (package.name, names)
        })
        .collect()
}

/// Every package of this repository `from` reaches through the lock file,
/// itself left out.
fn reached(from: &str) -> BTreeSet<String> {
    let own = own_packages();
    assert!(own.contains_key(from), "Cargo.lock has no package {from}");
    let mut seen = BTreeSet::new();
    let mut next = vec![from.to_owned()];
    while let Some(name) = next.pop() {
        for depends in own.get(&name).into_iter().flatten() {
            if own.contains_key(depends) && seen.insert(depends.clone()) {
                next.push(depends.clone());
            }
        }
    }
    seen.remove(from);
    seen
}

#[test]
fn the_protocol_depends_on_no_other_crate_of_ours() {
    let ours: Vec<String> = reached(PROTOCOL).into_iter().collect();
    assert!(
        ours.is_empty(),
        "{PROTOCOL} reaches {ours:?}: what the program and an engine process say to each \
         other depends on no other crate of this repository (the vendored runtime included)"
    );
}

#[test]
fn the_engine_depends_on_the_protocol_and_never_on_the_program() {
    let ours = reached(ENGINE);
    assert!(
        ours.contains(PROTOCOL),
        "{ENGINE} does not reach {PROTOCOL}: {ours:?}"
    );
    for never in [PROGRAM, "authz", "blackbox"] {
        assert!(
            !ours.contains(never),
            "{ENGINE} reaches {never}: the engine depends on the protocol and the vendored \
             runtime, never on the program ({ours:?})"
        );
    }
}

#[test]
fn the_program_names_the_engine_in_main_alone() {
    let source = root().join("crates/vibe/src");
    let mut files = Vec::new();
    rust_files(&source, &mut files);
    files.sort();
    let mut named = Vec::new();
    for file in files {
        let shown = file.strip_prefix(root()).unwrap().display().to_string();
        let code = without_comments(&fs::read_to_string(&file).unwrap());
        if code.contains("vibe_engine") && shown != "crates/vibe/src/main.rs" {
            named.push(shown);
        }
    }
    assert!(
        named.is_empty(),
        "{named:?} name `vibe_engine`: the program hands the process to the engine in one \
         place, `main.rs`, when it is started with the engine flag"
    );
    let main = without_comments(&read("crates/vibe/src/main.rs"));
    assert!(
        main.contains("vibe_engine::run()"),
        "crates/vibe/src/main.rs does not hand the process to `vibe_engine::run()`"
    );
}

#[test]
fn the_program_does_not_depend_on_the_vendored_runtime() {
    let direct = manifest::dependencies(&read("crates/vibe/Cargo.toml"));
    let vendored: Vec<&String> = direct
        .iter()
        .filter(|name| VENDORED.contains(&name.as_str()))
        .collect();
    assert!(
        vendored.is_empty(),
        "crates/vibe/Cargo.toml depends on the vendored runtime ({vendored:?}): what runs \
         Application code is the engine's (`crates/engine`), and the program reaches it only \
         through the protocol"
    );
}

/// What a `lib.rs` makes public, from its code without comments: each name a
/// `pub use a::{B, c};` (or `pub use a::B;`) says, and any other `pub` line
/// whole (a `pub mod`, a `pub fn`), so that it is seen.
fn public_names(lib: &str) -> Vec<String> {
    let mut said: Vec<String> = Vec::new();
    for line in lib.lines().map(str::trim) {
        if line.starts_with("pub(") {
            continue;
        }
        if let Some(rest) = line.strip_prefix("pub use ") {
            let names = rest
                .trim_end_matches(';')
                .rsplit("::")
                .next()
                .unwrap()
                .trim_matches(|c| c == '{' || c == '}');
            said.extend(names.split(',').map(|n| n.trim().to_owned()));
        } else if line.starts_with("pub ") {
            said.push(line.to_owned());
        }
    }
    said.sort();
    said
}

#[test]
fn the_engine_s_public_items_are_its_entry_and_its_error() {
    let said = public_names(&without_comments(&read("crates/engine/src/lib.rs")));
    let wanted: Vec<String> = ENGINE_PUBLIC.iter().map(|n| (*n).to_owned()).collect();
    assert_eq!(
        said, wanted,
        "crates/engine/src/lib.rs makes public more or other than the engine's entry, its \
         error and whether it has a startup snapshot"
    );

    // Nothing else leaves the crate: no exported macro in any of its files.
    let mut files = Vec::new();
    rust_files(&root().join("crates/engine/src"), &mut files);
    for file in files {
        let code = without_comments(&fs::read_to_string(&file).unwrap());
        assert!(
            !code.contains("macro_export"),
            "{} exports a macro from {ENGINE}",
            file.display()
        );
    }
}

#[test]
fn the_reading_of_a_lib_finds_what_it_should() {
    let lib = "mod child;\npub use child::{EngineProcessError, run};\npub(crate) use x::Y;\n\
               pub use other::One;\npub mod open;\npub fn go() {}\n";
    assert_eq!(
        public_names(lib),
        [
            "EngineProcessError",
            "One",
            "pub fn go() {}",
            "pub mod open;",
            "run"
        ]
    );
}
