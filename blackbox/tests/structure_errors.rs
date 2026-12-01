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
//! Not read: vendored code and test modules. Files only: nothing is built.
#![expect(
    clippy::string_slice,
    reason = "source text is sliced at positions found in that same text"
)]

use std::collections::BTreeMap;
use std::fs;

mod support;
use support::{code_of, root, rust_files};

#[path = "support/manifest.rs"]
mod manifest_reader;

/// Files not read: none. The engine, the runner, `main.rs`, `boundary.rs`
/// and `tool/project_tools.rs` were skipped until ADR 0024's rewrite; they
/// are read like the rest since 2026-11-30.
const NOT_READ: [&str; 0] = [];

/// A `Result` whose error is not a type of its own, by file. `boundary.rs`'s
/// is `VendorChunk`, the item of the channel a body is streamed through,
/// whose type the vendored runtime fixes (`RequestBody::Stream` and
/// `ResponseBody::Stream` take a `Receiver<Result<Bytes, String>>`): the
/// `String` is the message Application code reads from a failed body. It is
/// written once there and named by Ingress, the engine, the runner and
/// `sent`, each of which wrote it before (7 in 5 files).
/// `engine/src/host.rs`'s is the vendored `OperationsHandler::handle_fetch`'s
/// signature (`OpFuture<Result<HttpResponse, String>>`), which the engine
/// implements to refuse (a fetch of the program is a binding call).
/// `engine/src/local.rs`'s is the vendored runtime's too: the
/// `call_args::Reservation` trait's `reserve` answers
/// `Result<Option<u64>, &'static str>` (the word of the bound refused).
///
/// The `FromSql` impls of an enum that reads itself from a column (AGENTS.md,
/// rule 16; ADR 0032): the trait fixes `Box<dyn Error + Sync + Send>` as the
/// error of `from_sql`, and what the box holds is a `DbError` (or nothing, for
/// a total reader). Since ADR 0036 every such enum is made by `words!` and
/// `sql_words!`, and the two impls that read and write a column of words are
/// written once: in the program's `words.rs`, `Stored`'s (2) and the
/// macro's own copy that delegates to it (2), 4; and `sql_name!`'s (1: a name
/// read through its constructor, whose error is boxed), which moved with
/// `ApplicationName` to `vibe-protocol`'s `words.rs` (the orphan rule: the
/// impl of a trait of `tokio_postgres` for a type of that crate is written
/// there). They stay while the trait is that.
///
/// The same for the impls of `calendar.rs` that read and write a column of
/// time: `Timestamp`'s `from_sql` and `to_sql` (a `timestamptz`), `Interval`'s
/// `to_sql` (an `interval`) and `Finite`'s `from_sql` and `from_sql_null` (a
/// nullable `timestamptz` where an infinite value reads as none) and `Day`'s
/// `from_sql` (a `date`), 6; what the box holds is a `TimestampError` or the
/// protocol's own error.
const RESULTS_ALLOWED: [(&str, usize); 6] = [
    ("crates/protocol/src/boundary.rs", 1),
    ("crates/vibe/src/calendar.rs", 6),
    ("crates/engine/src/host.rs", 1),
    ("crates/engine/src/local.rs", 1),
    ("crates/protocol/src/words.rs", 1),
    ("crates/vibe/src/words.rs", 4),
];

/// The files with an `impl serde::de::Error for` (one each): the page
/// input's `FormError`, which the pages' serde readers need.
const SERDE_ERROR_IMPLS: [&str; 1] = ["crates/vibe/src/page_input.rs"];

/// `impl From<..> for String` beside an error type: none since `main.rs`
/// says its start-up failures as a type (`StartFailed`, 2026-11-30).
const FLATTENED_ALLOWED: [&str; 0] = [];

/// The program's source that is read: its path from the repository's root
/// and its text without comments and without its test module.
fn sources() -> Vec<(String, String)> {
    let mut files = Vec::new();
    for folder in [
        "crates/vibe/src",
        "crates/protocol/src",
        "crates/engine/src",
        "crates/authz/src",
    ] {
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
        let code = code_of(&whole);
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
        "crates/protocol/Cargo.toml",
        "crates/engine/Cargo.toml",
        "crates/authz/Cargo.toml",
    ] {
        let text = fs::read_to_string(root().join(manifest)).unwrap();
        let depends = manifest_reader::dependencies(&text)
            .iter()
            .any(|name| name == "anyhow");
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
    let mut serde_impls = Vec::new();
    for (file, code) in sources() {
        for line in code.lines() {
            let line = line.trim();
            if !line.starts_with("impl") {
                continue;
            }
            if line.contains("serde::de::Error for ") {
                serde_impls.push(file.clone());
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
        serde_impls, SERDE_ERROR_IMPLS,
        "`impl serde::de::Error for` is serde's trait for the error a serde reader makes (the \
         type still derives `thiserror::Error`); only the types named in SERDE_ERROR_IMPLS \
         have one: a new one is refused."
    );
    assert_eq!(
        flattened, FLATTENED_ALLOWED,
        "`impl From<..> for String` turns an error into a text nobody can match: keep the \
         error a type up to where it is said (FLATTENED_ALLOWED is empty and stays so)."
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
