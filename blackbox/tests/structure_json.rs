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
//! `crates/protocol/src/open.rs` is the one home of `Value` (the type `Open`) and
//! is not counted. Each of the four counts has a table below of the files that
//! still have some, with their number, and the number must be exact: a file
//! with more fails, a file not in the table that has any fails, and a file
//! with fewer fails too until the number is lowered, so the tables only
//! shrink. Each batch of ADR 0029 lowers the numbers of the files it cleans.
//!
//! Not read: vendored code, comments and test modules. Files only: nothing
//! is built.
#![expect(
    clippy::string_slice,
    reason = "source text is sliced at positions found in that same text"
)]

use std::collections::BTreeMap;
use std::fs;

mod support;
use support::{code_of, is_word, root, rust_files};

/// Files not read: none. The engine, the runner, `main.rs`, `boundary.rs`
/// and `tool/project_tools.rs` were skipped until ADR 0024's rewrite; they
/// are read like the rest since 2026-11-30.
const NOT_READ: [&str; 0] = [];

/// The one file that may hold a `Value`: the type `Open`.
const OPEN: &str = "crates/protocol/src/open.rs";

/// `json!(` by file: none. (The tool credential's answer is
/// `tool_credentials::MadeView`, written by `api/credentials.rs` and
/// `oidc/tool.rs` alike; the body of `POST /v1/tool-sign-ins` is
/// `tool/browser.rs`'s `SignInBody`, its secrets written by `hidden::store`.)
const JSON_MACRO: [(&str, usize); 0] = [];

/// The words `Value` and `Map` by file.
///
/// Named exceptions, each a value of no fixed shape or an interface an
/// excluded file still uses:
/// `api/error.rs` (`serde_path_to_error::Segment::Map`, the other crate's
/// variant, named in a `match`: not a JSON value),
/// `check.rs` (the SQL parser's whole node tree, walked by node kind: the
/// crate's own `ParseResult::nodes()` descends into 39 node kinds and skips
/// the rest, so a call inside `ARRAY[..]`, an indirection, a `FILTER` or a
/// `COLLATE` is not visited; the unit test
/// `the_crates_typed_walk_misses_calls_the_check_must_see` shows each, and
/// fails when a version of the crate visits them; a check that must fail
/// closed walks the tree whole, as JSON), and
/// `engine/src/host.rs` (the vendored runtime's `OperationsHandler`, whose
/// `handle_binding_invoke` takes the arguments as a `serde_json::Value` and
/// answers `InvokeResult::Value`: the one place a value crosses between the
/// program's `Open` and the vendored signature, `Open::from` in and
/// `to_runtime` out; the signature is the vendored runtime's, under
/// `vendor/`, which AGENTS.md leaves as it was written).
/// Since the last pass (2026-11-30) the gateway takes and answers `Open`
/// (`gateway::Args`, `Said`, the `Gateway` trait, `outbound::request::read`,
/// `HistoryAnswer.answer`): `gateway/{args,fetch,mod,wire}.rs`,
/// `outbound/request.rs` and `own_db/history.rs` (27 together) are off the
/// table.
/// (`tool/data_loss.rs` and `tool/test_users.rs` do not appear: the first's
/// visitor trait names only serde's own `Value`, which the count leaves out;
/// the second holds its tree as its own `Json` type.)
/// Since 2026-11-30 a query's rows are `Open` too: `executor/{mod,wire}.rs`
/// (16) and `structure/catalogs.rs` (7) are off the table. A cell is made by
/// `Open::boolean`, `integer`, `number`, `text` or `default` (null) as it is
/// decoded, a row by `Open::array`, and the answer is a typed head
/// (`RowsHead`, through `Open::from_typed`) with the rows moved in by
/// `Open::with_member`; the catalogs read a cell with `Open::cell` and
/// `cells` (`CellRead`). Measured before deciding (a scratch crate outside
/// the tree, serde_json 1.0.154, opt-level 3, 20 runs, 10,000 rows of 10
/// text cells of 80 bytes, the executor's row limit and about its 8 MiB):
/// moving the rows into the answer took 1.9 µs (median), a typed shape
/// serialised into a value (`serde_json::to_value`, a copy of every cell)
/// 1.6 ms and a second 8 MB held at once, and typed cells moved into values
/// by one conversion 1.9 ms. `Open` holds the cell as the value it is, so
/// the rows are moved, as before, and nothing is written twice.
const VALUE_AND_MAP: [(&str, usize); 3] = [
    ("crates/vibe/src/api/error.rs", 1),
    ("crates/vibe/src/check.rs", 11),
    ("crates/engine/src/host.rs", 3),
];

/// `.get("` by file, in files that mention `serde_json`: `check.rs` (the
/// parser's tree, above). (`tool/test_users.rs` reads the file a person
/// edits as types, each member an `open::Member`, since the last pass; it
/// enters its ordered tree by a name only to write.)
const GET_BY_NAME: [(&str, usize); 1] = [("crates/vibe/src/check.rs", 9)];

/// `.pointer(` by file, in files that mention `serde_json` or `Value`.
const POINTER: [(&str, usize); 0] = [];

/// `.as_object(` and `.as_array(` by file, in files that mention
/// `serde_json` or `Value`. (`structure/catalogs.rs` 2 went on 2026-11-30:
/// it reads a row's cells with `Open::cell` and `Open::cells`.)
const AS_OBJECT_OR_ARRAY: [(&str, usize); 1] = [("crates/vibe/src/check.rs", 1)];

/// Indexing by a string literal (`x["key"]`) by file, in files that
/// mention `serde_json` or `Value`.
const INDEX_BY_NAME: [(&str, usize); 1] = [("crates/vibe/src/tool/data_loss.rs", 1)];

/// `to_value(` and `from_value(` by file: `check.rs` (the parser's tree,
/// above). A gateway shape is written into its `Open` by `Open::from_typed`
/// (`Said::of`), in `open.rs`.
const TO_AND_FROM_VALUE: [(&str, usize); 1] = [("crates/vibe/src/check.rs", 1)];

/// A `serde_json` reader called by name, or imported so that it can be
/// called by a short name, by file (ADR 0029 and its addendum of
/// 2026-11-30). Every reader of JSON text is in `open.rs`, and each holds the
/// whole text to JSON's rules: a derived reader skips a member its type does
/// not name without checking it is JSON (a number past a float, bytes that
/// are no UTF-8, a lone surrogate, nesting past `serde_json`'s limit of 127
/// levels), so a reader elsewhere would take a text the program refuses as not JSON. The API's
/// body is `open::read_traced` (with the member's path), a drizzle snapshot
/// `open::whole_json_from` and `open::read_seed`, a value of no fixed shape
/// `Open::read`.
///
/// - `log.rs` 1: a record's fields read back from the text `serde_json`
///   wrote on the line before, never an outsider's; a second pass on every
///   record would buy nothing.
const BARE_READERS: [(&str, usize); 1] = [("crates/vibe/src/log.rs", 1)];

/// A column read as `tokio_postgres::types::Json<T>` with a `T` that is not
/// `Open`, by file: `Json<T>` reads the column's text with
/// `serde_json::from_slice`, which skips a member `T` ignores without
/// checking it, and a `jsonb` holds a number as a `numeric`, which reaches
/// past a float. A column an Application or a person fills is read as
/// `Json<Open>` (every member read) and then `Open::to`. Each row here is a
/// column only the program writes, through `Json(&typed)` from the same type,
/// or one its own statement builds with `jsonb_agg(jsonb_build_object(..))`
/// of the platform's tables, never Application data:
///
/// - `registry/versions.rs` 1, `registry/admin.rs` 1 (of 2),
///   `registry/applications.rs` 1 (of 2), `registry/rows.rs` 1 (of 3):
///   `declared_access` and `serving_declared_access`, the
///   `StoredDeclaration` the program wrote at deploy.
/// - `registry/admin.rs` 1, `registry/applications.rs` 1: `contributors`,
///   `registry/rows.rs` 1: `entries`, built by the statement beside them
///   from the registry's own rows.
/// - `registry/rows.rs` 1: `recorded_of`'s `migrations`, the
///   `StoredMigrations` the program wrote.
/// - `own_db/structure.rs` 1: `pending`, the `StoredStructure` the program
///   wrote (`Json(structure)`).
const TYPED_COLUMNS: [(&str, usize); 5] = [
    ("crates/vibe/src/own_db/structure.rs", 1),
    ("crates/vibe/src/registry/admin.rs", 2),
    ("crates/vibe/src/registry/applications.rs", 2),
    ("crates/vibe/src/registry/rows.rs", 3),
    ("crates/vibe/src/registry/versions.rs", 1),
];

/// A hand-written `impl` of `Serialize`, `Deserialize`, `Visitor` or
/// `DeserializeSeed` by file, outside tests (AGENTS.md rule 15, ADR 0029): a
/// validating newtype says `#[serde(try_from = "String")]` (or `from`, or
/// `into`) and a one-member lenient reader says `#[serde(from = "Member<..>")]`;
/// what is left is where a derive cannot say it, each with its reason:
///
/// - `bounded.rs` 3 (moved from `api/forms.rs` with ticket #110, so that the
///   OIDC connection's body reads its list with them too): the bounded
///   containers (`UniqueMap`, `AtMost`, their `Visitor`): a derive reads the
///   whole before the bound, and these stop at it (a body of millions of
///   elements never becomes a `Vec`).
/// - `gateway/args.rs` 2: `OneParam`, which turns the derived `ParamWire`'s
///   failure into the parameter's problem without failing the list (a derived
///   untagged catch-all around it would buffer every parameter again and
///   write a large string into an error per variant: `ParamWire`'s comment),
///   and the put's `BodyReader`, which takes a string by ownership (no copy
///   of a body of up to 8 MiB) and a marker from a map only.
/// - `gateway/wire.rs` 1: `FetchedHeader`, a named pair written as the array
///   `[name, value]` the glue reads, borrowed (`#[serde(into = "[..; 2]")]`
///   needs a `Clone`, a copy of every header of every answer).
/// - `outbound/request.rs` 9: `Piece` and `Slot` (a member of any kind read
///   without failing, never buffered and never written into an error: a
///   derived untagged reader does both, for a value Application code chose),
///   `HeaderPair` (the first two members of a list of any length; a derived
///   pair refuses a third), `HeaderList` (keeps the first 100 and counts the
///   rest, so nothing held grows with the list), `BodyReader` (a string
///   refused past 64 KiB before it is copied, a marker from a map only), each
///   reader with its `Visitor`.
/// - `hidden.rs`: `Stored`, the one place a secret is written (`Hidden` has no
///   `Serialize` by design); `Hidden`'s reader is `#[serde(from = "T")]`.
/// - `log.rs`: the log's line, `event` and `time_ms` merged among the
///   record's fields in byte order in one pass (`#[serde(flatten)]` would
///   write them first, and the line's bytes are the contract).
/// - `open.rs` is not read: it is the one home, and holds `ObjectOnly`, the
///   reader that refuses a sequence where a derived struct reader would take
///   one.
/// - `tool/data_loss.rs` 4: a big file read as a stream with a visitor
///   (`DeserializeSeed` and `Visitor` twice), never held.
/// - `tool/test_users.rs` 3: the ordered tree of the file a person edits,
///   written back with only the Builder's User and Grant changed, every
///   member in the order the person wrote it (`serde_json::Value` sorts the
///   members; the program does not turn on `preserve_order`, which would
///   reorder every `Value` it writes). What the tool reads of the file is
///   read as types (`FileShape`).
///
/// The number must be exact and only goes down.
const HAND_SERDE: [(&str, usize); 8] = [
    ("crates/vibe/src/bounded.rs", 3),
    ("crates/vibe/src/gateway/args.rs", 2),
    ("crates/vibe/src/gateway/wire.rs", 1),
    ("crates/vibe/src/hidden.rs", 1),
    ("crates/vibe/src/log.rs", 1),
    ("crates/vibe/src/outbound/request.rs", 9),
    ("crates/vibe/src/tool/data_loss.rs", 4),
    ("crates/vibe/src/tool/test_users.rs", 3),
];

/// `into_value(` by file: `engine/src/host.rs` 1, `to_runtime`, the one place an
/// answer leaves the program as the vendored runtime's `InvokeResult::Value`.
/// (The gateway takes its arguments and gives its answers as `Open` since the
/// last pass: `runner/host.rs` 2 and `own_db/history.rs` 1 are gone.)
const INTO_VALUE: [(&str, usize); 1] = [("crates/engine/src/host.rs", 1)];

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
    // serde's own associated type (`type Value = ..;`, `Self::Value`,
    // `<V as Visitor>::Value`) is not a `serde_json::Value`.
    // `Self::Values` (a variant of ours) is not `Self::Value`: the needle
    // must end there.
    let ends_there = |needle: &str| {
        code.match_indices(needle)
            .filter(|(at, _)| {
                !code[at + needle.len()..]
                    .chars()
                    .next()
                    .is_some_and(is_word)
            })
            .count()
    };
    let serdes =
        occurrences(code, "type Value =") + ends_there("Self::Value") + ends_there(">::Value");
    (words(code, "Value") + words(code, "Map")).saturating_sub(serdes)
}

/// A `serde_json` reader called by name: `from_slice`, `from_str`,
/// `from_reader` or `Deserializer::from_*`. A struct read from JSON goes
/// through `crate::open::read` (an object only: a derived reader also takes a
/// sequence), a list or an `Open` through `read_any`, the member of a held
/// value through `Open::to_object`.
fn bare_readers(code: &str) -> usize {
    // A `use` is counted once, by `json_imports`, and not again as a path.
    let mut paths = String::new();
    let mut rest = code;
    while let Some(at) = rest.find("use serde_json") {
        paths.push_str(&rest[..at]);
        rest = rest[at..].find(';').map_or("", |end| &rest[at + end..]);
    }
    paths.push_str(rest);
    let called = occurrences(&paths, "serde_json::from_slice")
        + occurrences(&paths, "serde_json::from_str")
        + occurrences(&paths, "serde_json::from_reader")
        + occurrences(&paths, "serde_json::Deserializer::from_")
        + occurrences(&paths, "serde_json::de::")
        + occurrences(&paths, "serde_json::StreamDeserializer");
    called + json_imports(code)
}

/// The `use` of `serde_json` that brings a reader in under a short name
/// (`use serde_json::from_slice;`, `use serde_json::{from_str, Value};`,
/// `use serde_json::Deserializer;`, `use serde_json::de;`, a glob) or the
/// crate under another name (`use serde_json as json;`): one each.
fn json_imports(code: &str) -> usize {
    const READERS: [&str; 6] = [
        "from_slice",
        "from_str",
        "from_reader",
        "Deserializer",
        "StreamDeserializer",
        "de",
    ];
    let mut found = 0;
    for (at, _) in code.match_indices("use serde_json") {
        let rest = &code[at + "use serde_json".len()..];
        let Some(end) = rest.find(';') else {
            continue;
        };
        let item = &rest[..end];
        if item.trim_start().starts_with("as ") || item.contains('*') {
            found += 1;
            continue;
        }
        let names = item.trim_start_matches("::");
        let names = names.trim_start_matches('{').trim_end_matches('}');
        found += names
            .split(',')
            .map(|name| name.split_whitespace().next().unwrap_or(""))
            .map(|name| name.split("::").next().unwrap_or(""))
            .filter(|name| READERS.contains(name))
            .count();
    }
    found
}

/// A `Json<T>` of `tokio_postgres` whose `T` is not `Open`: the column's text
/// read by a derived reader (`TYPED_COLUMNS`).
fn typed_columns(code: &str) -> usize {
    if !code.contains("types::Json") {
        return 0;
    }
    code.match_indices("Json<")
        .filter(|(at, _)| !code[..*at].chars().next_back().is_some_and(is_word))
        .filter(|(at, _)| {
            let inner = &code[at + "Json<".len()..];
            !(inner.starts_with("Open>") || inner.starts_with("crate::open::Open>"))
        })
        .count()
}

/// `into_value(`: an `Open` taken back to a `Value`.
fn into_values(code: &str) -> usize {
    occurrences(code, ".into_value(") + occurrences(code, "Open::into_value")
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

/// The trait names whose hand `impl` is counted.
const SERDE_TRAITS: [&str; 4] = ["Serialize", "Deserialize", "Visitor", "DeserializeSeed"];

/// Collects the `impl`s of the serde traits outside tests, one line each.
#[derive(Default)]
struct HandSerde {
    found: Vec<String>,
}

/// Whether `attrs` mark an item as test code: `#[test]` or `#[cfg(test)]`.
fn is_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|attribute| {
        attribute.path().is_ident("test")
            || (attribute.path().is_ident("cfg")
                && attribute
                    .parse_args::<syn::Ident>()
                    .is_ok_and(|word| word == "test"))
    })
}

impl<'ast> syn::visit::Visit<'ast> for HandSerde {
    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if !is_test(&item.attrs) {
            syn::visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        if !is_test(&item.attrs) {
            syn::visit::visit_item_fn(self, item);
        }
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        if is_test(&item.attrs) {
            return;
        }
        let last = |path: &syn::Path| path.segments.last().map(|s| s.ident.to_string());
        if let Some((_, path, _)) = &item.trait_
            && let Some(name) = last(path)
            && SERDE_TRAITS.contains(&name.as_str())
        {
            let own = match &*item.self_ty {
                syn::Type::Path(of) => last(&of.path).unwrap_or_default(),
                _ => String::new(),
            };
            self.found.push(format!("{name} for {own}"));
        }
        syn::visit::visit_item_impl(self, item);
    }
}

/// The hand `impl`s of the serde traits in `code`, outside tests.
fn hand_serde_impls(code: &str) -> Vec<String> {
    let file = syn::parse_file(code).expect("the source parses");
    let mut seen = HandSerde::default();
    syn::visit::Visit::visit_file(&mut seen, &file);
    seen.found
}

fn hand_serde(code: &str) -> usize {
    hand_serde_impls(code).len()
}

/// `to_value(` and `from_value(` as words of their own: the `to_value(` inside
/// `into_value(` (an `Open` handed back as the `Value` it holds, counted by
/// `into_values` under `INTO_VALUE`) is not a type turned into a `Value`.
fn to_and_from_value(code: &str) -> usize {
    let starting_a_word = |needle: &str| {
        code.match_indices(needle)
            .filter(|(at, _)| !code[..*at].chars().next_back().is_some_and(is_word))
            .count()
    };
    starting_a_word("to_value(") + starting_a_word("from_value(")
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
             cell, a stored value) is an `Open` (crates/protocol/src/open.rs), a member of a typed \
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
fn no_reader_is_called_by_name() {
    check(
        "a `serde_json` reader (`from_slice`, `from_str`, `from_reader`, `Deserializer`, `de`)",
        bare_readers,
        &BARE_READERS,
        "Read through `crate::open::read` (a struct, from an object only), `read_any` (a list), \
         `Open::read` (a value of no fixed shape), `read_seed`, `read_traced` or \
         `Open::to_object`: one home, so that no site forgets to refuse a sequence or to hold a \
         member the type ignores to JSON's rules.",
    );
}

#[test]
fn no_column_is_read_into_a_type_past_open() {
    check(
        "`Json<T>` of a column with a `T` that is not `Open`",
        typed_columns,
        &TYPED_COLUMNS,
        "Read the column as `Json<Open>` and the type from it with `Open::to` or \
         `Open::to_object`: a derived reader of the column's text skips a member it does not \
         name without checking that it is JSON.",
    );
}

#[test]
fn the_reader_counters_count_every_spelling() {
    // Called by its path.
    assert_eq!(bare_readers("serde_json::from_slice(b)"), 1);
    assert_eq!(bare_readers("serde_json::from_str(t)"), 1);
    assert_eq!(bare_readers("serde_json::from_reader(r)"), 1);
    assert_eq!(bare_readers("serde_json::Deserializer::from_slice(b)"), 1);
    assert_eq!(bare_readers("serde_json::Deserializer::from_reader(r)"), 1);
    assert_eq!(bare_readers("serde_json::de::from_slice(b)"), 1);
    assert_eq!(bare_readers("serde_json::StreamDeserializer::new(r)"), 1);
    // Imported under a short name, or the crate under another.
    assert_eq!(bare_readers("use serde_json::from_slice;"), 1);
    assert_eq!(bare_readers("use serde_json::{from_str, Value};"), 1);
    assert_eq!(bare_readers("use serde_json::{from_reader as r, json};"), 1);
    assert_eq!(bare_readers("use serde_json::Deserializer;"), 1);
    assert_eq!(bare_readers("use serde_json::de::Deserializer;"), 1);
    assert_eq!(bare_readers("use serde_json::de;"), 1);
    assert_eq!(bare_readers("use serde_json::*;"), 1);
    assert_eq!(bare_readers("use serde_json as json;"), 1);
    // What is no reader of text.
    assert_eq!(bare_readers("use serde_json::{Map, Value, json};"), 0);
    assert_eq!(bare_readers("use serde_json::value::RawValue;"), 0);
    assert_eq!(
        bare_readers("crate::open::read(b); Open::read(b); serde_json::to_vec(&x)"),
        0
    );
    assert_eq!(
        bare_readers("HeaderValue::from_str(t); u8::from_str_radix(d, 16)"),
        0
    );
    // A column read into a type, beside `Open`.
    let columns = "use tokio_postgres::types::Json;\n\
        column::<Json<Open>>(row, \"a\"); column::<Json<crate::open::Open>>(row, \"b\");\n\
        column::<Json<Declared>>(row, \"c\"); let v: Option<Json<Vec<String>>> = x;";
    assert_eq!(typed_columns(columns), 2);
    assert_eq!(typed_columns("column::<Json<Declared>>(row, \"c\")"), 0);
    assert_eq!(
        typed_columns("use tokio_postgres::types::Json; let x: MyJson<T> = y;"),
        0
    );
}

#[test]
fn no_open_is_taken_back_to_a_value() {
    check(
        "`into_value(`",
        into_values,
        &INTO_VALUE,
        "Keep it an `Open`; a reader makes a type for what it needs.",
    );
}

#[test]
fn no_serde_impl_is_written_by_hand_where_a_derive_says_it() {
    check(
        "a hand `impl` of `Serialize`, `Deserialize`, `Visitor` or `DeserializeSeed`",
        hand_serde,
        &HAND_SERDE,
        "Derive it: a validating newtype says `#[serde(try_from = \"String\")]` (and `into` when \
         it is written as other than its field), a reader that must not fail on one member \
         says `#[serde(from = \"Member<..>\")]` (`crate::open::Member`). Write it by hand only \
         where a derive cannot (a bound checked while reading, a secret's one writer), with its \
         reason beside the table's row.",
    );
}

#[test]
fn the_hand_serde_counter_counts_what_it_should() {
    let sample = "\
        use serde::{Deserialize, Serialize};\n\
        struct A;\n\
        impl Serialize for A { fn serialize() {} }\n\
        impl<'de> serde::Deserialize<'de> for A {\n\
            fn deserialize() { struct V; impl<'d> serde::de::Visitor<'d> for V {} }\n\
        }\n\
        impl<'de> DeserializeSeed<'de> for Seed<'_> {}\n\
        impl From<String> for A { fn from(_: String) -> Self { A } }\n\
        impl std::fmt::Display for A {}\n\
        #[cfg(test)]\n\
        impl Serialize for B {}\n\
        #[cfg(test)]\n\
        mod tests { impl Serialize for C {} }\n\
        fn f() { impl Serialize for D {} }\n";
    assert_eq!(
        hand_serde_impls(sample),
        [
            "Serialize for A",
            "Deserialize for A",
            "Visitor for V",
            "DeserializeSeed for Seed",
            "Serialize for D",
        ]
    );
    // A derive and an attribute are not an impl.
    assert_eq!(
        hand_serde(
            "#[derive(Serialize, Deserialize)]\n#[serde(try_from = \"String\")]\nstruct A(String);"
        ),
        0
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
    // `into_value(` is `INTO_VALUE`'s, counted once there and not here.
    assert_eq!(
        to_and_from_value("a.into_value(); map(Open::into_value(x)); serde_json::to_value(&b)"),
        1
    );
    assert_eq!(into_values("a.into_value(); Open::into_value(x)"), 2);
    assert_eq!(
        bare_readers("serde_json::from_slice(b); serde_json::from_str(t); crate::open::read(b)"),
        2
    );
    assert_eq!(
        bare_readers("serde_json::Deserializer::from_slice(b); serde_json::from_reader(r)"),
        2
    );
    assert_eq!(
        into_values("a.into_value(); map(Open::into_value); t.columns.into_values()"),
        2
    );
    // serde's own `Value` is not ours.
    assert_eq!(
        values_and_maps("impl Visitor<'_> for V { type Value = (); fn f() -> Self::Value {} }"),
        0
    );
    assert_eq!(values_and_maps("fn f(x: &Value) {}"), 1);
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

// ----------------------------------------------------------------- the gateway

// What the gateway reads of Application code and writes to it is typed
// (docs/adr/0031, 0029). These tests hold the ways round the types.

/// The files of the gateway, without their test modules.
fn gateway() -> Vec<(String, String)> {
    sources()
        .into_iter()
        .filter(|(path, _)| path.starts_with("crates/vibe/src/gateway/"))
        .collect()
}

/// The files that read what Application code passes as the arguments of an
/// operation: the gateway's, and the one of `fetch`'s (`outbound/request.rs`,
/// which the module map gives the outbound request: the type lives where its
/// owner is, and reads as `gateway/args.rs` does).
fn application_readers() -> Vec<(String, String)> {
    sources()
        .into_iter()
        .filter(|(path, _)| {
            path.starts_with("crates/vibe/src/gateway/")
                || path == "crates/vibe/src/outbound/request.rs"
        })
        .collect()
}

/// The structs with named members that derive `Deserialize` and do not say
/// `deny_unknown_fields`: a member the contract does not take must be refused
/// whatever reads it.
fn lax_readers(code: &str) -> Vec<String> {
    let mut attributes = String::new();
    let mut lax = Vec::new();
    for line in code.lines() {
        let line = line.trim();
        if line.starts_with("#[") {
            attributes.push_str(line);
            continue;
        }
        if line.is_empty() || line.starts_with("//") {
            continue;
        }
        let declared = line.strip_prefix("pub ").unwrap_or(line);
        let declared = declared
            .strip_prefix("pub(crate) ")
            .or_else(|| declared.strip_prefix("pub(super) "))
            .unwrap_or(declared);
        if let Some(rest) = declared.strip_prefix("struct ")
            && attributes.contains("Deserialize")
            && !attributes.contains("deny_unknown_fields")
            && (line.ends_with('{') || line.ends_with("{}"))
        {
            let name: String = rest.chars().take_while(|c| is_word(*c)).collect();
            lax.push(name);
        }
        attributes.clear();
    }
    lax
}

#[test]
fn every_struct_the_gateway_reads_refuses_a_member_it_does_not_take() {
    let mut lax = Vec::new();
    for (path, code) in application_readers() {
        for name in lax_readers(&code) {
            lax.push(format!("{path}: struct {name}"));
        }
    }
    assert!(
        lax.is_empty(),
        "\n{}\n\nA struct the gateway (or `outbound/request.rs`) reads from Application code says `#[serde(deny_unknown_fields)]` \
         (blackbox/CONTRACT.md: an argument member an operation does not take is `malformed`).\n",
        lax.join("\n")
    );
}

/// `::deserialize(` by file in the gateway: each reads one member's value
/// inside a member reader (`deserialize_with`), or a whole through
/// `ObjectOnly` (the one `read`, and a history's `key`). Counted so that a
/// struct read on its own, without `ObjectOnly`, is a new line here.
const GATEWAY_DESERIALIZE: [(&str, usize); 2] = [
    ("crates/vibe/src/gateway/args.rs", 16),
    ("crates/vibe/src/outbound/request.rs", REQUEST_DESERIALIZE),
];

/// `outbound/request.rs`'s: the readers of the members (the address, the
/// method, the redirect, `headers`, the redirect's words, a body's marker,
/// and the optional Secret name, where an explicit null must be refused)
/// and the one whole, through `ObjectOnly`.
const REQUEST_DESERIALIZE: usize = 8;

/// A reader of a whole struct that is not `ObjectOnly`: `from_value`,
/// `from_str`, `from_slice`, `from_reader`.
fn gateway_whole_readers(code: &str) -> usize {
    ["from_value(", "from_str(", "from_slice(", "from_reader("]
        .iter()
        .map(|reader| occurrences(code, reader))
        .sum()
}

#[test]
fn the_gateway_reads_an_argument_object_only_through_the_one_reader() {
    let allowed: BTreeMap<&str, usize> = GATEWAY_DESERIALIZE.iter().copied().collect();
    let mut problems = Vec::new();
    for (path, code) in application_readers() {
        let has = occurrences(&code, "::deserialize(");
        let may = allowed.get(path.as_str()).copied().unwrap_or(0);
        if has != may {
            problems.push(format!(
                "{path}: {has} of `::deserialize(`, the table says {may}"
            ));
        }
        let whole = gateway_whole_readers(&code);
        if whole > 0 {
            problems.push(format!(
                "{path}: {whole} reader of a whole value (`from_value`, `from_str`, `from_slice`)"
            ));
        }
    }
    let args = gateway()
        .into_iter()
        .find(|(path, _)| path.ends_with("gateway/args.rs"))
        .map(|(_, code)| code)
        .unwrap_or_default();
    // The one `read` takes an object only; a derived reader takes a sequence.
    if !args.contains("ObjectOnly::<T>::deserialize(args)") {
        problems.push(
            "gateway/args.rs: `read` is no longer `ObjectOnly::<T>::deserialize(args)`".into(),
        );
    }
    let request = application_readers()
        .into_iter()
        .find(|(path, _)| path.ends_with("outbound/request.rs"))
        .map(|(_, code)| code)
        .unwrap_or_default();
    if !request.contains("ObjectOnly::<Wire<'_>>::deserialize(args)") {
        problems.push(
            "outbound/request.rs: `read` is no longer `ObjectOnly::<Wire<'_>>::deserialize(args)`"
                .into(),
        );
    }
    assert!(
        problems.is_empty(),
        "\n{}\n\nRead a struct of Application code's arguments through `args::read` (which takes an \
         object only: a derived struct reader would also take a list, in the order of its members), \
         a nested one through `ObjectOnly` as well.\n",
        problems.join("\n")
    );
}

/// Whether `code` writes an answer through the sealed trait only: `Said::ok`
/// takes an `Answer`, which only `wire.rs` can implement.
fn answer_is_sealed(wire: &str) -> bool {
    wire.contains("pub fn ok<T: Answer>(")
        && wire.contains("pub trait Answer: Serialize + sealed::Sealed")
        && wire.contains("mod sealed {\n    pub trait Sealed {}")
}

#[test]
fn an_answer_is_written_by_a_type_of_wire_rs_only() {
    let files = gateway();
    let wire = files
        .iter()
        .find(|(path, _)| path.ends_with("gateway/wire.rs"))
        .map(|(_, code)| code.as_str())
        .unwrap_or_default();
    assert!(
        answer_is_sealed(wire),
        "`Said::ok` must take `T: Answer`, a sealed trait whose implementors are the types of \
         gateway/wire.rs (declared by `answers!`, each with its samples): no map, tuple or list \
         built on the spot is an answer"
    );
    let mut problems = Vec::new();
    let (mut rows, mut changes) = (0, 0);
    for (path, code) in &files {
        if !path.ends_with("gateway/wire.rs") {
            if occurrences(code, "ok_built") > 0 {
                problems.push(format!("{path}: `ok_built` is wire.rs's, private"));
            }
            if occurrences(code, "impl Answer for") + occurrences(code, "sealed::Sealed") > 0 {
                problems.push(format!("{path}: an `Answer` is made in wire.rs only"));
            }
        }
        rows += occurrences(code, "Said::rows(");
        changes += occurrences(code, "Said::changes(");
    }
    // The rows of a result (`executor::wire`) and a history's answer
    // (`own_db`) arrive as the values those modules write: one caller each.
    if rows != 1 || changes != 1 {
        problems.push(format!(
            "`Said::rows(` has {rows} caller(s) and `Said::changes(` {changes}: one each"
        ));
    }
    assert!(problems.is_empty(), "\n{}\n", problems.join("\n"));
}

/// The methods that take a `Value` apart, which no gateway file may use on
/// one (its text types have an `as_str`; counted below).
const VALUE_METHODS: [&str; 8] = [
    ".as_u64()",
    ".as_i64()",
    ".as_f64()",
    ".as_bool()",
    ".is_null()",
    ".as_object(",
    ".as_array(",
    ".as_number(",
];

/// `.as_str()` by file in the gateway, none on a `Value`: `String`,
/// `HeaderName`, a target's text, `NotPlaced`'s own `as_str` and a
/// `UserId`'s (`user::UserId::as_str`, the User the Application runs for);
/// `outbound/request.rs`'s are `HeaderName`'s (a `proxy-` header the
/// platform sets) and a method's (`http::Method::as_str`, matched in any
/// case). `args.rs` and `wire.rs`, which hold the arguments and the answers
/// (an `Open` each), have none. Since 2026-11-30 a header the platform sets
/// or drops is compared as `http`'s `HeaderName` and a method is
/// `http::Method`: `fetch.rs` 9 to 7, `outbound/request.rs` 3 to 2.
const GATEWAY_AS_STR: [(&str, usize); 6] = [
    ("crates/vibe/src/gateway/access.rs", 1), // UserId for NoGrant
    ("crates/vibe/src/gateway/database.rs", 1), // SQLSTATE
    ("crates/vibe/src/gateway/fetch.rs", 6),
    ("crates/vibe/src/gateway/mod.rs", 1), // UserId for whoami
    ("crates/vibe/src/gateway/storage.rs", 1),
    ("crates/vibe/src/outbound/request.rs", 2),
];

/// `.get(` by file in the gateway, literal or not: a `HashMap`, a `OnceCell`,
/// a `HeaderMap`; none of the files that hold a `Value`.
const GATEWAY_GET: [(&str, usize); 4] = [
    ("crates/vibe/src/gateway/access.rs", 2), // Resources and the Version's declaration
    ("crates/vibe/src/gateway/fetch.rs", 2),
    // The two OnceLock reads shared by fetch and storage.
    ("crates/vibe/src/gateway/request.rs", 2),
    ("crates/vibe/src/gateway/storage.rs", 1),
];

/// A `Value` indexed by a name or a variable: `x[name]`, `x["a"]`.
fn indexed_by_name(code: &str) -> usize {
    let bytes: Vec<char> = code.chars().collect();
    let mut found = 0;
    for (i, c) in bytes.iter().enumerate() {
        if *c == '[' && i > 0 && (is_word(bytes[i - 1]) || bytes[i - 1] == ')') {
            let inside: String = bytes[i + 1..]
                .iter()
                .take_while(|c| **c != ']' && **c != '\n')
                .collect();
            let inside = inside.trim();
            if inside.starts_with('"')
                || (!inside.is_empty() && inside.chars().all(|c| c.is_lowercase() || c == '_'))
            {
                found += 1;
            }
        }
    }
    found
}

#[test]
fn no_gateway_file_takes_a_value_apart() {
    let as_str: BTreeMap<&str, usize> = GATEWAY_AS_STR.iter().copied().collect();
    let get: BTreeMap<&str, usize> = GATEWAY_GET.iter().copied().collect();
    let mut problems = Vec::new();
    for (path, code) in application_readers() {
        for method in VALUE_METHODS {
            let has = occurrences(&code, method);
            if has > 0 {
                problems.push(format!("{path}: {has} of `{method}`"));
            }
        }
        for (what, table, needle) in [
            ("`.as_str()`", &as_str, ".as_str()"),
            ("`.get(`", &get, ".get("),
        ] {
            let has = occurrences(&code, needle);
            let may = table.get(path.as_str()).copied().unwrap_or(0);
            if has != may {
                problems.push(format!("{path}: {has} of {what}, the table says {may}"));
            }
        }
        let indexed = indexed_by_name(&code);
        if indexed > 0 {
            problems.push(format!(
                "{path}: {indexed} of a member indexed by a name or a variable"
            ));
        }
    }
    assert!(
        problems.is_empty(),
        "\n{}\n\nA gateway file reads Application code's arguments through the types of args.rs and \
         writes its answers through the types of wire.rs; none takes a `Value` apart.\n",
        problems.join("\n")
    );
}

#[test]
fn the_gateway_counters_count_what_they_should() {
    let strict = "#[derive(Deserialize)]\n#[serde(deny_unknown_fields)]\nstruct A { x: u8 }\n";
    assert!(lax_readers(strict).is_empty());
    let lax = "/// doc\n#[derive(Deserialize)]\nstruct B<'a> {\n    x: &'a str,\n}\n#[derive(Serialize)]\nstruct C {}\n";
    assert_eq!(lax_readers(lax), vec!["B".to_owned()]);
    assert!(lax_readers("#[derive(Deserialize)]\nenum E { A }\nstruct Tuple(u8);").is_empty());
    assert_eq!(
        gateway_whole_readers("serde_json::from_value(v); from_str(t); x.from_slice(b)"),
        3
    );
    assert_eq!(gateway_whole_readers("ObjectOnly::<T>::deserialize(d)"), 0);
    assert!(answer_is_sealed(
        "pub trait Answer: Serialize + sealed::Sealed {}\nmod sealed {\n    pub trait Sealed {}\n}\npub fn ok<T: Answer>(b: &T) {}"
    ));
    assert!(!answer_is_sealed("pub fn ok<T: Serialize>(body: &T) {}"));
    assert_eq!(
        indexed_by_name(
            "let a = x[\"k\"]; let b = v[name]; let c = w[0]; let d = [1, 2]; f()[key]"
        ),
        3
    );
}
