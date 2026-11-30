//! A JSON shape is a type (AGENTS.md, Rust rule 15; docs/adr/0029): what the
//! program writes as JSON is a type that derives `Serialize`, what it reads
//! is one that derives `Deserialize`, and the writer and the reader share it.
//! This reads the program's source and counts, per file, the four forms that
//! decision ends:
//!
//! - `json!(`: an object written by hand;
//! - `Value` and `Map` (`serde_json::Value`, `Value::`, `: Value`,
//!   `<Value>`, `&Value`, `serde_json::Map`, `Map<String`..): a value read by
//!   walking it. Counted as the words `Value` and `Map`;
//! - `.get("` in a file that mentions `serde_json`: a member read by name;
//! - `to_value(` and `from_value(`: a type turned into a `Value` and back;
//! - in a file that mentions `serde_json` or `Value`: `.pointer(`,
//!   `.as_object(` and `.as_array(`, and indexing by a string literal
//!   (`x["key"]`): the other ways to read a member by its name.
//!
//! The source is read without its comments (whole lines, trailing `//` and
//! `/* */`, never one inside a string) and without its test modules, cut by
//! matching braces, so that code after a test module is read too
//! (`support::code_of`).
//!
//! `crates/vibe/src/open.rs` is the one home of `Value` (the type `Open`) and
//! is not counted. Each of the four counts has a table below of the files that
//! still have some, with their number, and the number must be exact: a file
//! with more fails, a file not in the table that has any fails, and a file
//! with fewer fails too until the number is lowered, so the tables only
//! shrink. Each batch of ADR 0029 lowers the numbers of the files it cleans.
//!
//! Not read: the engine, the runner, `main.rs`, `boundary.rs` and
//! `tool/project_tools.rs`, which ADR 0024 is rewriting (the same five as
//! `structure_errors.rs`), vendored code, comments and test modules. Files
//! only: nothing is built.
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

/// Not read until ADR 0024's rewrite is done.
const NOT_READ: [&str; 5] = [
    "crates/vibe/src/engine/",
    "crates/vibe/src/runner/",
    "crates/vibe/src/main.rs",
    "crates/vibe/src/boundary.rs",
    "crates/vibe/src/tool/project_tools.rs",
];

/// The one file that may hold a `Value`: the type `Open`.
const OPEN: &str = "crates/vibe/src/open.rs";

/// `json!(` by file.
const JSON_MACRO: [(&str, usize); 70] = [
    ("crates/vibe/src/answer.rs", 2),
    ("crates/vibe/src/api/admin.rs", 2),
    ("crates/vibe/src/api/applications.rs", 10),
    ("crates/vibe/src/api/credentials.rs", 2),
    ("crates/vibe/src/api/outbound.rs", 2),
    ("crates/vibe/src/api/resources.rs", 18),
    ("crates/vibe/src/app_logs.rs", 1),
    ("crates/vibe/src/credentials.rs", 3),
    ("crates/vibe/src/dashboard/admin.rs", 2),
    ("crates/vibe/src/dashboard/mod.rs", 2),
    ("crates/vibe/src/executor/identity.rs", 1),
    ("crates/vibe/src/executor/mod.rs", 2),
    ("crates/vibe/src/gateway/fetch.rs", 14),
    ("crates/vibe/src/gateway/mod.rs", 22),
    ("crates/vibe/src/gateway/storage.rs", 12),
    ("crates/vibe/src/gateway/transaction.rs", 10),
    ("crates/vibe/src/ingress.rs", 3),
    ("crates/vibe/src/log.rs", 1),
    ("crates/vibe/src/oidc/connection.rs", 4),
    ("crates/vibe/src/oidc/provider.rs", 2),
    ("crates/vibe/src/oidc/sessions.rs", 4),
    ("crates/vibe/src/oidc/tool.rs", 3),
    ("crates/vibe/src/open_files.rs", 2),
    ("crates/vibe/src/outbound/mod.rs", 1),
    ("crates/vibe/src/own_db/history.rs", 1),
    ("crates/vibe/src/own_db/known.rs", 1),
    ("crates/vibe/src/own_db/migrate.rs", 2),
    ("crates/vibe/src/own_db/mod.rs", 3),
    ("crates/vibe/src/own_db/provision.rs", 3),
    ("crates/vibe/src/own_db/relay.rs", 1),
    ("crates/vibe/src/own_db/structure.rs", 5),
    ("crates/vibe/src/own_tls.rs", 2),
    ("crates/vibe/src/platform_db/mod.rs", 3),
    ("crates/vibe/src/platform_db/pool.rs", 1),
    ("crates/vibe/src/registry/admin.rs", 1),
    ("crates/vibe/src/registry/memory.rs", 1),
    ("crates/vibe/src/registry/mod.rs", 1),
    ("crates/vibe/src/registry/versions.rs", 1),
    ("crates/vibe/src/resources/check.rs", 2),
    ("crates/vibe/src/resources/grants.rs", 2),
    ("crates/vibe/src/resources/mod.rs", 1),
    ("crates/vibe/src/resources/read_back.rs", 2),
    ("crates/vibe/src/resources/register.rs", 2),
    ("crates/vibe/src/resources/resource.rs", 3),
    ("crates/vibe/src/server.rs", 1),
    ("crates/vibe/src/shares.rs", 1),
    ("crates/vibe/src/storage/directory.rs", 3),
    ("crates/vibe/src/storage/files.rs", 2),
    ("crates/vibe/src/structure/catalogs.rs", 2),
    ("crates/vibe/src/tool/admin.rs", 19),
    ("crates/vibe/src/tool/browser.rs", 2),
    ("crates/vibe/src/tool/check.rs", 17),
    ("crates/vibe/src/tool/data_loss.rs", 5),
    ("crates/vibe/src/tool/deploy.rs", 27),
    ("crates/vibe/src/tool/generate.rs", 3),
    ("crates/vibe/src/tool/local/control.rs", 6),
    ("crates/vibe/src/tool/local/dev.rs", 7),
    ("crates/vibe/src/tool/local/mod.rs", 16),
    ("crates/vibe/src/tool/local/postgres.rs", 1),
    ("crates/vibe/src/tool/local/rows.rs", 2),
    ("crates/vibe/src/tool/local/run.rs", 9),
    ("crates/vibe/src/tool/local/standins.rs", 4),
    ("crates/vibe/src/tool/logs.rs", 2),
    ("crates/vibe/src/tool/mod.rs", 15),
    ("crates/vibe/src/tool/new.rs", 1),
    ("crates/vibe/src/tool/pull.rs", 5),
    ("crates/vibe/src/tool/sharing.rs", 7),
    ("crates/vibe/src/tool/versions.rs", 5),
    ("crates/vibe/src/usage.rs", 2),
    ("crates/vibe/src/user.rs", 1),
];

/// The words `Value` and `Map` by file.
const VALUE_AND_MAP: [(&str, usize); 56] = [
    ("crates/vibe/src/api/admin.rs", 10),
    ("crates/vibe/src/api/applications.rs", 4),
    ("crates/vibe/src/api/forms.rs", 1),
    ("crates/vibe/src/api/query.rs", 17),
    ("crates/vibe/src/api/resources.rs", 6),
    ("crates/vibe/src/app_logs.rs", 3),
    ("crates/vibe/src/check.rs", 12),
    ("crates/vibe/src/dashboard/admin.rs", 8),
    ("crates/vibe/src/dashboard/admin_pages.rs", 6),
    ("crates/vibe/src/executor/mod.rs", 7),
    ("crates/vibe/src/executor/wire.rs", 11),
    ("crates/vibe/src/gateway/fetch.rs", 23),
    ("crates/vibe/src/gateway/mod.rs", 76),
    ("crates/vibe/src/gateway/storage.rs", 45),
    ("crates/vibe/src/gateway/transaction.rs", 10),
    ("crates/vibe/src/log.rs", 15),
    ("crates/vibe/src/oidc/connection.rs", 7),
    ("crates/vibe/src/oidc/provider.rs", 11),
    ("crates/vibe/src/oidc/sessions.rs", 2),
    ("crates/vibe/src/oidc/token.rs", 33),
    ("crates/vibe/src/oidc/tool.rs", 6),
    ("crates/vibe/src/outbound/request.rs", 20),
    ("crates/vibe/src/own_db/history.rs", 32),
    ("crates/vibe/src/own_db/migrate.rs", 1),
    ("crates/vibe/src/own_db/structure.rs", 3),
    ("crates/vibe/src/own_tls.rs", 2),
    ("crates/vibe/src/registry/admin.rs", 2),
    ("crates/vibe/src/registry/applications.rs", 2),
    ("crates/vibe/src/registry/rows.rs", 6),
    ("crates/vibe/src/registry/types.rs", 8),
    ("crates/vibe/src/registry/versions.rs", 7),
    ("crates/vibe/src/resources/check.rs", 3),
    ("crates/vibe/src/storage/directory.rs", 2),
    ("crates/vibe/src/structure/catalogs.rs", 7),
    ("crates/vibe/src/tool/admin.rs", 77),
    ("crates/vibe/src/tool/browser.rs", 3),
    ("crates/vibe/src/tool/check.rs", 27),
    ("crates/vibe/src/tool/client.rs", 2),
    ("crates/vibe/src/tool/data_loss.rs", 6),
    ("crates/vibe/src/tool/deploy.rs", 23),
    ("crates/vibe/src/tool/generate.rs", 3),
    ("crates/vibe/src/tool/local/control.rs", 11),
    ("crates/vibe/src/tool/local/dev.rs", 12),
    ("crates/vibe/src/tool/local/mod.rs", 11),
    ("crates/vibe/src/tool/local/page.rs", 1),
    ("crates/vibe/src/tool/local/postgres.rs", 4),
    ("crates/vibe/src/tool/local/run.rs", 15),
    ("crates/vibe/src/tool/local/standins.rs", 9),
    ("crates/vibe/src/tool/logs.rs", 4),
    ("crates/vibe/src/tool/mod.rs", 20),
    ("crates/vibe/src/tool/outbound.rs", 6),
    ("crates/vibe/src/tool/pull.rs", 5),
    ("crates/vibe/src/tool/sharing.rs", 21),
    ("crates/vibe/src/tool/test_users.rs", 1),
    ("crates/vibe/src/tool/versions.rs", 3),
    ("crates/vibe/src/user.rs", 2),
];

/// `.get("` by file, in files that mention `serde_json`.
const GET_BY_NAME: [(&str, usize); 26] = [
    ("crates/vibe/src/api/admin.rs", 1),
    ("crates/vibe/src/api/forms.rs", 9),
    ("crates/vibe/src/check.rs", 9),
    ("crates/vibe/src/dashboard/admin.rs", 2),
    ("crates/vibe/src/dashboard/admin_pages.rs", 3),
    ("crates/vibe/src/gateway/mod.rs", 17),
    ("crates/vibe/src/gateway/storage.rs", 3),
    ("crates/vibe/src/oidc/provider.rs", 5),
    ("crates/vibe/src/oidc/token.rs", 16),
    ("crates/vibe/src/outbound/request.rs", 9),
    ("crates/vibe/src/registry/types.rs", 3),
    ("crates/vibe/src/storage/directory.rs", 1),
    ("crates/vibe/src/tool/admin.rs", 45),
    ("crates/vibe/src/tool/check.rs", 10),
    ("crates/vibe/src/tool/deploy.rs", 6),
    ("crates/vibe/src/tool/local/control.rs", 6),
    ("crates/vibe/src/tool/local/dev.rs", 3),
    ("crates/vibe/src/tool/local/postgres.rs", 1),
    ("crates/vibe/src/tool/local/run.rs", 2),
    ("crates/vibe/src/tool/local/standins.rs", 3),
    ("crates/vibe/src/tool/mod.rs", 5),
    ("crates/vibe/src/tool/outbound.rs", 4),
    ("crates/vibe/src/tool/pull.rs", 1),
    ("crates/vibe/src/tool/sharing.rs", 11),
    ("crates/vibe/src/tool/test_users.rs", 13),
    ("crates/vibe/src/tool/versions.rs", 1),
];

/// `.pointer(` by file, in files that mention `serde_json` or `Value`.
const POINTER: [(&str, usize); 1] = [("crates/vibe/src/tool/check.rs", 1)];

/// `.as_object(` and `.as_array(` by file, in files that mention
/// `serde_json` or `Value`.
const AS_OBJECT_OR_ARRAY: [(&str, usize); 12] = [
    ("crates/vibe/src/check.rs", 1),
    ("crates/vibe/src/gateway/mod.rs", 4),
    ("crates/vibe/src/oidc/token.rs", 2),
    ("crates/vibe/src/outbound/request.rs", 1),
    ("crates/vibe/src/own_db/structure.rs", 1),
    ("crates/vibe/src/structure/catalogs.rs", 2),
    ("crates/vibe/src/tool/admin.rs", 2),
    ("crates/vibe/src/tool/local/dev.rs", 1),
    ("crates/vibe/src/tool/local/mod.rs", 9),
    ("crates/vibe/src/tool/local/page.rs", 1),
    ("crates/vibe/src/tool/local/run.rs", 3),
    ("crates/vibe/src/tool/mod.rs", 1),
];

/// Indexing by a string literal (`x["key"]`) by file, in files that
/// mention `serde_json` or `Value`.
const INDEX_BY_NAME: [(&str, usize); 8] = [
    ("crates/vibe/src/api/admin.rs", 1),
    ("crates/vibe/src/dashboard/admin.rs", 3),
    ("crates/vibe/src/tool/data_loss.rs", 1),
    ("crates/vibe/src/tool/local/dev.rs", 8),
    ("crates/vibe/src/tool/local/mod.rs", 32),
    ("crates/vibe/src/tool/local/page.rs", 2),
    ("crates/vibe/src/tool/local/rows.rs", 1),
    ("crates/vibe/src/tool/local/run.rs", 1),
];

/// `to_value(` and `from_value(` by file.
const TO_AND_FROM_VALUE: [(&str, usize); 3] = [
    ("crates/vibe/src/check.rs", 1),
    ("crates/vibe/src/registry/versions.rs", 2),
    ("crates/vibe/src/tool/local/run.rs", 2),
];

/// The program's source that is read: its path from the repository's root
/// and its text without comments and without its test module.
fn sources() -> Vec<(String, String)> {
    let mut files = Vec::new();
    for folder in ["crates/vibe/src", "crates/authz/src"] {
        rust_files(&root().join(folder), &mut files);
    }
    files.sort();
    let mut read = Vec::new();
    for file in files {
        let shown = file
            .strip_prefix(root())
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/");
        if shown == OPEN || NOT_READ.iter().any(|not| shown.starts_with(not)) {
            continue;
        }
        let whole = fs::read_to_string(&file).unwrap();
        let code = code_of(&whole);
        read.push((shown, code));
    }
    assert!(read.len() > 80, "the source was not found: {}", read.len());
    read
}

/// Whether `c` can be part of a Rust identifier.
fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// How many times `word` stands alone in `code` (`Value`, not `AValue` or
/// `Values`).
fn words(code: &str, word: &str) -> usize {
    let mut found = 0;
    let mut from = 0;
    while let Some(at) = code[from..].find(word) {
        let start = from + at;
        let end = start + word.len();
        let before = code[..start].chars().next_back();
        let after = code[end..].chars().next();
        if !before.is_some_and(is_word) && !after.is_some_and(is_word) {
            found += 1;
        }
        from = end;
    }
    found
}

/// How many times `needle` is in `code`.
fn occurrences(code: &str, needle: &str) -> usize {
    code.matches(needle).count()
}

fn json_macros(code: &str) -> usize {
    occurrences(code, "json!(")
}

fn values_and_maps(code: &str) -> usize {
    words(code, "Value") + words(code, "Map")
}

fn gets_by_name(code: &str) -> usize {
    if code.contains("serde_json") {
        occurrences(code, ".get(\"")
    } else {
        0
    }
}

/// Whether the file handles JSON values at all.
fn mentions_json(code: &str) -> bool {
    code.contains("serde_json") || words(code, "Value") > 0
}

fn pointers(code: &str) -> usize {
    if mentions_json(code) {
        occurrences(code, ".pointer(")
    } else {
        0
    }
}

fn as_objects_and_arrays(code: &str) -> usize {
    if mentions_json(code) {
        occurrences(code, ".as_object(") + occurrences(code, ".as_array(")
    } else {
        0
    }
}

/// How many `[ "name" ]` (a name of letters, digits and `_`, starting with a
/// letter or `_`, between optional spaces) are in `code`.
fn string_indexes(code: &str) -> usize {
    if !mentions_json(code) {
        return 0;
    }
    let chars: Vec<char> = code.chars().collect();
    let mut found = 0;
    for (at, c) in chars.iter().enumerate() {
        if *c != '[' {
            continue;
        }
        let mut i = at + 1;
        while chars.get(i).is_some_and(|c| c.is_whitespace()) {
            i += 1;
        }
        if chars.get(i) != Some(&'"') {
            continue;
        }
        i += 1;
        let start = i;
        while chars
            .get(i)
            .is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_')
        {
            i += 1;
        }
        if i == start || chars[start].is_ascii_digit() || chars.get(i) != Some(&'"') {
            continue;
        }
        i += 1;
        while chars.get(i).is_some_and(|c| c.is_whitespace()) {
            i += 1;
        }
        if chars.get(i) == Some(&']') {
            found += 1;
        }
    }
    found
}

fn to_and_from_value(code: &str) -> usize {
    occurrences(code, "to_value(") + occurrences(code, "from_value(")
}

/// Fails when the counts of `form` are not exactly the table's, saying every
/// file that is off and what to do, and giving the table as it is now.
fn check(form: &str, counted: fn(&str) -> usize, table: &[(&str, usize)], instead: &str) {
    let allowed: BTreeMap<&str, usize> = table.iter().copied().collect();
    let mut problems = Vec::new();
    let mut now = Vec::new();
    let mut seen = 0;
    for (file, code) in sources() {
        let has = counted(&code);
        let may = allowed.get(file.as_str()).copied();
        if may.is_some() {
            seen += 1;
        }
        if has > 0 {
            now.push(format!("    (\"{file}\", {has}),"));
        }
        let may = may.unwrap_or(0);
        if has > may {
            problems.push(format!("{file}: {has} of {form}, {may} allowed"));
        } else if has < may {
            problems.push(format!(
                "{file}: {has} of {form}, the table allows {may}: lower its number{}",
                if has == 0 {
                    " (or take the file off)"
                } else {
                    ""
                }
            ));
        }
    }
    assert_eq!(
        seen,
        allowed.len(),
        "a file in the table of {form} no longer exists (or is not read): take it off"
    );
    assert!(
        problems.is_empty(),
        "\n{}\n\nA JSON shape is a type that derives Serialize and Deserialize, shared by its \
         writer and its reader (AGENTS.md rule 15, docs/adr/0029). {instead} The table only \
         shrinks: never raise a number. The table as it stands now:\n{}\n",
        problems.join("\n"),
        now.join("\n")
    );
}

const WRITER: &str = "Make the type in the module that writes the shape (a `*View`, a \
                      `*Body`, a `*File`..) and have the reader name it too.";

#[test]
fn no_object_is_written_by_hand() {
    check(
        "`json!(`",
        json_macros,
        &JSON_MACRO,
        &format!("Do not write the object with `json!`. {WRITER}"),
    );
}

#[test]
fn no_value_is_walked() {
    check(
        "`Value` and `Map`",
        values_and_maps,
        &VALUE_AND_MAP,
        &format!(
            "Do not name `serde_json::Value` or `Map`. {WRITER} A member of no fixed shape (a \
             cell, a stored value) is an `Open` (crates/vibe/src/open.rs), a member of a typed \
             shape."
        ),
    );
}

#[test]
fn no_member_is_read_by_name() {
    check(
        "`.get(\"..\")` beside serde_json",
        gets_by_name,
        &GET_BY_NAME,
        &format!("Do not read a member by its name. {WRITER}"),
    );
}

#[test]
fn no_pointer_is_followed() {
    check(
        "`.pointer(`",
        pointers,
        &POINTER,
        &format!("Do not follow a path into a value. {WRITER}"),
    );
}

#[test]
fn no_value_is_taken_apart_as_an_object_or_an_array() {
    check(
        "`.as_object(` and `.as_array(`",
        as_objects_and_arrays,
        &AS_OBJECT_OR_ARRAY,
        &format!("Do not take a value apart by hand. {WRITER}"),
    );
}

#[test]
fn no_member_is_indexed_by_a_name() {
    check(
        "indexing by a string literal",
        string_indexes,
        &INDEX_BY_NAME,
        &format!("Do not index a value by a name. {WRITER}"),
    );
}

#[test]
fn no_type_goes_through_a_value() {
    check(
        "`to_value(` and `from_value(`",
        to_and_from_value,
        &TO_AND_FROM_VALUE,
        &format!(
            "Do not turn a type into a `Value` and back: write it with `serde_json::to_vec` or \
             `to_string` and read it with `from_slice` or `from_str`. {WRITER}"
        ),
    );
}

#[test]
fn the_counters_count_what_they_should() {
    let sample = "use serde_json::{Map, Value, json};\n\
        fn a(x: &Value) -> Value { json!({\"a\": 1}) }\n\
        fn b(x: Vec<Value>) -> serde_json::Map<String, Value> { Map::new() }\n\
        let y = json!([]); let z = Values::new(); let w = AValue(1);\n\
        let v = x.get(\"name\"); let h = headers.get(\"x\");\n\
        let t = serde_json::to_value(&a); let u = from_value(v);";
    assert_eq!(json_macros(sample), 2);
    // Value: use, a (twice), b (twice) = 5; Map: use, b (twice) = 3.
    assert_eq!(words(sample, "Value"), 5);
    assert_eq!(words(sample, "Map"), 3);
    assert_eq!(values_and_maps(sample), 8);
    assert_eq!(gets_by_name(sample), 2);
    assert_eq!(gets_by_name("let h = headers.get(\"x\");"), 0);
    assert_eq!(to_and_from_value(sample), 2);
    assert_eq!(words("HeaderMap Values MapOf _Value Value_", "Map"), 0);
}

#[test]
fn the_other_counters_count_what_they_should() {
    let sample = "use serde_json::Value;\n\
        let a = v.pointer(\"/a/b\"); let b = v.as_object(); let c = v.as_array();\n\
        let d = v[\"name\"]; let e = v[ \"x_1\" ]; let f = v[\"a b\"]; let g = v[\"1\"];\n\
        let h = v[name]; let i = [\"a\", \"b\"];";
    assert_eq!(pointers(sample), 1);
    assert_eq!(as_objects_and_arrays(sample), 2);
    assert_eq!(string_indexes(sample), 2);
    // A file with no JSON in it is not counted.
    assert_eq!(pointers("let a = x.pointer(1);"), 0);
    assert_eq!(string_indexes("let d = v[\"name\"];"), 0);
    // A file that names `Value` or `json!` is counted by the table of that form.
    assert_eq!(values_and_maps("fn a(x: &Value) {}"), 1);
    assert_eq!(json_macros("let x = json!({});"), 1);
}

#[test]
fn comments_and_test_modules_are_cut_and_what_follows_is_kept() {
    let source = "fn a() { let u = \"https://x.y\"; // json!({})\n\
        let c = '/'; let l = 'a; /* Value */ b() }\n\
        /// json!(doc)\n\
        #[cfg(test)]\n\
        mod tests {\n    fn t() { let s = \"}\"; json!({}) }\n    mod inner { fn x() {} }\n}\n\
        fn after() { let v: Value = x; }\n\
        #[cfg(test)]\n\
        pub(crate) mod testing { fn y() { json!([]) } }\n\
        fn last() {}\n";
    let code = code_of(source);
    assert!(code.contains("\"https://x.y\""), "{code}");
    assert!(!code.contains("json!"), "{code}");
    assert!(!code.contains("doc"), "{code}");
    assert!(code.contains("let c = '/';"), "{code}");
    assert!(!code.contains("Value */"), "{code}");
    assert!(code.contains("fn after() { let v: Value = x; }"), "{code}");
    assert!(code.contains("fn last() {}"), "{code}");
    assert!(
        !code.contains("mod tests") && !code.contains("testing"),
        "{code}"
    );
    // A test module with no body is not a module to cut.
    assert!(code_of("#[cfg(test)]\nmod x;\nfn z() {}").contains("fn z() {}"));
}
