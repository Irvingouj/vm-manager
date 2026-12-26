//! The program's log has one front door (`crates/vibe/src/log.rs`,
//! `log::report` of a record type) and one writer (the `tracing` layer in
//! the same file; docs/adr/0028). This reads the program's source as Rust
//! (`support/records.rs`: syntax trees, imports resolved, `cfg(test)`
//! skipped) and fails when
//!
//! - anything on the program's side but that file prints (`std::io::stdout`
//!   or `stderr` by any name, the print macros); the tool,
//!   `crates/vibe/src/tool/`, talks to a person and prints, `main.rs`
//!   prints what a command line gets wrong, and the MCP process guard writes
//!   its one fixed readiness byte to its standard output, the private
//!   readiness socket the parent gave it (not logging; docs/adr/0048), each
//!   line pinned by its text;
//! - a `tracing` event, span or subscriber, or the `log` crate's macros,
//!   are used outside that file, by any import form;
//! - another logging crate is declared in any manifest, however;
//! - a record type cannot be read (a `record_type!` of another grammar, an
//!   `EVENT` that is no kebab-case literal, a `LEVEL` that is no
//!   `Severity::Word`): it fails, it is never skipped;
//! - an event is made by two types, a record writes a member called `event`
//!   or `time_ms` (the line puts its own there and would drop it), a
//!   by-name function `log::record` is reached from anywhere (it is gone
//!   since 2026-11-30; BY_NAME is empty and stays so), or the table `EVENTS`
//!   is not what the source makes (every event with its level).
//!
//! Files only: nothing is built or started.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

mod support;
use support::{read, root, rust_files};

#[path = "support/records.rs"]
mod records;
use records::{Program, RecordType};

#[path = "support/manifest.rs"]
mod manifest;

const LOG: &str = "crates/vibe/src/log.rs";
const TOOL: &str = "crates/vibe/src/tool/";
const MAIN: &str = "crates/vibe/src/main.rs";
/// The engine process's side of its two channels. Its standard input and
/// standard output are not streams it prints to: they are the two socket
/// pairs the program gave it (docs/adr/0024), and this file takes each once,
/// as a channel (standard input is not a stream this test reads as a print;
/// standard output is). What it writes to standard error when it leaves by
/// itself is `main.rs`'s `say_on_stderr`, a line of MAIN_PRINTS. Exact, by
/// its text, so that a line that prints is looked at.
const ENGINE_CHANNELS: &str = "crates/engine/src/child.rs";
const ENGINE_CHANNEL_PRINTS: [&str; 1] = ["std::io::stdout in fn output"];

/// The MCP process guard's private readiness channel. Its standard output is
/// not a stream it logs to: the parent gives it a readiness socket as
/// standard output and waits for the one fixed readiness byte before starting
/// the command in the guard's private process group (docs/adr/0048). Only
/// that fixed byte belongs on this socket, written by `write_ready`; stdout
/// in another function, stderr, the print macros or a second print are
/// refused. Exact, by its text, so that a line that prints is looked at.
const GUARD_CHANNELS: &str = "crates/vibe/src/child/guard.rs";
const GUARD_CHANNEL_PRINTS: [&str; 1] = ["std::io::stdout in fn write_ready"];

/// What `main.rs` prints, each by its text: what a command line gets wrong,
/// and the tool's ending. Exact: replacing one of them is a new line to look
/// at.
const MAIN_PRINTS: [&str; 3] = [
    "std::io::stderr in fn say_on_stderr",
    "std::io::stdout in fn version",
    "std::io::stdout in fn write_out",
];

/// The callers of a by-name `log::record`: none. The function and its
/// table of levels (`level_of`) were removed on 2026-11-30, when the last
/// callers (the engine, the runner, `main.rs`) made their records types; a
/// call of one, in any form of import, fails.
const BY_NAME: [(&str, usize); 0] = [];

/// Every event the program makes, with its level. The contract gives the
/// levels in prose only (CONTRACT.md, "Which records are written": a
/// failure of the program or of something it depends on is `error`, what is
/// refused, dropped or not available and lived through is `warn`, the
/// ordinary course is `info`), which no test can apply to a name; this table
/// is the record of what was chosen, and it is read both ways against the
/// source (ADR 0028). Adding an event, or changing a level, is a line here.
const EVENTS: [(&str, &str); 109] = [
    ("accept-failed", "Warn"),
    ("administrators-changed", "Info"),
    ("answer-not-written", "Error"),
    ("application-disabled", "Info"),
    ("application-enabled", "Info"),
    ("application-process-ended", "Info"),
    ("application-process-not-started", "Info"),
    ("application-process-started", "Info"),
    ("application-unknown", "Warn"),
    ("capture-changed-outside", "Error"),
    ("contributors-changed", "Info"),
    ("credentials-sealed", "Info"),
    ("credentials-sealed-old-copies", "Info"),
    ("credentials-sealing-incomplete", "Error"),
    ("directory-not-answered", "Error"),
    ("directory-refused", "Warn"),
    ("engine-failed", "Error"),
    ("engine-fault", "Info"),
    ("grant-revoked", "Info"),
    ("grant-set", "Info"),
    ("grant-unsettled", "Warn"),
    ("grants-unknown", "Warn"),
    ("group-changed", "Info"),
    ("group-created", "Info"),
    ("group-members-changed", "Info"),
    ("group-removed", "Info"),
    ("groups-not-read", "Warn"),
    ("history-keys-rotated", "Info"),
    ("history-not-read", "Warn"),
    ("history-not-shipped", "Error"),
    ("host-call", "Info"),
    ("identity-provider-refused", "Warn"),
    ("identity-provider-unanswered", "Warn"),
    ("limit-put-back", "Info"),
    ("limit-set", "Info"),
    ("limit-unreadable", "Warn"),
    ("listening", "Info"),
    ("log-entries-unwritten", "Error"),
    ("log-level-unreadable", "Warn"),
    ("oidc-connect-failed", "Warn"),
    ("oidc-connected", "Info"),
    ("oidc-connection-unusable", "Warn"),
    ("open-files-limit", "Info"),
    ("open-files-limit-low", "Warn"),
    ("operation-log-failed", "Error"),
    ("operation-log-unwritten", "Error"),
    ("operations-busy", "Warn"),
    ("outbound-host-added", "Info"),
    ("outbound-host-removed", "Info"),
    ("outbound-host-unreadable", "Warn"),
    ("own-database-brought-to-form", "Info"),
    ("own-database-created", "Info"),
    ("own-database-failed", "Error"),
    ("own-database-migration-role-not-closed", "Error"),
    ("own-database-not-compared", "Warn"),
    ("own-database-not-in-form", "Warn"),
    ("own-database-passwords-replaced", "Info"),
    ("own-database-structure-not-kept", "Error"),
    ("own-database-unavailable", "Warn"),
    ("own-database-unusable", "Warn"),
    ("own-databases-not-checked", "Warn"),
    ("pending-email-bound", "Info"),
    ("pending-email-not-bound", "Warn"),
    ("platform-database", "Info"),
    ("platform-database-connection-ended", "Warn"),
    ("platform-database-created", "Info"),
    ("platform-database-failed", "Error"),
    ("platform-database-open", "Info"),
    ("postgres-version-unsupported", "Warn"),
    ("printed", "Info"),
    ("project-looked-at", "Debug"),
    ("randomness-failed", "Error"),
    ("request", "Info"),
    ("resource-changed", "Info"),
    ("retention-put-back", "Info"),
    ("retention-set", "Info"),
    ("resource-location-changed", "Info"),
    ("resource-login-failed", "Warn"),
    ("resource-login-warning", "Warn"),
    ("resource-logins-replaced", "Info"),
    ("resource-registered", "Info"),
    ("resource-removed", "Info"),
    ("resource-unknown", "Info"),
    ("resource-unusable", "Warn"),
    ("secret-removed", "Info"),
    ("secret-set", "Info"),
    ("session-ended", "Warn"),
    ("sessions-unavailable", "Error"),
    ("set-cookie-dropped", "Warn"),
    ("share-full", "Warn"),
    ("shared-database-unavailable", "Warn"),
    ("sharing-changed", "Info"),
    ("statement-terminated", "Warn"),
    ("storage-available", "Info"),
    ("storage-busy", "Warn"),
    ("storage-root-unusable", "Warn"),
    ("storage-threads-left", "Warn"),
    ("storage-unavailable", "Error"),
    ("structure-unavailable", "Warn"),
    ("structure-unreadable", "Error"),
    ("tls-certificate-loaded", "Info"),
    ("tls-certificate-refused", "Warn"),
    ("tool-credential-ended", "Info"),
    ("tool-sign-in-ended", "Info"),
    ("uncaught", "Error"),
    ("usage-dropped", "Warn"),
    ("usage-write-failed", "Error"),
    ("version-not-loaded", "Info"),
    ("went-back", "Info"),
];

/// Events the contract does not describe (no `"name"` or `` `name` `` in
/// CONTRACT.md). Only shrinks: an event the contract now names leaves it
/// (the test fails on one that is described).
const UNDESCRIBED: [&str; 0] = [];

const PROGRAM_FOLDERS: [&str; 4] = [
    "crates/vibe/src",
    "crates/protocol/src",
    "crates/engine/src",
    "crates/authz/src",
];

fn program() -> Program {
    let mut files = Vec::new();
    for folder in PROGRAM_FOLDERS {
        rust_files(&root().join(folder), &mut files);
    }
    files.sort();
    assert!(files.len() > 80, "the source was not found");
    let sources: Vec<(String, String)> = files
        .into_iter()
        .map(|file| {
            let shown = file.strip_prefix(root()).unwrap().to_str().unwrap();
            (shown.replace('\\', "/"), fs::read_to_string(&file).unwrap())
        })
        .collect();
    records::read(&sources)
}

// ---- Prints and tracing ----

/// The prints that are not allowed, for `found` read from the source.
fn disallowed_prints(found: &Program) -> Vec<String> {
    let mut problems = Vec::new();
    let mut main_prints: Vec<&str> = Vec::new();
    let mut engine_prints: Vec<&str> = Vec::new();
    let mut guard_prints: Vec<&str> = Vec::new();
    for (file, what) in &found.prints {
        if file == LOG || file.starts_with(TOOL) {
            continue;
        }
        if file == MAIN {
            main_prints.push(what);
            continue;
        }
        if file == ENGINE_CHANNELS {
            engine_prints.push(what);
            continue;
        }
        if file == GUARD_CHANNELS {
            guard_prints.push(what);
            continue;
        }
        problems.push(format!(
            "{file} prints ({what}): the program's log is made by `crate::log::report` and \
             written by its one layer (docs/adr/0028); a line printed beside it is not a \
             record, has no level and no `request`"
        ));
    }
    main_prints.sort_unstable();
    let mut expected: Vec<&str> = MAIN_PRINTS.to_vec();
    expected.sort_unstable();
    if !main_prints.is_empty() && main_prints != expected {
        problems.push(format!(
            "{MAIN} prints {main_prints:?} and this test knows {expected:?}: what the program \
             has to say while it serves is a record; a command line's own message is a new \
             line of MAIN_PRINTS"
        ));
    }
    engine_prints.sort_unstable();
    let mut expected: Vec<&str> = ENGINE_CHANNEL_PRINTS.to_vec();
    expected.sort_unstable();
    // Read only where the file is among what was read (the self-tests read
    // one file of their own).
    if !engine_prints.is_empty() && engine_prints != expected {
        problems.push(format!(
            "{ENGINE_CHANNELS} names a standard stream {engine_prints:?} and this test knows \
             {expected:?}, the one that takes standard output as the operations channel. An \
             engine process prints nothing; what it has to say crosses the channels"
        ));
    }
    guard_prints.sort_unstable();
    let mut expected: Vec<&str> = GUARD_CHANNEL_PRINTS.to_vec();
    expected.sort_unstable();
    if !guard_prints.is_empty() && guard_prints != expected {
        problems.push(format!(
            "{GUARD_CHANNELS} names a standard stream {guard_prints:?} and this test knows \
             {expected:?}, the guard's one fixed readiness byte on its private readiness \
             socket, written by write_ready (docs/adr/0048). The guard sends no log; stderr, \
             the print macros or a second print are refused"
        ));
    }
    problems
}

#[test]
fn only_the_log_writes_to_the_program_s_standard_streams() {
    let found = program();
    assert!(found.problems.is_empty(), "{}", found.problems.join("\n"));
    let problems = disallowed_prints(&found);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    assert!(
        found.prints.iter().any(|(file, _)| file == LOG),
        "{LOG}: the writer was not found"
    );
    for (file, known) in [
        (MAIN, MAIN_PRINTS.as_slice()),
        (ENGINE_CHANNELS, ENGINE_CHANNEL_PRINTS.as_slice()),
        (GUARD_CHANNELS, GUARD_CHANNEL_PRINTS.as_slice()),
    ] {
        let mut prints: Vec<&str> = found
            .prints
            .iter()
            .filter(|(path, _)| path == file)
            .map(|(_, what)| what.as_str())
            .collect();
        prints.sort_unstable();
        let mut expected: Vec<&str> = known.to_vec();
        expected.sort_unstable();
        assert_eq!(
            prints, expected,
            "{file}: expected the exception's exact pinned print(s)"
        );
    }
}

/// The `Instrument` trait of `tracing` is what carries a request's span to
/// the future it is served in (ADR 0028); it makes no record and is the one
/// allowed name outside the log.
fn disallowed_tracing(found: &Program) -> Vec<String> {
    found
        .tracing
        .iter()
        .filter(|(file, what)| file != LOG && !what.contains("tracing::Instrument"))
        .map(|(file, what)| {
            format!(
                "{file} {what}: a record is made with `crate::log::report`, and a request's \
                 span with `crate::log::request_span` (docs/adr/0028): one front door, one \
                 shape of record"
            )
        })
        .collect()
}

#[test]
fn only_the_log_makes_tracing_events_and_the_subscriber() {
    let found = program();
    let problems = disallowed_tracing(&found);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
    assert!(
        found.tracing.iter().any(|(file, _)| file == LOG),
        "{LOG}: the layer was not found"
    );
}

#[test]
fn no_other_logging_crate_is_depended_on() {
    let mut manifests = vec!["Cargo.toml".to_owned(), "blackbox/Cargo.toml".to_owned()];
    for entry in fs::read_dir(root().join("crates")).unwrap() {
        let entry = entry.unwrap().path();
        if entry.join("Cargo.toml").is_file() {
            manifests.push(format!(
                "crates/{}/Cargo.toml",
                entry.file_name().unwrap().to_str().unwrap()
            ));
        }
    }
    for manifest_path in manifests {
        let declared = manifest::dependencies(&read(&manifest_path));
        for name in records::FORBIDDEN_CRATES {
            assert!(
                !declared.iter().any(|d| d == name),
                "{manifest_path} depends on `{name}`: the program's log is made through `tracing` \
                 by `crates/vibe/src/log.rs` alone (docs/adr/0028)."
            );
        }
    }
}

// ---- Records ----

/// What is wrong with the events `found` makes, by the rules above; empty
/// when none. `by_name_files` is BY_NAME.
fn event_problems(found: &Program, by_name_files: &[(&str, usize)]) -> Vec<String> {
    let mut problems = found.problems.clone();
    let types: &[RecordType] = &found.types;
    for (at, a) in types.iter().enumerate() {
        for b in &types[at + 1..] {
            if a.event == b.event {
                problems.push(format!(
                    "{} is made by {} ({}) and by {} ({}): one type per event name, in one home",
                    a.event, a.type_name, a.path, b.type_name, b.path
                ));
            }
        }
    }
    for (path, how) in &found.reaches {
        problems.push(format!(
            "{path} reaches `log::record` otherwise than by calling it ({how}): a record is a \
             type (`log::report`)"
        ));
    }
    let mut by_file: BTreeMap<String, usize> = BTreeMap::new();
    for (path, name) in &found.by_name {
        *by_file.entry(path.clone()).or_default() += 1;
        match name {
            None => problems.push(format!(
                "{path} calls `log::record` with a name that is no literal"
            )),
            Some(name) => {
                if types.iter().any(|t| t.event == *name) {
                    problems.push(format!(
                        "{path} makes `{name}` by name and it is also a type: use the type"
                    ));
                }
            }
        }
    }
    let known: Vec<(String, usize)> = by_name_files
        .iter()
        .map(|(f, c)| ((*f).to_owned(), *c))
        .collect();
    let now: Vec<(String, usize)> = by_file.into_iter().collect();
    if known != now {
        problems.push(format!(
            "the callers of `log::record` are not those of BY_NAME (only shrinking: convert \
             the caller to a record type, or lower the row). Now: {now:?}"
        ));
    }
    problems
}

/// Every event made, by type or by name, with its level word.
fn events_made(found: &Program) -> Result<BTreeMap<String, String>, String> {
    let mut events = BTreeMap::new();
    for t in &found.types {
        events.insert(t.event.clone(), t.level.clone());
    }
    // A record made by name has no level of its own any more (the table
    // `level_of` went with the function): one is a problem of
    // `event_problems` (BY_NAME is empty), and is not an event here.
    if let Some((path, _)) = found.by_name.first() {
        return Err(format!(
            "{path} makes a record by name, which has no level since `level_of` was removed \
             ({LOG}): make it a record type"
        ));
    }
    Ok(events)
}

#[test]
fn an_event_has_one_type_one_level_and_no_second_way_in() {
    let found = program();
    assert!(found.types.len() > 30, "the record types were not found");
    let problems = event_problems(&found, &BY_NAME);
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn the_table_of_events_is_what_the_source_makes() {
    let found = program();
    let made = events_made(&found).unwrap();
    let table: BTreeMap<&str, &str> = EVENTS.iter().copied().collect();
    assert_eq!(table.len(), EVENTS.len(), "an event is twice in EVENTS");
    let mut problems = Vec::new();
    for (event, level) in &made {
        match table.get(event.as_str()) {
            None => problems.push(format!("{event} ({level}) is made and is not in EVENTS")),
            Some(row) if row != level => {
                problems.push(format!("{event} is made at {level} and EVENTS says {row}"));
            }
            Some(_) => {}
        }
    }
    for (event, _) in EVENTS {
        if !made.contains_key(event) {
            problems.push(format!("{event} is in EVENTS and nothing makes it"));
        }
    }
    let now: Vec<(&String, &String)> = made.iter().collect();
    assert!(
        problems.is_empty(),
        "{}\nThe events now: {now:?}",
        problems.join("\n")
    );
}

#[test]
fn each_event_is_in_the_contract_or_in_the_table_of_those_that_are_not() {
    let found = program();
    let made = events_made(&found).unwrap();
    let contract = read("blackbox/CONTRACT.md");
    let described = |event: &str| {
        contract.contains(&format!("\"{event}\"")) || contract.contains(&format!("`{event}`"))
    };
    let mut problems = Vec::new();
    for event in made.keys() {
        let listed = UNDESCRIBED.contains(&event.as_str());
        match (described(event), listed) {
            (false, false) => problems.push(format!(
                "{event} is not named in CONTRACT.md and is not in UNDESCRIBED"
            )),
            (true, true) => problems.push(format!(
                "{event} is named in CONTRACT.md: take it out of UNDESCRIBED"
            )),
            _ => {}
        }
    }
    for event in UNDESCRIBED {
        if !made.contains_key(event) {
            problems.push(format!("{event} is in UNDESCRIBED and nothing makes it"));
        }
    }
    let undescribed: BTreeSet<&String> = made.keys().filter(|e| !described(e)).collect();
    assert!(
        problems.is_empty(),
        "{}\nThe events the contract does not name: {undescribed:?}",
        problems.join("\n")
    );
}

// ---- The readers, on samples of each way round ----

fn read_one(path: &str, source: &str) -> Program {
    records::read(&[(path.to_owned(), source.to_owned())])
}

#[test]
fn the_reader_finds_every_form_of_a_record_type() {
    let sample = r#"
log::record_type! {
    /// A thing.
    Thing<'a> = "thing-happened", Warn { a: &'a str }
}
crate::log::record_type! { Other = "other-thing", Debug {} }
impl Record for Hand {
    const LEVEL: Severity = Severity::Error;
    const EVENT: &'static str = "hand-made";
}
impl crate::log::Record for Pathed {
    const EVENT: &'static str = "path-made";
    const LEVEL: crate::log::Severity = crate::log::Severity::Info;
}
use crate::log::Record as R;
impl R for Aliased {
    const EVENT: &'static str = "alias-made";
    const LEVEL: Severity = Severity::Warn;
}
struct Hand { a: u8 }
struct Pathed;
struct Aliased;
fn inside() {
    log::record_type! { InFn = "in-a-fn", Info {} }
}
#[cfg(test)]
mod tests {
    log::record_type! { Skipped = "skipped-in-tests", Info {} }
}
"#;
    let found = read_one("a.rs", sample);
    assert_eq!(found.problems, Vec::<String>::new());
    let mut types: Vec<(&str, &str)> = found
        .types
        .iter()
        .map(|t| (t.event.as_str(), t.level.as_str()))
        .collect();
    types.sort_unstable();
    assert_eq!(
        types,
        vec![
            ("alias-made", "Warn"),
            ("hand-made", "Error"),
            ("in-a-fn", "Info"),
            ("other-thing", "Debug"),
            ("path-made", "Info"),
            ("thing-happened", "Warn"),
        ]
    );
}

#[test]
fn a_record_that_cannot_be_read_fails_and_is_never_skipped() {
    for (sample, why) in [
        (
            "log::record_type! { T = \"a\", Warn, { x: u8 } }",
            "another grammar of the macro",
        ),
        (
            "log::record_type! { T = \"a\", Loud { x: u8 } }",
            "a level that is none",
        ),
        (
            "log::record_type! { T = \"Not Kebab\", Warn { x: u8 } }",
            "an event that is no kebab-case name",
        ),
        (
            "log::record_type! { T = concat!(\"a\", \"b\"), Warn {} }",
            "an event by concat!",
        ),
        (
            "impl Record for T { const EVENT: &'static str = concat!(\"a\", \"b\"); const LEVEL: Severity = Severity::Info; } struct T;",
            "a hand EVENT by concat!",
        ),
        (
            "const NAME: &str = \"a\"; impl Record for T { const EVENT: &'static str = NAME; const LEVEL: Severity = Severity::Info; } struct T;",
            "a hand EVENT by an alias const",
        ),
        (
            "impl Record for T { const EVENT: &'static str = \"a-b\"; const LEVEL: Severity = LEVELS; } struct T;",
            "a hand LEVEL that is no Severity::Word",
        ),
        (
            "impl Record for T { const EVENT: &'static str = \"a-b\"; } struct T;",
            "a hand impl without LEVEL",
        ),
        (
            "impl Record for T { const EVENT: &'static str = \"A_B\"; const LEVEL: Severity = Severity::Info; } struct T;",
            "a hand EVENT that is no kebab-case name",
        ),
    ] {
        let found = read_one("a.rs", sample);
        assert!(!found.problems.is_empty(), "{why}: {sample}");
    }
}

#[test]
fn a_record_cannot_write_event_or_time_ms() {
    let clean = read_one(
        "a.rs",
        "log::record_type! { T = \"a-b\", Info { who: u8, #[serde(rename = \"for\")] what: u8 } }",
    );
    assert_eq!(clean.problems, Vec::<String>::new());
    for sample in [
        "log::record_type! { T = \"a-b\", Info { event: u8 } }",
        "log::record_type! { T = \"a-b\", Info { time_ms: u8 } }",
        "log::record_type! { T = \"a-b\", Info { #[serde(rename = \"event\")] what: u8 } }",
        "log::record_type! { T = \"a-b\", Info { #[serde(rename(serialize = \"time_ms\"))] what: u8 } }",
        "log::record_type! { T = \"a-b\", Info { #[serde(flatten)] more: Body } } #[derive(Serialize)] struct Body { event: u8 }",
        "log::record_type! { T = \"a-b\", Info { #[serde(flatten)] more: Body } } #[derive(Serialize)] #[serde(untagged)] enum Body { One { a: u8 }, Two { time_ms: u8 } }",
        "log::record_type! { T = \"a-b\", Info { #[serde(flatten)] more: Body } } #[derive(Serialize)] #[serde(tag = \"event\")] enum Body { One { a: u8 } }",
        "log::record_type! { T = \"a-b\", Info { #[serde(flatten)] more: Elsewhere } }",
        "impl Record for T { const EVENT: &'static str = \"a-b\"; const LEVEL: Severity = Severity::Info; } struct T { event: u8 }",
    ] {
        let found = read_one("a.rs", sample);
        assert!(!found.problems.is_empty(), "{sample}");
    }
    let skipped = read_one(
        "a.rs",
        "log::record_type! { T = \"a-b\", Info { #[serde(skip)] event: u8, #[serde(rename = \"fine\")] time_ms: u8 } }",
    );
    assert_eq!(skipped.problems, Vec::<String>::new());
    assert_eq!(
        records::members_of(
            "struct B { a: u8, #[serde(rename = \"z\")] b: u8, #[serde(skip)] c: u8 }",
            "B"
        ),
        Ok(vec!["a".to_owned(), "z".to_owned()])
    );
}

#[test]
fn the_by_name_function_is_found_by_every_way_to_reach_it() {
    let counted = |sample: &str| {
        let found = read_one("a.rs", sample);
        (found.by_name.len(), found.reaches.len())
    };
    // Calls.
    assert_eq!(counted("fn f() { log::record(\"a\", 1); }"), (1, 0));
    assert_eq!(counted("fn f() { crate::log::record(\"a\", 1); }"), (1, 0));
    assert_eq!(counted("fn f() { vibe::log::record(\"a\", 1); }"), (1, 0));
    // An import is a reach of its own, and the call through it is counted.
    assert_eq!(
        counted("use crate::log::record as r; fn f() { r(\"a\", 1); }"),
        (1, 1)
    );
    assert_eq!(
        counted("use crate::log as l; fn f() { l::record(\"a\", 1); }"),
        (1, 0)
    );
    assert_eq!(
        counted("use crate::log::{self as l}; fn f() { l::record(\"a\", 1); }"),
        (1, 0)
    );
    assert_eq!(
        counted("use crate::log::*; fn f() { record(\"a\", 1); }"),
        (1, 1)
    );
    // Reaches that are no call.
    assert_eq!(counted("use crate::log::record;"), (0, 1));
    assert_eq!(counted("use crate::log::{self, record};"), (0, 1));
    assert_eq!(counted("pub use crate::log::{Severity, record};"), (0, 1));
    assert_eq!(counted("fn f() { let g = log::record; }"), (0, 1));
    assert_eq!(counted("fn f() { go(crate::log::record); }"), (0, 1));
    // Inside a macro's arguments, parsed or not.
    assert_eq!(counted("fn f() { vec![log::record(\"a\", 1)]; }"), (1, 0));
    assert_eq!(counted("fn f() { m!(log::record, 1); }"), (0, 1));
    assert_eq!(counted("fn f() { m!(=> log::record); }"), (0, 1));
    // Not the by-name function.
    assert_eq!(counted("fn f() { log::report(&x); }"), (0, 0));
    assert_eq!(counted("use crate::log::{self, Record, report};"), (0, 0));
    assert_eq!(
        counted("log::record_type! { T = \"a-b\", Info {} }"),
        (0, 0)
    );
    assert_eq!(
        counted("#[cfg(test)] mod t { fn f() { log::record(\"a\", 1); } }"),
        (0, 0)
    );
    let named = read_one(
        "a.rs",
        "fn f() { log::record(event, 1); log::record(\"x\", 2); }",
    );
    assert_eq!(
        named.by_name,
        vec![
            ("a.rs".to_owned(), None),
            ("a.rs".to_owned(), Some("x".to_owned()))
        ]
    );
}

#[test]
fn every_way_to_print_is_found() {
    let prints = |sample: &str| read_one("a.rs", sample).prints.len();
    for sample in [
        "fn f() { println!(\"x\"); }",
        "fn f() { eprintln!(\"x\"); }",
        "fn f() { print!(\"x\"); eprint!(\"x\"); }",
        "fn f() { dbg!(1); }",
        "fn f() { std::println!(\"x\"); }",
        "fn f() { std::io::stderr().write_all(b\"x\"); }",
        "fn f() { std::io::stdout(); }",
        "use std::io; fn f() { io::stdout(); }",
        "use std::io::{self as i}; fn f() { i::stderr(); }",
        "use std::io::stderr; fn f() { stderr(); }",
        "use std::io::stderr as e; fn f() { e(); }",
        "use std::io::*; fn f() { stdout(); }",
        "use std::io; fn f() { let out = io::stdout(); }",
        "use std::io; fn f() { go(io::stderr); }",
        "use std::io; fn f() { xs.iter().for_each(io::stdout); }",
        "use std::io; struct S { out: io::Stdout }",
        "fn f() { writeln!(std::io::stderr(), \"x\"); }",
        "fn f() { let _ = format_args!(\"{}\", { println!(\"x\"); 1 }); }",
        "macro_rules! m { () => { eprintln!(\"x\") } }",
        "fn f() { m!(=> std::io::stdout()); }",
    ] {
        assert!(prints(sample) > 0, "{sample}");
    }
    for sample in [
        "fn f() { let stdout = 1; }",
        "fn f() { writeln!(out, \"x\"); }",
        "fn f() { format!(\"x\"); }",
        "#[cfg(test)] mod t { fn f() { println!(\"x\"); } }",
        "#[test] fn t() { eprintln!(\"x\"); }",
    ] {
        assert_eq!(prints(sample), 0, "{sample}");
    }
}

#[test]
fn every_use_of_tracing_and_the_log_crate_is_found() {
    let tracing = |sample: &str| read_one("a.rs", sample).tracing.len();
    for sample in [
        "fn f() { tracing::info!(\"x\"); }",
        "use tracing::{info, warn}; fn f() { info!(\"x\"); }",
        "use tracing::event; fn f() { event!(Level::INFO, \"x\"); }",
        "use tracing as t; fn f() { t::warn!(\"x\"); }",
        "use tracing::*; fn f() { let _ = 1; }",
        "use tracing::info as i; fn f() { i!(\"x\"); }",
        "fn f() { tracing::dispatcher::get_default(|_| ()); }",
        "use tracing_subscriber::Registry;",
        "fn f() { tracing_subscriber::fmt::init(); }",
        "#[tracing::instrument] fn f() {}",
        "use tracing::instrument; #[instrument] fn f() {}",
        "fn f() { log::info!(\"x\"); }",
        "fn f() { log::warn!(\"x\"); }",
        "macro_rules! m { () => { tracing::info!(\"x\") } }",
        "fn f() { m!(=> tracing::info!(\"x\")); }",
    ] {
        assert!(tracing(sample) > 0, "{sample}");
    }
    for sample in [
        "use crate::log; fn f() { log::report(&x); let s = log::request_span(\"i\"); }",
        "#[cfg(test)] mod t { fn f() { tracing::info!(\"x\"); } }",
    ] {
        assert_eq!(tracing(sample), 0, "{sample}");
    }
}

#[test]
fn the_exceptions_are_counted_and_the_rest_fails() {
    let found = read_one;
    // A print in a file that is not an exception fails; in the tool it does not.
    assert!(
        !disallowed_prints(&found(
            "crates/vibe/src/x.rs",
            "fn f() { println!(\"x\"); }"
        ))
        .is_empty()
    );
    let in_tool = disallowed_prints(&found(
        "crates/vibe/src/tool/x.rs",
        "fn f() { println!(\"x\"); }",
    ));
    assert!(in_tool.iter().all(|p| p.contains(MAIN)), "{in_tool:?}");
    // Replacing one of main.rs's prints is seen, though the count is the same.
    let same = "fn say_on_stderr() { std::io::stderr(); } fn version() { std::io::stdout(); } fn write_out() { std::io::stdout(); }";
    assert!(
        disallowed_prints(&found(MAIN, same)).is_empty(),
        "{:?}",
        disallowed_prints(&found(MAIN, same))
    );
    let replaced = same.replace(
        "fn write_out() { std::io::stdout(); }",
        "fn write_out() { std::io::stderr(); }",
    );
    assert!(!disallowed_prints(&found(MAIN, &replaced)).is_empty());
    // Tracing is allowed in the log file only.
    assert!(disallowed_tracing(&found(LOG, "fn f() { tracing::info!(\"x\"); }")).is_empty());
    assert!(
        !disallowed_tracing(&found(
            "crates/vibe/src/x.rs",
            "fn f() { tracing::info!(\"x\"); }"
        ))
        .is_empty()
    );
    // The by-name callers.
    let one = found("crates/vibe/src/x.rs", "fn f() { log::record(\"a\", 1); }");
    assert!(!event_problems(&one, &[]).is_empty());
    assert!(event_problems(&one, &[("crates/vibe/src/x.rs", 1)]).is_empty());
    let two_events = records::read(&[(
        "a.rs".to_owned(),
        "log::record_type! { A = \"same-name\", Info {} } log::record_type! { B = \"same-name\", Warn {} }".to_owned(),
    )]);
    assert!(!event_problems(&two_events, &[]).is_empty());
}

#[test]
fn the_guard_readiness_print_is_the_only_guard_exception() {
    let allowed =
        "fn write_ready() { let mut out = std::io::stdout().lock(); let _ = out.flush(); }";
    let accepted = read_one(GUARD_CHANNELS, allowed);
    assert!(
        disallowed_prints(&accepted).is_empty(),
        "{:?}",
        disallowed_prints(&accepted)
    );
    assert_eq!(
        accepted.prints,
        vec![(
            GUARD_CHANNELS.to_owned(),
            GUARD_CHANNEL_PRINTS[0].to_owned()
        )]
    );
    for (why, sample) in [
        (
            "a second stdout in write_ready",
            "fn write_ready() { let _ = std::io::stdout(); let _ = std::io::stdout(); }",
        ),
        (
            "a second stdout in another guard function",
            "fn write_ready() { let _ = std::io::stdout(); } fn again() { let _ = std::io::stdout(); }",
        ),
        (
            "stderr in write_ready",
            "fn write_ready() { let _ = std::io::stderr(); }",
        ),
        (
            "stdout in a different guard function",
            "fn write_ready() { let _ = std::io::stdout(); } fn other() { let _ = std::io::stdout(); }",
        ),
        (
            "stderr beside stdout in write_ready",
            "fn write_ready() { let _ = std::io::stdout(); let _ = std::io::stderr(); }",
        ),
        (
            "a println! in guard.rs",
            "fn write_ready() { let _ = std::io::stdout(); } fn helper() { println!(\"ready\"); }",
        ),
        (
            "a print! in guard.rs",
            "fn write_ready() { let _ = std::io::stdout(); } fn helper() { print!(\"ready\"); }",
        ),
    ] {
        let found = read_one(GUARD_CHANNELS, sample);
        assert!(
            !found.prints.is_empty(),
            "{why}: the sample did not print: {sample}"
        );
        assert!(
            !disallowed_prints(&found).is_empty(),
            "{why}: the guard exception accepted a second or wrong print: {sample}"
        );
    }
    // The existing engine exception remains exact and independent.
    let engine = read_one(
        ENGINE_CHANNELS,
        "fn output() { let _ = std::io::stdout(); }",
    );
    assert!(disallowed_prints(&engine).is_empty());
    let bad_engine = read_one(
        ENGINE_CHANNELS,
        "fn output() { let _ = std::io::stdout(); let _ = std::io::stderr(); }",
    );
    assert!(!disallowed_prints(&bad_engine).is_empty());
}

#[test]
fn a_manifest_is_read_as_toml_in_every_form_of_a_dependency() {
    let manifest = r#"
[package]
name = "x"
log = "not a dependency, a package key"

[dependencies]
serde = "1"
slog = "2"
renamed = { package = "env_logger", version = "0.11" }
multi = { version = "1",
  package = "fern" }
tracing.workspace = true
simplelog.workspace = true

[dependencies.flexi_logger]
version = "0.1"

[dependencies.other]
package = "log4rs"
version = "1"

[dev-dependencies]
log = { workspace = true }

[target.'cfg(unix)'.dependencies]
"tracing-log" = "0.2"

[workspace.dependencies]
quiet = "1"
"#;
    let declared = manifest::dependencies(manifest);
    for name in records::FORBIDDEN_CRATES {
        assert!(declared.iter().any(|d| d == name), "{name} in {declared:?}");
    }
    for fine in ["serde", "tracing", "quiet"] {
        assert!(declared.iter().any(|d| d == fine), "{fine} in {declared:?}");
    }
    assert!(!declared.iter().any(|d| d == "x"));
}
