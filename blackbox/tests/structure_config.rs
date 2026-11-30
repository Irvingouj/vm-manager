//! The environment is read once, by `crate::config` (AGENTS.md, rule 26;
//! docs/adr/0034): this reads the program's source and fails on a read of
//! the process's environment or its raw command line anywhere else:
//! `env::var`, `var_os`, `vars`, `vars_os`, `args`, `args_os`, `set_var`,
//! `remove_var` and `temp_dir` (which reads `TMPDIR`), `getenv`, in any form
//! they are imported or renamed. `env!` and `option_env!` are compile-time
//! and are fine, so are `env::consts`, `current_dir` and `current_exe`.
//!
//! The arguments are clap's: `main.rs` parses them once into types
//! (`Cli::try_parse`), and nothing below reads `env::args`.
//!
//! The one home, `crates/vibe/src/config.rs`, reads the environment through
//! exactly one call. The exceptions that remain are files that another effort
//! is rewriting ("after #100"); their numbers are exact, and one that is
//! removed makes the test fail until the number is lowered, so the table only
//! shrinks. `clippy.toml` has the same ban as a commented block, because
//! those files, `build.rs` and the black-box harness trip it.
//!
//! Files only: nothing is built. Not read: vendored code and test modules.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice,
    reason = "test code: a failed expectation is a failing test"
)]

use std::collections::BTreeMap;
use std::fs;

mod support;
use support::{code_of, root, rust_files};

/// The functions of `std::env` that read or change what the process was given.
const BANNED: [&str; 9] = [
    "var",
    "var_os",
    "vars",
    "vars_os",
    "args",
    "args_os",
    "set_var",
    "remove_var",
    "temp_dir",
];

/// The one home of the environment, and how many reads it makes.
const HOME: (&str, usize) = ("crates/vibe/src/config.rs", 1);

/// Files outside the home that still read it: "after #100", the engine's and
/// the program's own start-up are being rewritten by another effort.
const EXCEPTIONS: [(&str, usize); 2] = [
    // `database_address` reads `VIBE_DATABASE_URL` with `std::env::var_os(variable)`
    // (line 648); `config` has no member for it yet because `main.rs` would
    // have to take it.
    ("crates/vibe/src/main.rs", 1),
    // `std::env::temp_dir()` (line 147): the folder of the local run's
    // scratch files, which reads `TMPDIR`.
    ("crates/vibe/src/tool/project_tools.rs", 1),
];

fn is_name(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// The reads of the environment in `code`, one for each: a path that ends in
/// `env::<banned>`, `getenv`, a `use` that brings a banned name, a glob or a
/// rename of the module in.
fn reads(code: &str) -> Vec<String> {
    let mut found = Vec::new();
    let flat: String = code.split_whitespace().collect::<Vec<_>>().join(" ");
    // `env :: name`, as a path (not `denv::`, not `env!`).
    for (at, _) in flat.match_indices("env") {
        let before = flat[..at].chars().next_back();
        if before.is_some_and(is_name) {
            continue;
        }
        let rest = flat[at + 3..].trim_start();
        let Some(after) = rest.strip_prefix("::") else {
            continue;
        };
        let after = after.trim_start();
        let name: String = after.chars().take_while(|c| is_name(*c)).collect();
        if BANNED.contains(&name.as_str()) {
            // Not `std::env::var` inside a `use`: that is the next scan's.
            if !in_use(&flat, at) {
                found.push(format!("env::{name}"));
            }
        }
    }
    // `getenv(` and its kin, whoever's.
    for (at, _) in flat.match_indices("getenv") {
        let before = flat[..at].chars().next_back();
        let after = flat[at + 6..].chars().next();
        if !before.is_some_and(is_name) && after.is_some_and(|c| c == '(' || c == ' ') {
            found.push("getenv".to_owned());
        }
    }
    // `use ... env ...;`
    for (at, _) in flat.match_indices("use ") {
        if flat[..at].chars().next_back().is_some_and(is_name) {
            continue;
        }
        let end = flat[at..].find(';').map_or(flat.len(), |n| at + n);
        let statement = &flat[at + 4..end];
        for (e, _) in statement.match_indices("env") {
            if statement[..e].chars().next_back().is_some_and(is_name) {
                continue;
            }
            let after = &statement[e + 3..];
            if after.chars().next().is_some_and(is_name) {
                continue;
            }
            let after = after.trim_start();
            // `env as x`, `env::*`, `env::{..}`, `env::name`.
            if after.starts_with("as ") {
                found.push("use env as".to_owned());
            } else if let Some(items) = after.strip_prefix("::") {
                let items = items.trim_start();
                if items.starts_with('*') {
                    found.push("use env::*".to_owned());
                } else if let Some(list) = items.strip_prefix('{') {
                    let list = list.split('}').next().unwrap_or("");
                    for item in list.split(',') {
                        let name: String =
                            item.trim().chars().take_while(|c| is_name(*c)).collect();
                        if BANNED.contains(&name.as_str()) {
                            found.push(format!("use env::{name}"));
                        }
                    }
                } else {
                    let name: String = items.chars().take_while(|c| is_name(*c)).collect();
                    if BANNED.contains(&name.as_str()) {
                        found.push(format!("use env::{name}"));
                    }
                }
            }
        }
    }
    found
}

/// Whether the position `at` of `flat` is inside a `use` statement.
fn in_use(flat: &str, at: usize) -> bool {
    let start = flat[..at].rfind(';').map_or(0, |n| n + 1);
    flat[start..at]
        .split_whitespace()
        .any(|word| word == "use" || word.starts_with("use{"))
}

fn counts() -> BTreeMap<String, usize> {
    let mut files = Vec::new();
    rust_files(&root().join("crates/vibe/src"), &mut files);
    files.sort();
    let mut counts = BTreeMap::new();
    for file in files {
        let shown = file
            .strip_prefix(root())
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/");
        let n = reads(&code_of(&fs::read_to_string(&file).unwrap())).len();
        if n > 0 {
            counts.insert(shown, n);
        }
    }
    counts
}

#[test]
fn the_environment_is_read_by_config_alone_and_the_exceptions_only_shrink() {
    let counts = counts();
    let mut allowed: BTreeMap<&str, usize> = EXCEPTIONS.iter().copied().collect();
    allowed.insert(HOME.0, HOME.1);
    let mut wrong = Vec::new();
    for (file, has) in &counts {
        let may = allowed.get(file.as_str()).copied().unwrap_or(0);
        if *has > may {
            wrong.push(format!(
                "{file} reads the environment or the command line {has} times; {may} allowed. Take the setting from crate::config (a typed member of config::Settings), and the arguments from clap (AGENTS.md, rule 26)."
            ));
        }
    }
    for (file, may) in &allowed {
        let has = counts.get(*file).copied().unwrap_or(0);
        if has < *may {
            wrong.push(format!(
                "{file} now reads {has}, and this test allows {may}: lower the number (the list only shrinks)."
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn the_home_is_where_the_module_map_says_and_is_listed() {
    let map = fs::read_to_string(root().join("docs/architecture/module-map.md")).unwrap();
    assert!(
        map.contains("- `config`:"),
        "the module map does not list `config`"
    );
    assert!(root().join(HOME.0).is_file());
}

#[test]
fn the_reader_sees_each_form_a_read_can_take() {
    // Each sample is one read.
    let each = [
        "let v = std::env::var(\"X\");",
        "let v = std::env::var_os(\"X\");",
        "for (a, b) in std::env::vars() {}",
        "for (a, b) in std::env::vars_os() {}",
        "let a: Vec<String> = std::env::args().collect();",
        "let a = std::env::args_os();",
        "unsafe { std::env::set_var(\"X\", \"1\") }",
        "unsafe { std::env::remove_var(\"X\") }",
        "let t = std::env::temp_dir();",
        "use std::env;\nfn f() { let v = env::var(\"X\"); }",
        "use std::env;\nfn f() { let v = env :: var_os(\"X\"); }",
        "let v = std::env\n    ::var(\"X\");",
        "use std::env::var;",
        "use std::env::var_os as read;",
        "use std::env::{self, args};",
        "use std::{env::{var, vars}, io};",
        "use std::env::*;",
        "use std::env as e;\nfn f() { e::var(\"X\"); }",
        "let v = unsafe { libc::getenv(p) };",
        "use std::{env};\nfn f() { env::args(); }",
    ];
    for sample in each {
        assert!(!reads(sample).is_empty(), "not seen: {sample}");
    }
    // Each sample is not one.
    let none = [
        "let o = env!(\"CARGO_PKG_VERSION\");",
        "let o = option_env!(\"X\");",
        "let os = std::env::consts::OS;",
        "let d = std::env::current_dir();",
        "let d = std::env::current_exe();",
        "let v = denv::var(\"X\");",
        "let v = config::var(\"X\");",
        "fn environment() {}",
        "let args = Args::of(x);",
        "use std::env::consts::ARCH;",
        "let v = settings.var;",
    ];
    for sample in none {
        assert!(
            reads(sample).is_empty(),
            "seen, wrongly: {sample}: {:?}",
            reads(sample)
        );
    }
    // A `use` and its call are two forms of one import: counted once for the
    // import, and the call of an imported name is not a path with `env::`.
    assert_eq!(reads("use std::env::var;\nfn f() { var(\"X\"); }").len(), 1);
    // A use that brings the module in and a call by path: one read.
    assert_eq!(reads("use std::env;\nfn f() { env::var(\"X\"); }").len(), 1);
}

#[test]
fn the_home_makes_its_one_read_and_the_rule_is_in_agents_md() {
    let home = fs::read_to_string(root().join(HOME.0)).unwrap();
    assert_eq!(reads(&code_of(&home)).len(), HOME.1);
    let agents = fs::read_to_string(root().join("AGENTS.md")).unwrap();
    assert!(
        agents.contains("26. **"),
        "AGENTS.md has no rule 26 for the environment"
    );
}
