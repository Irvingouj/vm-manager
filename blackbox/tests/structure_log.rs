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
use std::path::{Path, PathBuf};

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
