//! The program's log has one front door (`crates/vibe/src/log.rs`,
//! `log::record`) and one writer (the `tracing` layer in the same file;
//! docs/adr/0028). This reads the program's source and fails when
//!
//! - anything on the program's side but that file writes to standard error
//!   or standard output (the tool, `crates/vibe/src/tool/`, talks to a
//!   person and prints; `main.rs` prints what a command line gets wrong,
//!   and the number of its lines is exact here);
//! - a `tracing` event or span is made, or a subscriber is put together,
//!   outside that file: a second way into the log, with another shape of
//!   record;
//! - another logging crate is among the dependencies.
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

use std::fs;

mod support;
use support::{root, rust_files};

const LOG: &str = "crates/vibe/src/log.rs";
const TOOL: &str = "crates/vibe/src/tool/";
const MAIN: &str = "crates/vibe/src/main.rs";
/// The lines of `main.rs` that print: what a command line got wrong, and
/// the tool's ending. Exact, so that a new one is looked at.
const MAIN_PRINTS: usize = 3;

const PRINTS: [&str; 8] = [
    "eprintln!",
    "eprint!",
    "println!",
    "print!(",
    "dbg!",
    "io::stderr()",
    "io::stdout()",
    "stderr().",
];

/// The ways an event or a span is made, and the subscriber's crate.
const TRACING_MAKERS: [&str; 12] = [
    "tracing::event!",
    "tracing::trace!",
    "tracing::debug!",
    "tracing::info!",
    "tracing::warn!",
    "tracing::error!",
    "tracing::span!",
    "_span!",
    "tracing_subscriber",
    "tracing::subscriber",
    "tracing::dispatcher",
    "#[instrument",
];

/// Each file of the program: its path from the repository's root and its
/// lines that are not comments.
fn sources() -> Vec<(String, Vec<String>)> {
    let mut files = Vec::new();
    for folder in ["crates/vibe/src", "crates/authz/src"] {
        rust_files(&root().join(folder), &mut files);
    }
    files.sort();
    assert!(files.len() > 80, "the source was not found");
    files
        .into_iter()
        .map(|file| {
            let shown = file.strip_prefix(root()).unwrap().to_str().unwrap();
            let lines = fs::read_to_string(&file)
                .unwrap()
                .lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .map(str::to_owned)
                .collect();
            (shown.replace('\\', "/"), lines)
        })
        .collect()
}

fn lines_with<'a>(lines: &'a [String], marks: &[&str]) -> Vec<&'a str> {
    lines
        .iter()
        .filter(|line| marks.iter().any(|mark| line.contains(mark)))
        .map(String::as_str)
        .collect()
}

#[test]
fn only_the_log_writes_to_the_program_s_standard_streams() {
    let mut log_writes = 0;
    for (file, lines) in sources() {
        let prints = lines_with(&lines, &PRINTS);
        if file == LOG {
            log_writes = prints.len();
        } else if file == MAIN {
            assert_eq!(
                prints.len(),
                MAIN_PRINTS,
                "{MAIN} prints on {} lines and this test knows {MAIN_PRINTS}: {prints:?}. What \
                 the program has to say while it serves is a record (`log::record`); if the \
                 new line is a command line's own message, change the number.",
                prints.len()
            );
        } else if !file.starts_with(TOOL) {
            assert!(
                prints.is_empty(),
                "{file} writes to a standard stream: {prints:?}. The program's log is made \
                 by `crate::log::record` and written by its one layer (docs/adr/0028); a \
                 line printed beside it is not a record, has no level and no `request`."
            );
        }
    }
    assert!(log_writes > 0, "{LOG}: the writer was not found");
}

#[test]
fn only_the_log_makes_tracing_events_and_the_subscriber() {
    for (file, lines) in sources() {
        if file == LOG {
            assert!(
                !lines_with(&lines, &["tracing_subscriber"]).is_empty(),
                "{LOG}: the layer was not found"
            );
            continue;
        }
        let made = lines_with(&lines, &TRACING_MAKERS);
        assert!(
            made.is_empty(),
            "{file} makes a `tracing` event, span or subscriber: {made:?}. A record is made \
             with `crate::log::record`, and a request's span with `crate::log::request_span` \
             (docs/adr/0028): one front door, one shape of record."
        );
    }
}

#[test]
fn no_other_logging_crate_is_depended_on() {
    for manifest in ["crates/vibe/Cargo.toml", "crates/authz/Cargo.toml"] {
        let text = fs::read_to_string(root().join(manifest)).unwrap();
        for name in ["log", "slog", "env_logger", "fern", "log4rs", "tracing-log"] {
            let depends = text.lines().any(|line| {
                line.strip_prefix(name)
                    .is_some_and(|rest| rest.trim_start().starts_with(['=', '.']))
            });
            assert!(
                !depends,
                "{manifest} depends on `{name}`: the program's log is made through `tracing` \
                 by `crates/vibe/src/log.rs` alone (docs/adr/0028)."
            );
        }
    }
}

// ---- Records of types: one type, one level, one home per event name ----

/// What a source text makes of records: the events its types declare (name
/// and level word), and the events it still makes by name (`log::record(
/// "name"`; `None` where the name is not a literal).
#[derive(Debug, Default, PartialEq)]
struct Made {
    types: Vec<(String, String)>,
    by_name: Vec<Option<String>>,
}

const LEVELS: [&str; 4] = ["Error", "Warn", "Info", "Debug"];

fn is_event_name(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Reads `code` (comments and test modules already cut).
fn made_in(code: &str) -> Made {
    let mut made = Made::default();
    // `Type<'a> = "name", Level {` (the macro) ...
    for level in LEVELS {
        let mark = format!("\", {level} {{");
        for (at, _) in code.match_indices(&mark) {
            let before = &code[..at];
            if let Some(open) = before.rfind('"') {
                let name = &before[open + 1..];
                if is_event_name(name) && before[..open].trim_end().ends_with('=') {
                    made.types.push((name.to_owned(), level.to_owned()));
                }
            }
        }
    }
    // ... or `const EVENT: &'static str = "name";` then `const LEVEL: Severity = Severity::X;`.
    for (at, _) in code.match_indices("const EVENT:") {
        let rest = &code[at..];
        let statement = rest.split(';').next().unwrap_or(rest);
        let name = statement
            .split_once("= \"")
            .and_then(|(_, tail)| tail.split_once('"'))
            .map(|(name, _)| name);
        let level = rest
            .split_once(';')
            .and_then(|(_, tail)| tail.split_once("const LEVEL:"))
            .and_then(|(_, tail)| tail.split_once("Severity::"))
            .map(|(_, tail)| tail.split(|c: char| !c.is_ascii_alphanumeric()).next());
        if let (Some(name), Some(Some(level))) = (name, level) {
            made.types.push((name.to_owned(), level.to_owned()));
        }
    }
    for (at, _) in code.match_indices("log::record(") {
        let rest = code[at + "log::record(".len()..].trim_start();
        made.by_name.push(
            rest.strip_prefix('"')
                .and_then(|tail| tail.split_once('"'))
                .map(|(name, _)| name.to_owned()),
        );
    }
    made
}

/// The names `level_of` has a row for: the string literals of its body.
fn level_rows(log_code: &str) -> Vec<String> {
    let Some((_, body)) = log_code.split_once("fn level_of(") else {
        return Vec::new();
    };
    let body = body.split("\nfn ").next().unwrap_or(body);
    body.split('"')
        .skip(1)
        .step_by(2)
        .filter(|text| is_event_name(text))
        .map(str::to_owned)
        .collect()
}

/// The callers by name in the folders the record types have not reached,
/// of a name that is also a type: file, name and how many. Exact, and it
/// only shrinks: a caller converted is a row less.
const BY_NAME_OF_A_TYPE: [(&str, &str, usize); 6] = [
    (
        "crates/vibe/src/api/admin.rs",
        "platform-database-failed",
        2,
    ),
    (
        "crates/vibe/src/api/resources.rs",
        "resource-location-changed",
        3,
    ),
    ("crates/vibe/src/api/resources.rs", "resource-removed", 1),
    (
        "crates/vibe/src/dashboard/admin.rs",
        "platform-database-failed",
        2,
    ),
    (
        "crates/vibe/src/dashboard/mod.rs",
        "platform-database-failed",
        2,
    ),
    ("crates/vibe/src/ingress.rs", "platform-database-failed", 1),
];

/// Callers whose name is not a literal (`log::record(event, ..)`): file and
/// how many. Their names are rows of `level_of` all the same.
const BY_A_VARIABLE: [(&str, usize); 1] = [("crates/vibe/src/api/applications.rs", 1)];

#[test]
fn an_event_has_one_type_one_level_and_no_second_way_in() {
    let mut types: Vec<(String, String, String)> = Vec::new();
    let mut named: Vec<(String, Option<String>)> = Vec::new();
    let mut rows: Vec<String> = Vec::new();
    for file in all_code() {
        let (path, code) = file;
        let made = made_in(&code);
        for (name, level) in made.types {
            types.push((name, level, path.clone()));
        }
        for name in made.by_name {
            named.push((path.clone(), name));
        }
        if path == LOG {
            rows = level_rows(&code);
        }
    }
    assert!(types.len() > 30, "the record types were not found");
    assert!(!rows.is_empty(), "{LOG}: the table of levels was not found");
    let mut problems = Vec::new();
    for (name, level, path) in &types {
        for (other, other_level, other_path) in &types {
            if name == other && path != other_path {
                problems.push(format!(
                    "{name} is a type in {path} ({level}) and in {other_path} ({other_level}): \
                     one type per event name, in one home"
                ));
            }
        }
        if types
            .iter()
            .filter(|t| t.0 == *name && t.2 == *path)
            .count()
            > 1
        {
            problems.push(format!("{name} is two types in {path}"));
        }
    }
    let mut of_a_type: std::collections::BTreeMap<(String, String), usize> = Default::default();
    let mut by_a_variable: std::collections::BTreeMap<String, usize> = Default::default();
    for (path, name) in &named {
        match name {
            None => *by_a_variable.entry(path.clone()).or_default() += 1,
            Some(name) => {
                if !rows.contains(name) {
                    problems.push(format!(
                        "{path} makes `{name}` by name and `level_of` has no row for it: add \
                         the row (a name with none would be written at INFO without a word)"
                    ));
                }
                if types.iter().any(|t| t.0 == *name) {
                    *of_a_type.entry((path.clone(), name.clone())).or_default() += 1;
                }
            }
        }
    }
    let known: Vec<((String, String), usize)> = BY_NAME_OF_A_TYPE
        .iter()
        .map(|(f, n, c)| (((*f).to_owned(), (*n).to_owned()), *c))
        .collect();
    let now: Vec<((String, String), usize)> = of_a_type.into_iter().collect();
    if known != now {
        problems.push(format!(
            "the callers by name of an event that is also a type are not those of \
             BY_NAME_OF_A_TYPE (only shrinking: convert the caller, or lower the row). Now: {now:?}"
        ));
    }
    let variable: Vec<(String, usize)> = by_a_variable.into_iter().collect();
    let expected: Vec<(String, usize)> = BY_A_VARIABLE
        .iter()
        .map(|(f, c)| ((*f).to_owned(), *c))
        .collect();
    if variable != expected {
        problems.push(format!(
            "the callers of `log::record` with a name that is no literal are not those of \
             BY_A_VARIABLE. Now: {variable:?}"
        ));
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

/// Each file's path and its code (no comments, no test modules).
fn all_code() -> Vec<(String, String)> {
    let mut files = Vec::new();
    rust_files(&root().join("crates/vibe/src"), &mut files);
    files.sort();
    files
        .into_iter()
        .map(|file| {
            let shown = file.strip_prefix(root()).unwrap().to_str().unwrap();
            let text = fs::read_to_string(&file).unwrap();
            (shown.replace('\\', "/"), support::code_of(&text))
        })
        .collect()
}

#[test]
fn the_reader_of_the_source_finds_types_names_and_rows() {
    let sample = r#"
log::record_type! {
    /// A thing.
    Thing<'a> = "thing-happened", Warn { a: &'a str }
}
impl Record for Hand {
    const EVENT: &'static str = "hand-made";
    const LEVEL: Severity = Severity::Error;
}
fn x() {
    crate::log::record(
        "by-name",
        1,
    );
    log::record(event, 2);
}
"#;
    let made = made_in(sample);
    assert_eq!(
        made.types,
        vec![
            ("thing-happened".to_owned(), "Warn".to_owned()),
            ("hand-made".to_owned(), "Error".to_owned())
        ]
    );
    assert_eq!(made.by_name, vec![Some("by-name".to_owned()), None]);
    let table = "fn level_of(e: &str) -> Level {\n match e { \"a-b\" | \"c\" => W, _ => I }\n}\nfn other() { \"zzz\" }";
    assert_eq!(level_rows(table), vec!["a-b".to_owned(), "c".to_owned()]);
}
