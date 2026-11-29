//! Errors are written one way (AGENTS.md, Rust rules 11 and 12;
//! docs/adr/0027): a type that derives `thiserror::Error`. This reads the
//! program's source (and its build script, `crates/vibe/build.rs`) and fails on
//! the forms that decision ended:
//!
//! - `anyhow` among any crate's dependencies;
//! - a `Result` whose error is a `String`, a `&str`, `()`, a tuple or a
//!   `Box<dyn ..>`;
//! - `impl Error for` written by hand;
//! - `impl From<..> for String`, the way an error used to be flattened.
//!
//! The exceptions that remain are named below with their number, and the
//! number must be exact: one that is removed makes this test fail until the
//! number is lowered, so the list only shrinks.
//!
//! Not read: the engine, the runner, `main.rs`, `boundary.rs` and
//! `tool/project_tools.rs`, which ADR 0024 is rewriting (they join when it
//! is done), vendored code, and test modules. Files only: nothing is built.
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
use std::path::{Path, PathBuf};

/// Not read until ADR 0024's rewrite is done.
const NOT_READ: [&str; 5] = [
    "crates/vibe/src/engine/",
    "crates/vibe/src/runner/",
    "crates/vibe/src/main.rs",
    "crates/vibe/src/boundary.rs",
    "crates/vibe/src/tool/project_tools.rs",
];

/// A `Result` whose error is not a type of its own, by file. Each is the
/// item of the channel a response's body is streamed through: the `String`
/// is the message Application code reads from a failed body, and the
/// runner's side of the same channel (not read, above) has the same type.
/// They go when the runner is retyped.
const RESULTS_ALLOWED: [(&str, usize); 2] = [
    ("crates/vibe/src/ingress.rs", 2),
    ("crates/vibe/src/sent.rs", 2),
];

/// `impl From<..> for String` beside an error type, for `main.rs`'s
/// `Result<(), String>`. Each is marked `TRANSITIONAL` in its doc comment
/// and goes when `main.rs` is retyped.
const FLATTENED_ALLOWED: [&str; 5] = [
    "crates/vibe/src/credentials/key.rs",
    "crates/vibe/src/own_tls.rs",
    "crates/vibe/src/platform_db/mod.rs",
    "crates/vibe/src/storage/directory.rs",
    "crates/vibe/src/trust.rs",
];

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

fn rust_files(folder: &Path, into: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, into);
        } else if path.extension().is_some_and(|e| e == "rs") {
            into.push(path);
        }
    }
}

/// The program's source that is read: its path from the repository's root
/// and its text without comments and without its test module.
fn sources() -> Vec<(String, String)> {
    let mut files = Vec::new();
    for folder in ["crates/vibe/src", "crates/authz/src"] {
        rust_files(&root().join(folder), &mut files);
    }
    // The build script is the program's too: it answers with a type of its own.
    files.push(root().join("crates/vibe/build.rs"));
    files.sort();
    let mut read = Vec::new();
    for file in files {
        let shown = file
            .strip_prefix(root())
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/");
        if NOT_READ.iter().any(|not| shown.starts_with(not)) {
            continue;
        }
        let whole = fs::read_to_string(&file).unwrap();
        // A file's tests are its last item.
        let code = match whole.find("#[cfg(test)]\nmod ") {
            Some(at) => &whole[..at],
            None => &whole,
        };
        let code: String = code
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        read.push((shown, code));
    }
    assert!(read.len() > 80, "the source was not found: {}", read.len());
    read
}

/// The error type of every `Result<T, E>` written in `code`.
fn result_errors(code: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut rest = code;
    while let Some(at) = rest.find("Result<") {
        let inside = &rest[at + "Result<".len()..];
        // To the `>` that closes it; the last comma outside any bracket
        // parts the error from the value.
        let (mut angle, mut round, mut end) = (0_usize, 0_usize, None);
        let mut commas = Vec::new();
        let bytes = inside.as_bytes();
        for (i, byte) in bytes.iter().enumerate() {
            match byte {
                b'<' => angle += 1,
                // `->` inside a function type is not a bracket.
                b'>' if i > 0 && bytes[i - 1] == b'-' => {}
                b'>' if angle == 0 => {
                    end = Some(i);
                    break;
                }
                b'>' => angle -= 1,
                b'(' | b'[' => round += 1,
                b')' | b']' => round = round.saturating_sub(1),
                b',' if angle == 0 && round == 0 => commas.push(i),
                b';' | b'{' => break,
                _ => {}
            }
        }
        if let Some(end) = end {
            // A comma may follow the error where the type is written over
            // several lines.
            let mut close = end;
            if let Some(last) = commas.last().copied()
                && inside[last + 1..end].trim().is_empty()
            {
                commas.pop();
                close = last;
            }
            if let Some(comma) = commas.last().copied() {
                found.push(
                    inside[comma + 1..close]
                        .split_whitespace()
                        .collect::<Vec<_>>()
                        .join(" "),
                );
            }
        }
        rest = inside;
    }
    found
}

fn is_no_type_of_its_own(error: &str) -> bool {
    error == "String"
        || error == "()"
        || error.starts_with('(')
        || error.starts_with("Box<dyn")
        || (error.starts_with('&') && error.ends_with("str"))
}

#[test]
fn the_reader_of_results_reads_what_it_should() {
    let code = "fn a() -> Result<u8, String> {}\n\
                fn b() -> io::Result<u8> {}\n\
                fn c() -> Result<Vec<(u8, u8)>, &'static str> {}\n\
                fn d() -> Result<BTreeMap<String, String>, Problem> {}\n\
                fn e() -> Result<\n    u8,\n    (),\n> {}\n\
                fn f(x: mpsc::Sender<Result<Bytes, (u16, String)>>) {}\n\
                fn g() -> Result<u8, Box<dyn Error>> {}";
    let errors = result_errors(code);
    assert_eq!(
        errors,
        [
            "String",
            "&'static str",
            "Problem",
            "()",
            "(u16, String)",
            "Box<dyn Error>"
        ]
    );
    let refused: Vec<_> = errors.iter().filter(|e| is_no_type_of_its_own(e)).collect();
    assert_eq!(refused.len(), 5, "{refused:?}");
}

#[test]
fn no_crate_depends_on_anyhow() {
    for manifest in [
        "Cargo.toml",
        "crates/vibe/Cargo.toml",
        "crates/authz/Cargo.toml",
    ] {
        let text = fs::read_to_string(root().join(manifest)).unwrap();
        let depends = text
            .lines()
            .any(|line| line.trim_start().starts_with("anyhow"));
        assert!(
            !depends,
            "{manifest} depends on anyhow. Errors here are thiserror types that a caller \
             matches (docs/adr/0027)."
        );
    }
}

#[test]
fn a_result_s_error_is_a_type_of_its_own() {
    let mut found: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (file, code) in sources() {
        let refused: Vec<String> = result_errors(&code)
            .into_iter()
            .filter(|error| is_no_type_of_its_own(error))
            .collect();
        if !refused.is_empty() {
            found.insert(file, refused);
        }
    }
    let allowed: BTreeMap<&str, usize> = RESULTS_ALLOWED.into_iter().collect();
    for (file, errors) in &found {
        let may = allowed.get(file.as_str()).copied().unwrap_or(0);
        assert!(
            errors.len() <= may,
            "{file} has {} `Result` whose error is no type of its own ({errors:?}); {may} \
             allowed. An error derives `thiserror::Error` (AGENTS.md, rule 11): an enum with \
             a variant for each thing that fails, or one variant that holds the text where \
             no caller tells the sentences apart. Where `()` meant \"no\", an `Option` or a \
             `bool` says it.",
            errors.len()
        );
    }
    for (file, may) in allowed {
        let has = found.get(file).map_or(0, Vec::len);
        assert_eq!(
            has, may,
            "{file} now has {has} such `Result`, and this test allows {may}: lower the \
             number in RESULTS_ALLOWED (the list only shrinks)."
        );
    }
}

#[test]
fn no_error_is_implemented_or_flattened_by_hand() {
    let mut flattened = Vec::new();
    for (file, code) in sources() {
        for line in code.lines() {
            let line = line.trim();
            if !line.starts_with("impl") {
                continue;
            }
            assert!(
                !(line.contains("Error for ") && !line.contains("From<")),
                "{file}: `{line}` implements `Error` by hand. Derive `thiserror::Error` \
                 (AGENTS.md, rule 11)."
            );
            if line.contains("From<") && line.contains(" for String") {
                flattened.push(file.clone());
            }
        }
    }
    assert_eq!(
        flattened, FLATTENED_ALLOWED,
        "`impl From<..> for String` turns an error into a text nobody can match. The ones \
         allowed serve `main.rs` until it is retyped and are named in FLATTENED_ALLOWED: \
         a new one is refused, and one that is removed is taken off the list."
    );
    for file in FLATTENED_ALLOWED {
        let text = fs::read_to_string(root().join(file)).unwrap();
        let at = text.find(" for String {").unwrap();
        let before = &text[at.saturating_sub(600)..at];
        assert!(
            before.contains("TRANSITIONAL"),
            "{file}: the `From<..> for String` is not marked TRANSITIONAL in its comment."
        );
    }
}
