//! The API's HTTP is built one way (AGENTS.md, Rust rule 17; docs/adr/0030):
//! a route is made by `ApiRoute` in `routes()`, a body is read by `ApiJson`,
//! a refusal is an `ApiError` with one reason. The pages' (the Dashboard's
//! and the sign-in address's) are built one way too: a route is made by that
//! surface's `PageRoute` in its `routes()`, a query and a form are read by
//! `PageQuery` and `PageForm`, and a refusal that is no page of a route's own
//! is that surface's `PageError`. This reads the program's source and fails
//! on:
//!
//! - axum's own `Json`, `Query` and `Path`, which read leniently and say
//!   what they refused in their own words (`crates/vibe/src/api/extract.rs`
//!   says why);
//! - a router, a route, a layer or a fallback built anywhere but where the
//!   counted table below names it;
//! - a type `ApiJson` reads (`impl Sends for`) that is not `deny_unknown_fields`
//!   or that has a member of no fixed shape (a map, `Open`);
//! - a reason (`"not-signed-in"` and the like) written as a literal in any
//!   API file outside `ApiError::reason`, which is its one writer;
//! - a refusal's status (`StatusCode::NOT_FOUND` and the like) written in the
//!   API outside `api/error.rs`, a refusal made by `Answer::error` in it, a
//!   body read by `serde_json::from_*` or `body::read` outside the one
//!   extractor, a method compared in a handler, and a hand router or reader
//!   that was deleted (`api/route.rs`, `api/query.rs`, `Api::handle`);
//! - a struct of `api/forms.rs` that is read and does not refuse unknown
//!   members, or holds a struct of its own file that is not read as an
//!   object (`ObjectOnly`: a derived struct reads a JSON array too);
//! - in `dashboard/` and `oidc/`, a query or a form read by hand
//!   (`form_urlencoded::parse`, `split('&')`, `percent::decode`,
//!   `serde_json::from_slice`) or a method tested by hand (`== Method::`,
//!   `.method ==`) anywhere but the places the tables below count: the
//!   extractors read, and a route's methods are its constructor's.
//!
//! - over the whole program, a second mechanism where the two surfaces share
//!   one: a method router made or a method named by its filter outside
//!   `route_table.rs`, a query read outside `query.rs`, a body limited or
//!   collected outside `body.rs`, the `request` record or its span made
//!   outside `hosts::record` (and the old path's `ingress.rs`).
//!
//! The counts are exact: one that falls makes this test fail until the number
//! is lowered, so the table only shrinks. Files only: nothing is built. Test
//! modules are not read: the ones inside a file, and a file its parent
//! declares `#[cfg(test)]` (never one skipped by its name).
#![expect(
    clippy::string_slice,
    reason = "source text is sliced at positions found in that same text"
)]

use std::collections::BTreeMap;
use std::fs;

mod support;
use support::{code_of, root, rust_files};

#[path = "support/manifest.rs"]
mod manifest;

/// Whether `shown` (a path from the repository's root) is a file of tests
/// (`<name>_tests.rs`) that its parent declares with `#[cfg(test)]` on the line
/// before `mod <name>_tests;`. A file with that name that is not so declared is
/// read like any other: a file is skipped by what declares it, never by its name.
fn is_test_module(shown: &str) -> bool {
    let Some(stem) = shown
        .rsplit('/')
        .next()
        .and_then(|file| file.strip_suffix(".rs"))
    else {
        return false;
    };
    let Some((folder, _)) = shown.rsplit_once('/') else {
        return false;
    };
    // The parent is the `mod.rs` of the folder, or the file the folder is
    // named for (`a/b.rs` for `a/b/c.rs`).
    let parents = [format!("{folder}/mod.rs"), format!("{folder}.rs")];
    let declared = format!("mod {stem};");
    parents.iter().any(|parent| {
        let Ok(text) = fs::read_to_string(root().join(parent)) else {
            return false;
        };
        let lines: Vec<&str> = text.lines().collect();
        lines.iter().enumerate().any(|(at, line)| {
            line.trim_end().ends_with(&declared) && at > 0 && lines[at - 1].trim() == "#[cfg(test)]"
        })
    })
}

/// The program's source: its path from the repository's root and its text
/// without comments and without its test modules (the ones inside a file, and
/// the files `#[cfg(test)] mod x;` declares: [`is_test_module`]).
fn sources() -> Vec<(String, String)> {
    let mut files = Vec::new();
    for folder in [
        "crates/vibe/src",
        "crates/protocol/src",
        "crates/engine/src",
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
        if is_test_module(&shown) {
            continue;
        }
        let code = code_of(&fs::read_to_string(&file).unwrap());
        read.push((shown, code));
    }
    assert!(read.len() > 80, "the source was not found: {}", read.len());
    read
}

/// What builds a router, by file and form. A new place is a review finding:
/// a route is registered in `api::routes`, through `ApiRoute`. The one place
/// a method router is made and its methods and the refusal of the others are
/// set is `route_table.rs` (`Taking`); `ApiRoute` and `PageRoute` each start
/// one (`Taking::new(`) and name the methods by their filter, and the
/// registration of a path, with the forms of it that have an empty segment,
/// is `route_table::register`.
const BUILT: [(&str, &str, usize); 14] = [
    ("crates/vibe/src/api/extract.rs", "MethodFilter", 7),
    ("crates/vibe/src/api/extract.rs", "MethodRouter", 3),
    ("crates/vibe/src/api/extract.rs", "Taking::new(", 1),
    ("crates/vibe/src/api/extract.rs", "axum::routing", 1),
    // Includes the Application's Jobs collection and individual Job controls.
    ("crates/vibe/src/api/mod.rs", "table.register(", 44),
    ("crates/vibe/src/api/mod.rs", "Router::new(", 1),
    ("crates/vibe/src/api/mod.rs", ".fallback_service(", 1),
    ("crates/vibe/src/hosts.rs", "Router::new(", 1),
    ("crates/vibe/src/route_table.rs", ".fallback(", 1),
    ("crates/vibe/src/route_table.rs", ".route(", 2),
    ("crates/vibe/src/route_table.rs", "MethodFilter", 3),
    ("crates/vibe/src/route_table.rs", "MethodRouter", 7),
    ("crates/vibe/src/route_table.rs", "MethodRouter::new(", 1),
    ("crates/vibe/src/route_table.rs", "axum::routing", 1),
];

/// The same for the pages: what builds a router, by file and form. A new
/// place is a review finding: a route of the Dashboard or of the sign-in
/// address is registered in that surface's `routes()`, through its
/// `PageRoute` (crate::page_routes), which is built of the same `Taking` as
/// the API's `ApiRoute`.
const PAGES_BUILT: [(&str, &str, usize); 12] = [
    ("crates/vibe/src/dashboard/routes.rs", ".fallback(", 1),
    ("crates/vibe/src/dashboard/routes.rs", ".routed(", 22),
    ("crates/vibe/src/dashboard/routes.rs", "Router::new(", 1),
    ("crates/vibe/src/oidc/routes.rs", ".fallback(", 1),
    ("crates/vibe/src/oidc/routes.rs", ".routed(", 6),
    ("crates/vibe/src/oidc/routes.rs", "Router::new(", 2),
    ("crates/vibe/src/page_routes.rs", ".fallback_service(", 2),
    ("crates/vibe/src/page_routes.rs", "MethodFilter", 4),
    ("crates/vibe/src/page_routes.rs", "MethodRouter", 3),
    ("crates/vibe/src/page_routes.rs", "Router::new(", 2),
    ("crates/vibe/src/page_routes.rs", "Taking::new(", 1),
    ("crates/vibe/src/page_routes.rs", "axum::routing", 1),
];

/// The forms that build or wrap a router, which `BUILT` is counted over.
const FORMS: [&str; 14] = [
    ".route(",
    ".routed(",
    "table.register(",
    // The one route constructor (`route_table::Taking`, which `ApiRoute` and
    // `PageRoute` are built of): a method router made, a method named by
    // its filter, or a `Taking` started anywhere else is a second one.
    "MethodRouter::new(",
    "MethodFilter",
    "Taking::new(",
    "Router::new(",
    ".route_layer(",
    ".fallback_service(",
    ".fallback(",
    ".nest(",
    ".merge(",
    "MethodRouter",
    "axum::routing",
];

/// The one file that writes a reason and a refusal's status.
const ERROR_RS: &str = "crates/vibe/src/api/error.rs";

/// The API's files that name reasons without writing them: `wire.rs` is the
/// one type the tool reads an answer by too, so it names the reasons whose
/// extras it reads (a reader of them, not a writer). Every other file of
/// `api/`, present or to come, is held ([`api_sources`]).
const NAMES_REASONS: [&str; 1] = ["crates/vibe/src/api/wire.rs"];

/// The files of `api/` where a method is named: the gate and the route
/// builder (`extract.rs`), and the refusal that holds the method (`error.rs`).
/// Every other file, present or to come, never names one.
const NAMES_METHODS: [&str; 2] = [
    "crates/vibe/src/api/extract.rs",
    "crates/vibe/src/api/error.rs",
];

/// A status that is an answer to a success, which a handler may write.
const SUCCESS: [&str; 3] = ["OK", "CREATED", "NO_CONTENT"];

/// The one file that reads a body and the one that reads a query or a path.
const READERS: [&str; 2] = [
    "crates/vibe/src/api/extract.rs",
    "crates/vibe/src/api/inputs.rs",
];

/// How many times `form` is written, as a word where it starts with a letter
/// (`MethodRouter::new(` is not `Router::new(`).
fn count(code: &str, form: &str) -> usize {
    let starts_a_word = form.starts_with(|c: char| c.is_alphabetic());
    code.match_indices(form)
        .filter(|(at, _)| {
            // `.route()` with no argument is the tool's own `Reach::route`.
            let takes_a_path = form != ".route(" || !code[*at + form.len()..].starts_with(')');
            takes_a_path
                && (!starts_a_word
                    || !code[..*at]
                        .chars()
                        .next_back()
                        .is_some_and(|before| before.is_alphanumeric() || before == '_'))
        })
        .count()
}

/// The readers of axum's that the API's and the pages' own extractors stand in
/// for (docs/adr/0030). `clippy.toml` refuses the types too (`disallowed-types`),
/// and `Cargo.toml` leaves axum's `json`, `form` and `query` features off; this
/// is the third line, over the text, in any spelling of the import.
const AXUM_READERS: [&str; 7] = [
    "Json",
    "Form",
    "Query",
    "Path",
    "RawQuery",
    "RawForm",
    "RawPathParams",
];

/// The words of `text`.
fn words_of(text: &str) -> Vec<&str> {
    text.split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|word| !word.is_empty())
        .collect()
}

/// What `code` takes of axum's own readers, in any way it can be written:
/// named in a `use` of `axum` (plain, grouped, renamed with `as`, glob of
/// `axum::extract::*`), by a full path, by a module's alias
/// (`use axum::extract as e;` then `e::Query`), or anything of `axum_extra`.
fn takes_axums_own_readers(code: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut aliases: Vec<String> = Vec::new();
    for statement in code.split(';') {
        let statement = statement.trim_start();
        let after_use = statement
            .strip_prefix("pub(crate) use ")
            .or_else(|| statement.strip_prefix("pub use "))
            .or_else(|| statement.strip_prefix("use "));
        let Some(imports) = after_use else { continue };
        let words = words_of(imports);
        if !words.contains(&"axum") {
            continue;
        }
        for word in &words {
            if AXUM_READERS.contains(word) {
                found.push(format!("use of {word}"));
            }
        }
        if imports.contains("extract::*") || imports.contains("axum::*") {
            found.push("use of a glob of axum".to_owned());
        }
        // `use axum::extract as e` and `use axum as a`: the alias.
        for (at, _) in imports.match_indices(" as ") {
            let before = words_of(&imports[..at]).last().copied().unwrap_or_default();
            if ["axum", "extract"].contains(&before)
                && let Some(alias) = words_of(&imports[at + 4..]).first()
            {
                aliases.push((*alias).to_owned());
            }
        }
    }
    for name in AXUM_READERS {
        for path in [
            format!("axum::{name}"),
            format!("axum::extract::{name}"),
            format!("axum::extract::rejection::{name}"),
        ] {
            let at_word_end = |at: usize, len: usize| {
                !code[at + len..]
                    .chars()
                    .next()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_')
            };
            if code
                .match_indices(&path)
                .any(|(at, text)| at_word_end(at, text.len()))
            {
                found.push(format!("the path {path}"));
            }
        }
        for alias in &aliases {
            if code.contains(&format!("{alias}::{name}")) {
                found.push(format!("the alias {alias}::{name}"));
            }
        }
    }
    if code.contains("axum_extra") {
        found.push("axum_extra".to_owned());
    }
    found
}

/// The types an `impl .. Sends for X` is written for, however `X` is spelled:
/// `A`, `a::B`, `C<'a>`, `D<true>`, `&E`.
fn sent_types(code: &str) -> Vec<String> {
    code.match_indices("Sends for ")
        .filter(|(at, _)| {
            !code[..*at]
                .chars()
                .next_back()
                .is_some_and(|before| before.is_alphanumeric() || before == '_')
        })
        .filter_map(|(at, text)| {
            let rest = &code[at + text.len()..];
            let head = rest.split(['{', '\n']).next().unwrap_or_default();
            let head = head.split(" where ").next().unwrap_or_default();
            // The path before the generics, then its last segment.
            let path = head.split('<').next().unwrap_or_default();
            path.trim()
                .trim_start_matches('&')
                .rsplit("::")
                .next()
                .map(|name| name.trim().to_owned())
                .filter(|name| !name.is_empty())
        })
        .collect()
}

/// Where the attributes of the item that starts at `at` begin: the lines
/// right above it, up to (not including) a line that ends the item before
/// (`}`, `;` or `{`) or a blank one. A struct directly after another, with no
/// blank line, does not take the first one's attributes.
fn attribute_start(code: &str, at: usize) -> usize {
    let line_start = code[..at].rfind('\n').map_or(0, |newline| newline + 1);
    let mut from = line_start;
    while from > 0 {
        let before = &code[..from - 1];
        let previous = before.rfind('\n').map_or(0, |newline| newline + 1);
        let line = code[previous..from - 1].trim();
        let ends_an_item =
            line.is_empty() || line.ends_with('}') || line.ends_with(';') || line.ends_with('{');
        if ends_an_item {
            break;
        }
        from = previous;
    }
    from
}

/// Every declaration of `struct name` in `code` (attributes included, from
/// the blank line before to the closing brace), as a list: the same name may
/// be a request's type in one module and a response's in another.
fn structs_of<'c>(code: &'c str, name: &str) -> Vec<&'c str> {
    let mut found = Vec::new();
    for head in [
        format!("struct {name} {{"),
        format!("struct {name};"),
        format!("struct {name}<"),
    ] {
        for (at, _) in code.match_indices(&head) {
            let from = attribute_start(code, at);
            let rest = &code[at..];
            let to = rest.find("\n}").map_or(rest.len(), |end| end + 2);
            found.push(&code[from..at + to]);
        }
    }
    found
}

fn is_strict_and_closed(declaration: &str) -> Result<(), &'static str> {
    if !declaration.contains("deny_unknown_fields") {
        return Err("it does not refuse unknown members (`deny_unknown_fields`)");
    }
    // `UniqueMap` is a map that refuses a key twice: the one map a body has.
    let declaration = declaration.replace("UniqueMap<", "Unique<");
    for member in ["BTreeMap", "HashMap", "Value", "Open", "Map<"] {
        if declaration.contains(member) {
            return Err("it has a member of no fixed shape");
        }
    }
    Ok(())
}

/// Whether a declaration read from a body holds a list or a map that is not
/// bounded while it is read: `AtMost<N, T>` and `UniqueMap<N, V>` are the
/// bounded ones, and their text holds no `Vec` or map of its own.
fn is_bounded(declaration: &str) -> Result<(), &'static str> {
    for list in [
        "Vec<",
        "VecDeque<",
        "BTreeSet<",
        "HashSet<",
        "BTreeMap<",
        "HashMap<",
        "&[",
        ": [",
    ] {
        if declaration.contains(list) {
            return Err("it has a list or a map that is not `AtMost` or `UniqueMap<N, _>`");
        }
    }
    if declaration.contains("UniqueMap<") && !declaration.contains("UniqueMap<MAX_") {
        // A bound is a named constant (`MAX_..`), so that it is written once.
        return Err("a `UniqueMap` without a named bound (`UniqueMap<MAX_.., _>`)");
    }
    if declaration.contains("AtMost<") && !declaration.contains("AtMost<MAX_") {
        return Err("an `AtMost` without a named bound (`AtMost<MAX_.., _>`)");
    }
    Ok(())
}

/// The type names a declaration's text mentions that are declared as structs
/// that derive `Deserialize` somewhere in the program.
fn nested_structs<'c>(
    declaration: &str,
    all: &'c BTreeMap<String, Vec<(String, String)>>,
) -> Vec<&'c str> {
    let mut seen = Vec::new();
    // Past the struct's own name.
    let body = declaration
        .split_once("struct ")
        .map_or(declaration, |(_, rest)| rest);
    let own = words_of(body).first().copied().unwrap_or_default();
    for word in words_of(body).into_iter().skip(1) {
        if word != own
            && !seen.contains(&word)
            && let Some((name, _)) = all.get_key_value(word)
        {
            seen.push(name.as_str());
        }
    }
    seen
}

/// The literals of the arms of `fn reason`, in `error.rs`'s text, and the
/// text of that function.
fn reasons_of(error_rs: &str) -> (Vec<String>, String) {
    let at = error_rs.find("fn reason(").unwrap();
    let rest = &error_rs[at..];
    let end = rest.find("\n    }\n").unwrap() + "\n    }\n".len();
    let function = &rest[..end];
    let mut reasons = Vec::new();
    for quoted in function.split('"').skip(1).step_by(2) {
        if !quoted.is_empty() && !reasons.contains(&quoted.to_owned()) {
            reasons.push(quoted.to_owned());
        }
    }
    (reasons, function.to_owned())
}

#[test]
fn the_readers_read_what_they_should() {
    let strict = "#[derive(Deserialize)]\n#[serde(deny_unknown_fields)]\npub struct A {\n    x: String,\n}\n";
    assert_eq!(structs_of(strict, "A"), [strict.trim_end_matches('\n')]);
    assert!(is_strict_and_closed(strict).is_ok());
    let lax = "#[derive(Deserialize)]\npub struct A {\n    x: String,\n}\n";
    assert!(is_strict_and_closed(lax).is_err());
    let open = "#[serde(deny_unknown_fields)]\nstruct A {\n    x: BTreeMap<String, u8>,\n}\n";
    assert!(is_strict_and_closed(open).is_err());
    let empty = "#[serde(deny_unknown_fields)]\npub(crate) struct E {}\n";
    assert_eq!(structs_of(empty, "E").len(), 1);
    assert!(is_strict_and_closed(structs_of(empty, "E")[0]).is_ok());
    assert!(structs_of(empty, "F").is_empty());
    assert_eq!(
        count(".route(\"/a\", x).route(\n \"/b\") + a.route()", ".route("),
        2
    );
    assert_eq!(
        count(
            "MethodRouter::new(), Router::new(), (Router::new()",
            "Router::new("
        ),
        2
    );

    assert_eq!(
        statuses_in("StatusCode::OK, x(StatusCode::NOT_FOUND)"),
        ["OK", "NOT_FOUND"]
    );
    let code = "#[derive(Deserialize)]\n#[serde(deny_unknown_fields)]\nstruct A {\n    b: B,\n}\n\n\
                #[derive(Deserialize)]\n#[serde(deny_unknown_fields)]\nstruct B {}\n\nimpl Deserialize for C {}\n";
    let found: Vec<String> = read_structs(code)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(found, ["A", "B"]);
    let text = "#[derive(Deserialize)]\n#[serde(try_from = \"String\")]\nstruct T(String);\n\n\
                #[derive(Deserialize)]\n#[serde(from = \"String\")]\nstruct U(String);\n\n\
                #[derive(Deserialize)]\n#[serde(deny_unknown_fields)]\nstruct V {}\n";
    let found: Vec<String> = read_structs(text)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(found, ["V"], "a type read from a text has no members");
    let text = r#"
#[derive(Deserialize, Serialize)]
#[serde(try_from = "i32", into = "u64")]
struct Checked(i32);
#[derive(Deserialize)]
struct Object {
    number: Checked,
}
#[derive(Deserialize, Serialize)]
#[serde(into = "i32")]
struct WritesNumber {
    number: i32,
}
#[derive(Deserialize)]
#[serde(try_from = "Object")]
struct ReadsObject {
    number: i32,
}
"#;
    let found: Vec<String> = read_structs(text)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    assert_eq!(found, ["Object", "WritesNumber", "ReadsObject"]);

    let error = "impl E {\n    fn reason(&self) -> &'static str {\n        match self {\n            A | B => \"x-y\",\n            C => \"z\",\n        }\n    }\n}\n";
    let (reasons, function) = reasons_of(error);
    assert_eq!(reasons, ["x-y", "z"]);
    assert!(function.starts_with("fn reason("));
}

#[test]
fn routers_are_built_where_the_table_says_and_only_there() {
    let mut found: BTreeMap<(String, &str), usize> = BTreeMap::new();
    for (file, code) in sources() {
        for form in FORMS {
            let n = count(&code, form);
            if n > 0 {
                found.insert((file.clone(), form), n);
            }
        }
    }
    let mut table: BTreeMap<(String, &str), usize> = BTreeMap::new();
    for (file, form, n) in BUILT.into_iter().chain(PAGES_BUILT) {
        table.insert((file.to_owned(), form), n);
    }
    assert_eq!(
        found, table,
        "a router is built, routed or wrapped somewhere the table does not say (or the count \
         fell: lower it). A route of the API is registered in `api::routes` through `ApiRoute`."
    );
}

/// Every struct that derives `Deserialize` in the program (tests out), by name:
/// where it is and its declaration.
fn read_everywhere() -> BTreeMap<String, Vec<(String, String)>> {
    let mut all: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for (file, code) in sources() {
        for (name, declaration) in read_structs(&code) {
            all.entry(name)
                .or_default()
                .push((file.clone(), declaration.to_owned()));
        }
    }
    all
}

/// What is wrong, if anything, with the types a body is read into, from every
/// `Sends` type down: each struct refuses an unknown member, has no member of
/// no fixed shape, holds no list or map that is not bounded while it is read
/// (`AtMost`, `UniqueMap<N, _>`), and a struct nested in it is read as an
/// object (`ObjectOnly`). Whatever file a type is in.
fn what_a_body_type_gets_wrong(
    sent: &[String],
    all: &BTreeMap<String, Vec<(String, String)>>,
) -> Vec<String> {
    let mut wrong = Vec::new();
    let mut queue: Vec<String> = sent.to_vec();
    let mut visited: Vec<String> = Vec::new();
    while let Some(name) = queue.pop() {
        if visited.contains(&name) {
            continue;
        }
        visited.push(name.clone());
        let Some(declarations) = all.get(&name) else {
            wrong.push(format!(
                "{name}: read by a body but no struct of it derives `Deserialize`"
            ));
            continue;
        };
        for (file, declaration) in declarations {
            if let Err(why) = is_strict_and_closed(declaration) {
                wrong.push(format!("{file}: {name} is read from a body but {why}"));
            }
            if let Err(why) = is_bounded(declaration) {
                wrong.push(format!("{file}: {name} is read from a body but {why}"));
            }
            for nested in nested_structs(declaration, all) {
                for (at, _) in declaration.match_indices(nested) {
                    let before = &declaration[..at];
                    let whole_word = !before
                        .chars()
                        .next_back()
                        .is_some_and(|c| c.is_alphanumeric() || c == '_');
                    let after = declaration[at + nested.len()..].chars().next();
                    let ends_word = !after.is_some_and(|c| c.is_alphanumeric() || c == '_');
                    if whole_word
                        && ends_word
                        && !before.ends_with("struct ")
                        && !before.ends_with("ObjectOnly<")
                    {
                        wrong.push(format!(
                            "{file}: {name} holds {nested} but not as `ObjectOnly<{nested}>`: a derived struct also reads a JSON array"
                        ));
                    }
                }
                queue.push(nested.to_owned());
            }
        }
    }
    wrong
}

#[test]
fn a_type_apijson_reads_refuses_unknown_members_is_closed_and_bounded_in_every_file() {
    let mut sent = Vec::new();
    for (_, code) in sources() {
        sent.extend(sent_types(&code));
    }
    assert!(
        sent.len() >= 12,
        "few `Sends for` were found: {sent:?}; the reader does not read the source"
    );
    let wrong = what_a_body_type_gets_wrong(&sent, &read_everywhere());
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn what_a_body_type_gets_wrong_is_found_in_a_sibling_nested_and_unbounded_struct() {
    let code = "#[derive(Deserialize)]\n#[serde(deny_unknown_fields)]\nstruct A {\n    b: ObjectOnly<B>,\n    c: C,\n}\n\
                #[derive(Deserialize)]\nstruct B {\n    x: Vec<u8>,\n}\n\
                #[derive(Deserialize)]\n#[serde(deny_unknown_fields)]\nstruct C {\n    m: UniqueMap<5, u8>,\n    l: AtMost<MAX_L, u8>,\n}\n";
    let mut all: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for (name, declaration) in read_structs(code) {
        all.entry(name)
            .or_default()
            .push(("f.rs".to_owned(), declaration.to_owned()));
    }
    // B follows A with no blank line: it does not inherit A's attribute.
    let wrong = what_a_body_type_gets_wrong(&["A".to_owned()], &all);
    let said = wrong.join("\n");
    assert!(
        said.contains("B is read from a body but it does not refuse unknown"),
        "{said}"
    );
    assert!(
        said.contains("B is read from a body but it has a list"),
        "{said}"
    );
    assert!(
        said.contains("A holds C but not as `ObjectOnly<C>`"),
        "{said}"
    );
    assert!(
        said.contains("C is read from a body but a `UniqueMap` without a named bound"),
        "{said}"
    );
    assert!(!said.contains("A is read"), "{said}");
    // A type no struct of derives `Deserialize` for.
    assert!(!what_a_body_type_gets_wrong(&["Z".to_owned()], &all).is_empty());
}

#[test]
fn a_reason_has_one_writer_among_the_files_of_the_api() {
    let api = api_sources();
    let error = api
        .iter()
        .find(|(file, _)| file == ERROR_RS)
        .map(|(_, code)| code.as_str())
        .unwrap();
    let (_, function) = reasons_of(error);
    // The words are `answer::RefusalReason`'s, written once by `words!`.
    let answer = crate::sources()
        .into_iter()
        .find(|(file, _)| file == "crates/vibe/src/answer.rs")
        .map(|(_, code)| code)
        .unwrap();
    let block = answer.split("RefusalReason {").nth(1).unwrap();
    let block = &block[..block.find('}').unwrap()];
    let reasons: Vec<String> = block
        .split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect();
    assert!(reasons.len() >= 12, "{reasons:?}");
    assert!(api.len() >= 10, "{}", api.len());
    for (file, code) in &api {
        if NAMES_REASONS.contains(&file.as_str()) {
            continue;
        }
        let code = if file == ERROR_RS {
            code.replace(&function, "")
        } else {
            code.clone()
        };
        for reason in &reasons {
            assert!(
                !code.contains(&format!("\"{reason}\"")),
                "{file} writes the reason \"{reason}\" itself: it is `ApiError::reason`'s, in \
                 `api/error.rs`, and nobody else's."
            );
        }
    }
}

/// The API's files under `crates/vibe/src/api/`, comments and test modules
/// out.
fn api_sources() -> Vec<(String, String)> {
    sources()
        .into_iter()
        // `routes_tests.rs` is a test module declared `#[cfg(test)]`, which
        // `sources()` leaves out.
        .filter(|(file, _)| file.starts_with("crates/vibe/src/api/"))
        .collect()
}

/// Whether `code` sets a status by a number: `.status(404)`, `.status(200 + n)`.
fn status_by_number(code: &str) -> bool {
    code.match_indices(".status(")
        .any(|(at, text)| code[at + text.len()..].starts_with(|c: char| c.is_ascii_digit()))
}

/// Each `StatusCode::NAME` in `code`.
fn statuses_in(code: &str) -> Vec<String> {
    code.match_indices("StatusCode::")
        .map(|(at, text)| {
            code[at + text.len()..]
                .split(|c: char| !c.is_ascii_uppercase() && c != '_' && !c.is_ascii_digit())
                .next()
                .unwrap_or_default()
                .to_owned()
        })
        .collect()
}

#[test]
fn a_refusal_is_written_by_api_error_and_a_body_is_read_by_the_extractor() {
    for (file, code) in api_sources() {
        if file != ERROR_RS {
            let refusals: Vec<String> = statuses_in(&code)
                .into_iter()
                .filter(|status| !SUCCESS.contains(&status.as_str()))
                .collect();
            assert!(
                refusals.is_empty(),
                "{file} writes the status {refusals:?}: a refusal's status is `ApiError::status`'s, \
                 in `api/error.rs`"
            );
            for form in [
                "Answer::error(",
                "Answer::malformed(",
                "Answer::not_found(",
                "Answer::method_not_allowed(",
                "StatusCode as",
                "StatusCode::from_u16",
                "StatusCode::from_bytes",
                "StatusCode::try_from",
            ] {
                assert!(
                    !code.contains(form),
                    "{file} makes a refusal with `{form}`: it is an `ApiError`"
                );
            }
        }
        if file != ERROR_RS && status_by_number(&code) {
            panic!(
                "{file} sets a status by number (`.status(<digits>)`, `StatusCode(..)`): a \
                 refusal's status is `ApiError::status`'s"
            );
        }
        if !READERS.contains(&file.as_str()) {
            for form in [
                "serde_json::from_",
                "serde_json::Deserializer",
                "body::read(",
            ] {
                assert!(
                    !code.contains(form),
                    "{file} reads with `{form}`: a body is read by `ApiJson`, a query by \
                     `ApiQuery`, a segment by `Named` or `RawSegment`"
                );
            }
        }
    }
}

#[test]
fn a_handler_never_tests_the_method_or_routes_by_hand() {
    for (file, code) in api_sources() {
        for form in [
            "Route::of(",
            "fn handle<",
            "fn handle(",
            "method_not_allowed(",
        ] {
            assert!(
                !code.contains(form),
                "{file} has `{form}`: a route is `ApiRoute`'s"
            );
        }
        // Every other file: a method is the route's, never a handler's.
        if !NAMES_METHODS.contains(&file.as_str()) {
            for form in [
                "Method::",
                "method ==",
                "method !=",
                "*method",
                "hyper::Method",
                "http::Method",
            ] {
                assert!(
                    !code.contains(form),
                    "{file} compares or names a method (`{form}`): which methods a path takes is \
                     said once, in `api::routes`"
                );
            }
        }
    }
    for gone in [
        "crates/vibe/src/api/route.rs",
        "crates/vibe/src/api/query.rs",
    ] {
        assert!(
            !root().join(gone).exists(),
            "{gone} was deleted with the hand router and the hand query readers"
        );
    }
}

/// The `struct` declarations of `code` that derive `Deserialize`, with their
/// names.
fn read_structs(code: &str) -> Vec<(String, &str)> {
    let mut found = Vec::new();
    for (at, _) in code.match_indices("struct ") {
        let rest = &code[at + "struct ".len()..];
        let name: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        if name.is_empty() {
            continue;
        }
        let from = attribute_start(code, at);
        let to = rest.find("\n}").map_or(rest.len(), |end| end + 2);
        let declaration = &code[from..at + "struct ".len() + to];
        let attributes = &code[from..at];
        // Serde's `from` and `try_from` use the input type's shape. A string
        // or integer has no members to refuse. `into` only affects writing.
        let from_scalar =
            attributes.contains("from = \"String\"") || attributes.contains("from = \"i32\"");
        if attributes.contains("derive(") && attributes.contains("Deserialize") && !from_scalar {
            found.push((name, declaration));
        }
    }
    found
}

#[test]
fn every_struct_forms_reads_is_strict_and_one_in_another_is_read_as_an_object() {
    let sources = api_sources();
    let forms = sources
        .iter()
        .find(|(file, _)| file.ends_with("api/forms.rs"))
        .map(|(_, code)| code.as_str())
        .unwrap();
    let structs = read_structs(forms);
    assert!(structs.len() >= 12, "{}", structs.len());
    for (name, declaration) in &structs {
        if let Err(why) = is_strict_and_closed(declaration) {
            panic!("api/forms.rs: {name} is read from a body but {why}:\n{declaration}");
        }
        for (other, _) in &structs {
            if other == name {
                continue;
            }
            // A struct inside a struct is read through `ObjectOnly`, which
            // refuses a JSON array that a derive would take as its members.
            for (at, _) in declaration.match_indices(other.as_str()) {
                let before = &declaration[..at];
                let whole_word = !before
                    .chars()
                    .next_back()
                    .is_some_and(|c| c.is_alphanumeric() || c == '_');
                let after = declaration[at + other.len()..].chars().next();
                let ends_word = !after.is_some_and(|c| c.is_alphanumeric() || c == '_');
                let is_its_own_name = before.ends_with("struct ");
                if whole_word && ends_word && !is_its_own_name {
                    assert!(
                        before.ends_with("ObjectOnly<"),
                        "api/forms.rs: {name} holds {other} but not as `ObjectOnly<{other}>`: a \
                         derived struct also reads a JSON array"
                    );
                }
            }
        }
    }
}

/// Where the pages' input is read by hand, by file and form, counted: the
/// extractors (`page_input.rs`, not under `dashboard/` or `oidc/`) read a
/// query and a form; the rest of what is here is no dispatch at all
/// (`asks_for_a_page` answers whether a request is one a browser makes for a
/// page). What the identity provider answers is read by derived types
/// (`oidc/provider.rs`, `oidc/token.rs`), not by `serde_json::from_slice`.
/// The count only shrinks.
const HAND_READ: [(&str, &str, usize); 2] = [
    ("crates/vibe/src/oidc/mod.rs", ".method ==", 2),
    ("crates/vibe/src/oidc/mod.rs", "== Method::", 2),
];

/// The forms a page's input is not read by.
const HAND_FORMS: [&str; 6] = [
    "form_urlencoded::parse",
    ".split('&')",
    "percent::decode",
    "serde_json::from_slice",
    "== Method::",
    ".method ==",
];

/// How many times each hand reader is written in `code`.
fn hand_readers(code: &str) -> BTreeMap<&'static str, usize> {
    let mut found = BTreeMap::new();
    for form in HAND_FORMS {
        let n = code.matches(form).count();
        if n > 0 {
            found.insert(form, n);
        }
    }
    found
}

#[test]
fn the_pages_read_their_input_through_their_extractors_and_test_no_method() {
    let mut found: BTreeMap<(String, &str), usize> = BTreeMap::new();
    for (file, code) in sources() {
        let of_the_pages = file.starts_with("crates/vibe/src/dashboard/")
            || file.starts_with("crates/vibe/src/oidc/");
        if !of_the_pages {
            continue;
        }
        for (form, n) in hand_readers(&code) {
            found.insert((file.clone(), form), n);
        }
    }
    let table: BTreeMap<(String, &str), usize> = HAND_READ
        .into_iter()
        .map(|(file, form, n)| ((file.to_owned(), form), n))
        .collect();
    assert_eq!(
        found, table,
        "a query or a form is read by hand, or a method is tested, in the Dashboard's or the \
         sign-in address's code (or the count fell: lower it). A query is read by `PageQuery`, a \
         form by `PageForm`, a route's methods are `PageRoute`'s (crates/vibe/src/page_input.rs)."
    );
}

#[test]
fn the_hand_readers_are_found_where_they_are_written() {
    let found = hand_readers(
        "form_urlencoded::parse(x); a.split('&'); if m == Method::GET {}; q.method == y; \
         form_urlencoded::Serializer::new(s)",
    );
    assert_eq!(found["form_urlencoded::parse"], 1);
    assert_eq!(found[".split('&')"], 1);
    assert_eq!(found["== Method::"], 1);
    assert_eq!(found[".method =="], 1);
    assert!(!found.contains_key("percent::decode"));
}

/// The routes a surface of pages registers: each `.route(` of its `routes()`
/// takes a `PageRoute::new(..)` as its method router, and nothing else (a
/// bare `get(..)` or `post(..)` would skip the refusal of every other method
/// and the `Allow`). Gives what is registered some other way.
fn routes_not_built_by_a_page_route(code: &str) -> Vec<String> {
    let mut chunks = code.split(".routed(");
    chunks.next();
    chunks
        .filter(|chunk| {
            !chunk
                .split_once(',')
                .is_some_and(|(_, after)| after.trim_start().starts_with("PageRoute::new("))
        })
        .map(|chunk| chunk.lines().take(2).collect::<Vec<_>>().join(" "))
        .collect()
}

#[test]
fn every_route_of_the_pages_is_built_by_a_page_route() {
    let mut seen = 0;
    for (file, code) in sources() {
        if file != "crates/vibe/src/dashboard/routes.rs" && file != "crates/vibe/src/oidc/routes.rs"
        {
            continue;
        }
        let bare = routes_not_built_by_a_page_route(&code);
        assert!(
            bare.is_empty(),
            "{file}: a route is not built by `PageRoute::new(` ({bare:?}): a route of a surface \
             of pages takes its methods from `PageRoute` (crates/vibe/src/page_routes.rs), which \
             refuses every other method."
        );
        seen += code.matches(".routed(").count();
    }
    assert_eq!(
        seen, 28,
        "the routes of the pages were counted where they are written"
    );
}

#[test]
fn a_route_built_by_hand_is_found() {
    let code = r#"
        Router::new()
            .routed("/a", PageRoute::new().reading(a::<H>).finish())
            .routed("/b", get(b::<H>))
            .routed(
                "/c",
                post(c),
            )
    "#;
    assert_eq!(routes_not_built_by_a_page_route(code).len(), 2);
}

/// The extractors of the pages whose refusal is a `FormError` nobody wrote
/// words for: where a handler takes one, it takes it as a `Result`, so the
/// route says its own. Gives the ones taken bare.
fn extractors_taken_bare(code: &str) -> Vec<String> {
    let mut bare = Vec::new();
    for line in code.lines() {
        let line = line.trim();
        // A parameter of a handler: `name: Type,`.
        let Some((_, kind)) = line.split_once(": ") else {
            continue;
        };
        let kind = kind.trim_end_matches(',');
        if (kind.starts_with("PageQuery<") || kind == "Name") && !line.contains("Result<") {
            bare.push(line.to_owned());
        }
    }
    bare
}

#[test]
fn a_query_or_a_name_is_taken_as_a_result_so_the_route_says_its_own_words() {
    for (file, code) in sources() {
        if file != "crates/vibe/src/dashboard/routes.rs" && file != "crates/vibe/src/oidc/routes.rs"
        {
            continue;
        }
        let bare = extractors_taken_bare(&code);
        assert!(
            bare.is_empty(),
            "{file}: {bare:?} taken without a `Result`: a `FormError` that nobody caught is a \
             `500` (crates/vibe/src/page_input.rs); take it as `Result<_, FormError>`."
        );
    }
}

#[test]
fn a_bare_extractor_is_found() {
    assert_eq!(
        extractors_taken_bare(
            "    query: PageQuery<ListParams>,\n    name: Name,\n    ok: Result<Name, FormError>,\n    q: Result<PageQuery<A>, FormError>,\n"
        )
        .len(),
        2
    );
}

/// Where the API's input is read by hand, by file and form, counted: the
/// extractor of `inputs.rs` hands a query's text to `query::read` (the one
/// reader of a query, which splits and decodes it) and decodes the segment of
/// a path that may hold an escape (a Group, an outbound entry); nothing else
/// of `api/` takes a request's query, its `Uri`, or splits a query on `&`. The
/// count only shrinks.
const API_HAND_READ: [(&str, &str, usize); 2] = [
    ("crates/vibe/src/api/inputs.rs", ".query()", 1),
    ("crates/vibe/src/api/inputs.rs", "percent::decode", 1),
];

/// The forms a query or a body of the API is not read by outside its
/// extractors.
const API_HAND_FORMS: [&str; 8] = [
    "form_urlencoded::parse",
    ".split('&')",
    "percent::decode",
    ".query()",
    "RawQuery",
    "OriginalUri",
    "Uri",
    "serde_json::from_slice",
];

/// How many times each hand reader of the API is written in `code`.
fn api_hand_readers(code: &str) -> BTreeMap<&'static str, usize> {
    let mut found = BTreeMap::new();
    for form in API_HAND_FORMS {
        let n = count(code, form);
        if n > 0 {
            found.insert(form, n);
        }
    }
    found
}

#[test]
fn the_api_reads_its_queries_through_its_extractors_and_nowhere_by_hand() {
    let mut found: BTreeMap<(String, &str), usize> = BTreeMap::new();
    for (file, code) in api_sources() {
        for (form, n) in api_hand_readers(&code) {
            found.insert((file.clone(), form), n);
        }
    }
    let table: BTreeMap<(String, &str), usize> = API_HAND_READ
        .into_iter()
        .map(|(file, form, n)| ((file.to_owned(), form), n))
        .collect();
    assert_eq!(
        found, table,
        "a query is read by hand, or a handler takes the `Uri`, in the API's code (or the count \
         fell: lower it). A query is read by `ApiQuery` (crates/vibe/src/api/inputs.rs)."
    );
}

#[test]
fn the_api_hand_readers_are_found_where_they_are_written() {
    let found = api_hand_readers(
        "p.uri.query(); q.split('&'); async fn h(uri: Uri, RawQuery(q): RawQuery) {} x.query(); MyUriThing",
    );
    assert_eq!(found[".split('&')"], 1);
    assert_eq!(found["Uri"], 1);
    assert_eq!(found["RawQuery"], 2);
    assert_eq!(found[".query()"], 2);
}

/// What `code` takes of `axum::routing`: the names in a `use` of it, and any
/// full path (`axum::routing::get`).
fn routing_taken(code: &str) -> Vec<String> {
    let mut found = Vec::new();
    for statement in code.split(';') {
        let statement = statement.trim_start();
        let Some(imports) = statement
            .strip_prefix("pub(crate) use ")
            .or_else(|| statement.strip_prefix("use "))
        else {
            continue;
        };
        if imports.contains("routing") && imports.contains("axum") {
            found.extend(
                words_of(imports)
                    .into_iter()
                    .filter(|word| !["axum", "routing"].contains(word))
                    .map(str::to_owned),
            );
        }
    }
    for (at, text) in code.match_indices("axum::routing::") {
        let name = words_of(&code[at + text.len()..])
            .first()
            .copied()
            .unwrap_or_default();
        found.push(name.to_owned());
    }
    found
}

#[test]
fn the_apis_routes_are_registered_in_routes_through_api_route_and_no_file_takes_axums_routing() {
    let sources = api_sources();
    for (file, code) in &sources {
        let taken = routing_taken(code);
        if file == "crates/vibe/src/api/extract.rs" {
            // The route builder: only the types it wraps a method router in.
            for name in &taken {
                assert!(
                    ["MethodFilter", "MethodRouter"].contains(&name.as_str()),
                    "{file} takes axum::routing::{name}: a method is `ApiRoute::get` and its kin"
                );
            }
        } else {
            assert!(
                taken.is_empty(),
                "{file} takes axum::routing::{taken:?}: a route is made by `ApiRoute` and \
                 registered by `routes()` (crates/vibe/src/api/mod.rs)"
            );
            for form in ["MethodRouter", "MethodFilter"] {
                assert!(!code.contains(form), "{file} names {form}");
            }
        }
    }
    let (_, mod_rs) = sources
        .iter()
        .find(|(file, _)| file == "crates/vibe/src/api/mod.rs")
        .unwrap();
    // `routes()` is made of nothing else: each path is registered with what
    // `ApiRoute` made (`Finished`, the one type `register` takes).
    assert_eq!(
        count(mod_rs, "table.register("),
        count(mod_rs, "&route()"),
        "every `table.register(` takes a route `ApiRoute` made"
    );
    assert!(count(mod_rs, "&route()") >= 30);
    assert!(
        sources
            .iter()
            .any(|(_, code)| code.contains("pub(crate) struct Finished<H>(MethodRouter")),
        "the type `register` takes has a private field"
    );
}

#[test]
fn the_axum_readers_are_taken_in_no_spelling_and_the_features_are_off() {
    let cargo = std::fs::read_to_string(root().join("Cargo.toml")).unwrap();
    let axum = manifest::workspace_dependency(&cargo, "axum").unwrap();
    for feature in ["json", "form", "query", "default"] {
        assert!(
            !axum.features().iter().any(|f| f == feature),
            "axum's `{feature}` feature is on: {axum:?}"
        );
    }
    assert_eq!(axum.default_features(), Some(false), "{axum:?}");
    let clippy = manifest::clippy_refused_paths(
        &std::fs::read_to_string(root().join("clippy.toml")).unwrap(),
    );
    for name in [
        "axum::Json",
        "axum::Form",
        "axum::extract::Query",
        "axum::extract::Path",
    ] {
        assert!(
            clippy.iter().any(|path| path == name),
            "clippy.toml does not refuse {name}"
        );
    }
    let mut found: BTreeMap<(String, String), usize> = BTreeMap::new();
    for (file, code) in sources() {
        for what in takes_axums_own_readers(&code) {
            *found.entry((file.clone(), what)).or_default() += 1;
        }
    }
    let allowed: BTreeMap<(String, String), usize> = AXUM_READER_EXCEPTIONS
        .into_iter()
        .map(|(file, what, n)| ((file.to_owned(), what.to_owned()), n))
        .collect();
    assert_eq!(
        found, allowed,
        "a file takes axum's own `Json`, `Form`, `Query`, `Path` or a raw reader (or the count \
         fell: lower it): a body is read by `ApiJson`, a query by `ApiQuery`, a segment by \
         `Named` or `RawSegment`, and the pages' by `PageForm`, `PageQuery`, `Name`"
    );
}

/// What takes one of axum's readers, counted. The Dashboard's page of the
/// Operation log reads its raw query to give a repeated parameter its own
/// words; `clippy.toml` leaves `RawQuery` out for it. The count only shrinks.
const AXUM_READER_EXCEPTIONS: [(&str, &str, usize); 1] =
    [("crates/vibe/src/dashboard/routes.rs", "use of RawQuery", 1)];

#[test]
fn every_spelling_of_an_axum_reader_is_found() {
    for (code, wanted) in [
        ("use axum::Json;", "use of Json"),
        ("use axum::{Json, Router};", "use of Json"),
        ("use axum::extract::{Path as P, State};", "use of Path"),
        ("use axum::extract::{self, Query};", "use of Query"),
        (
            "fn f(_: axum::extract::Query<()>) {}",
            "the path axum::extract::Query",
        ),
        ("fn f(_: axum::Form<()>) {}", "the path axum::Form"),
        (
            "use axum::extract as e; fn f(_: e::RawForm) {}",
            "the alias e::RawForm",
        ),
        (
            "use axum as a; fn f(_: a::Json<()>) {}",
            "the alias a::Json",
        ),
        ("use axum_extra::extract::Query;", "axum_extra"),
        (
            "pub(crate) use axum::extract::RawPathParams;",
            "use of RawPathParams",
        ),
    ] {
        let found = takes_axums_own_readers(code);
        assert!(found.iter().any(|f| f == wanted), "{code}: {found:?}");
    }
    for code in [
        "use axum::extract::{State, Request};",
        "fn f(_: axum::extract::Request) {}",
        "use crate::api::extract::ApiJson;",
        "fn f(_: PathBuf, _: JsonView) {}",
    ] {
        assert!(takes_axums_own_readers(code).is_empty(), "{code}");
    }
    assert_eq!(
        sent_types(
            "impl<'a> Sends for crate::x::A<'a> {}\nimpl Sends for B<const N: usize> {}\nimpl Sends for ChangeIn<true> {\n}\nimpl Sends for &C where X: Y {}"
        ),
        ["A", "B", "ChangeIn", "C"]
    );
    assert!(routing_taken("use axum::routing::{get, MethodRouter};").contains(&"get".to_owned()));
    assert_eq!(routing_taken("x(axum::routing::post(h))"), ["post"]);
}

/// `code` with its white space squeezed: a run of it is one space, and none
/// at all beside a punctuation mark (`.`, `(`, `)`, `:`, `,`, `;`, `{`, `}`),
/// so that a line break inside a form (`.collect()` and `.await` on two
/// lines, `percent::\ndecode`) does not hide it from a substring.
fn squeezed(code: &str) -> String {
    const PUNCT: &str = ".():,;{}<>&!";
    let mut out = String::with_capacity(code.len());
    let mut pending = false;
    for c in code.chars() {
        if c.is_whitespace() {
            pending = true;
            continue;
        }
        if pending
            && !PUNCT.contains(c)
            && !out.chars().next_back().is_some_and(|p| PUNCT.contains(p))
        {
            out.push(' ');
        }
        pending = false;
        out.push(c);
    }
    out
}

/// What `code` writes of each of `forms`, counted (a form is a substring of
/// the code with its white space [squeezed](squeezed)).
fn written<'f>(code: &str, forms: &[&'f str]) -> BTreeMap<&'f str, usize> {
    let code = &squeezed(code);
    let mut found = BTreeMap::new();
    for form in forms {
        let starts_a_word = form.starts_with(|c: char| c.is_alphabetic());
        let n = code
            .match_indices(form)
            .filter(|(at, _)| {
                // `x.to_bytes()` takes no body to read: a form that ends at a
                // `(` is one with an argument.
                let takes_an_argument =
                    !form.ends_with('(') || !code[*at + form.len()..].starts_with(')');
                // `into_bytes(` is not `to_bytes(`.
                let starts_here = !starts_a_word
                    || !code[..*at]
                        .chars()
                        .next_back()
                        .is_some_and(|before| before.is_alphanumeric() || before == '_');
                takes_an_argument && starts_here
            })
            .count();
        if n > 0 {
            found.insert(*form, n);
        }
    }
    found
}

/// Every place but `home` that writes one of `forms`, by file and form,
/// counted over the whole program.
fn written_outside<'f>(forms: &[&'f str], home: &str) -> BTreeMap<(String, &'f str), usize> {
    let mut found = BTreeMap::new();
    for (file, code) in sources() {
        if file == home {
            continue;
        }
        for (form, n) in written(&code, forms) {
            found.insert((file.clone(), form), n);
        }
    }
    found
}

fn table_of<'f>(rows: &[(&str, &'f str, usize)]) -> BTreeMap<(String, &'f str), usize> {
    rows.iter()
        .map(|(file, form, n)| (((*file).to_owned(), *form), *n))
        .collect()
}

/// The ways a query's, or a form's, text is split and read as a serde type:
/// `query.rs` is the one reader (the API's `ApiQuery`, the pages' `PageQuery`
/// and `PageForm` all call it, each with its own error).
const QUERY_READERS: [&str; 10] = [
    "MapDeserializer",
    "serde_urlencoded",
    "serde_qs",
    // The reader of `form_urlencoded`, by any import (`use .. ::parse`,
    // `::{parse as p}`, the crate under another name); its `Serializer` and
    // `byte_serialize` write, and are not this.
    "form_urlencoded::parse",
    "form_urlencoded::{parse",
    "form_urlencoded as",
    ".split('&')",
    ".split(\"&\")",
    "decode_with",
    "decode_checked",
];

/// Where a query is read by hand outside `query.rs`, counted. The API's
/// `inputs.rs` decodes a path's segment (a Group, an outbound entry), not a
/// query; `platform_db/address.rs` decodes a database address's escapes; the
/// tool's own pages (`tool/**`) read the local run's and the tool's own port's
/// requests, which the tool's batch moves to `query.rs`; `static_site.rs`
/// decodes a request's whole path once, strictly, to compare it with a
/// Version's static files (blackbox/CONTRACT.md, "Static files: Serving"),
/// not a query (added with the ticket "Static files"). The count only
/// shrinks.
const QUERY_READ_ELSEWHERE: [(&str, &str, usize); 9] = [
    ("crates/vibe/src/api/inputs.rs", "decode_with", 1),
    ("crates/vibe/src/percent.rs", "decode_checked", 2),
    ("crates/vibe/src/percent.rs", "decode_with", 1),
    (
        "crates/vibe/src/platform_db/address.rs",
        "decode_checked",
        1,
    ),
    ("crates/vibe/src/static_site.rs", "decode_checked", 1),
    (
        "crates/vibe/src/tool/browser.rs",
        "form_urlencoded::parse",
        1,
    ),
    ("crates/vibe/src/tool/local/dev.rs", "decode_with", 1),
    ("crates/vibe/src/tool/local/page.rs", ".split('&')", 1),
    ("crates/vibe/src/tool/local/page.rs", "decode_with", 2),
];

#[test]
fn a_query_and_a_form_are_read_by_one_reader() {
    assert_eq!(
        written_outside(&QUERY_READERS, "crates/vibe/src/query.rs"),
        table_of(&QUERY_READ_ELSEWHERE),
        "a query or a form is split and read outside `crates/vibe/src/query.rs` (or the count \
         fell: lower it): the API reads it with `ApiQuery`, a page with `PageQuery` and \
         `PageForm`, which call `query::read`"
    );
}

/// The ways a request's body is read to a bound: `body::read` is the one
/// (the API's gate and `PageForm` call it with their own bound and time, and
/// map its `ReadFailure` to their own refusal).
const BODY_READERS: [&str; 5] = [
    "Limited::new(",
    ".collect().await",
    "to_bytes(",
    "into_data_stream",
    "BodyExt",
];

/// Where a body is collected or limited outside `body.rs`, counted: none is
/// a request's body read whole. `BodyExt` is the import that makes
/// `.collect()` and `.frame()` callable on a body: a row for each file that
/// holds it. The count only shrinks. By row:
///
/// - `client.rs` 3: `client::read_bounded`, the one reader of an answer a
///   client call got, whole to a bound (rule 25; the caller puts its own time
///   around the whole call, connection included);
/// - `gateway/fetch.rs` 1: an outbound answer's body streamed to Application
///   code frame by frame, each frame raced against the connection's end and
///   the request's own end (a body is never held whole);
/// - `ingress.rs` 2: the Application's request body pumped to the code frame
///   by frame as it reads it (`read_body`): `Limited` holds the body's bound
///   over the stream and every frame has its own no-byte wait
///   (`BODY_STALLED_AFTER`), where `body::read` collects a whole body under
///   one time; a body up to the Application's bound is never held whole;
/// - `tool/local/download.rs` 1: a download written to a file frame by
///   frame, each frame within `READ_TIMEOUT`;
/// - `tool/local/run.rs` 1: `vibe request`'s answer read whole in process,
///   keeping what came before a failure (the tool prints it with a warning),
///   which `body::read` would drop.
///
/// (`tool/local/dev.rs` 2 went at the last pass, 2026-11-30: its
/// `read_body` was `body::read` written again, and calls it now.)
const BODY_READ_ELSEWHERE: [(&str, &str, usize); 8] = [
    ("crates/vibe/src/client.rs", ".collect().await", 1),
    ("crates/vibe/src/client.rs", "BodyExt", 1),
    ("crates/vibe/src/client.rs", "Limited::new(", 1),
    ("crates/vibe/src/gateway/fetch.rs", "BodyExt", 1),
    ("crates/vibe/src/ingress.rs", "BodyExt", 1),
    ("crates/vibe/src/ingress.rs", "Limited::new(", 1),
    ("crates/vibe/src/tool/local/download.rs", "BodyExt", 1),
    ("crates/vibe/src/tool/local/run.rs", "BodyExt", 1),
];

#[test]
fn a_request_body_is_read_to_its_bound_by_one_function() {
    assert_eq!(
        written_outside(&BODY_READERS, "crates/vibe/src/body.rs"),
        table_of(&BODY_READ_ELSEWHERE),
        "a body is limited or collected outside `crates/vibe/src/body.rs` (or the count fell: \
         lower it): the API's gate and `PageForm` read a request's body with `body::read`"
    );
}

/// What writes the `request` record or opens the request's span: the record
/// is `RequestServed`, written by `hosts::finish_as_it_is`, and the span is
/// `log::request_span`; `hosts::recorded` does both, once, for the surfaces
/// axum routes (`hosts::record`) and for an Application's request, which
/// Ingress answers with its own body (`hosts::direct`, since 2026-11-30;
/// `ingress.rs` wrote its own until then).
const REQUEST_WRITERS: [&str; 7] = [
    "RequestServed",
    "request_span(",
    "finish_as_it_is(",
    // An aliased import of a writer, which a call by its own name would not show.
    "RequestServed as ",
    "request_span as ",
    "finish_as_it_is as ",
    "record as ",
];

/// Where they are written outside `log.rs` (which defines the span), counted.
const REQUEST_WRITTEN_BY: [(&str, &str, usize); 3] = [
    ("crates/vibe/src/hosts.rs", "RequestServed", 2),
    ("crates/vibe/src/hosts.rs", "finish_as_it_is(", 1),
    ("crates/vibe/src/hosts.rs", "request_span(", 1),
];

#[test]
fn the_request_record_is_written_by_one_layer_and_the_old_path() {
    assert_eq!(
        written_outside(&REQUEST_WRITERS, "crates/vibe/src/log.rs"),
        table_of(&REQUEST_WRITTEN_BY),
        "the `request` record or its span is made somewhere new (or the count fell: lower it): \
         the surfaces axum routes have `hosts::record`, an Application's request `Ingress`"
    );
}

#[test]
fn a_second_reader_of_a_query_a_body_or_a_request_record_is_found() {
    let found = written(
        "x.split('&'); MapDeserializer::new(p); serde_urlencoded::from_str(q); \
         form_urlencoded::parse(b); percent::decode_with(k, p)",
        &QUERY_READERS,
    );
    assert_eq!(found.len(), 5, "{found:?}");
    let found = written(
        "Limited::new(b, 5).collect().await; axum::body::to_bytes(b, 5)",
        &BODY_READERS,
    );
    assert_eq!(found.len(), 3, "{found:?}");
    let found = written(
        "let _ = request_span(&id); finish_as_it_is(&k, r); log::report(&RequestServed {})",
        &REQUEST_WRITERS,
    );
    assert_eq!(found.len(), 3, "{found:?}");
}

#[test]
fn a_reader_is_found_whatever_its_line_breaks_its_import_or_its_alias() {
    // A line break, or a run of white space, inside a form.
    let found = written(
        "b.collect()\n    .await; a\n  .split('&')",
        &[".collect().await", ".split('&')"],
    );
    assert_eq!(found.len(), 2, "{found:?}");
    let found = written("percent::\n  decode_with(k, p)", &["decode_with"]);
    assert_eq!(found.len(), 1, "{found:?}");
    // The other ways a query is split or read, and a body read.
    for (code, forms) in [
        ("x.split(\"&\")", &QUERY_READERS[..]),
        ("use serde_qs as q;", &QUERY_READERS[..]),
        ("use form_urlencoded::parse; parse(b)", &QUERY_READERS[..]),
        (
            "use url::form_urlencoded::{parse as p};",
            &QUERY_READERS[..],
        ),
        (
            "use url::form_urlencoded as f; f::parse(b)",
            &QUERY_READERS[..],
        ),
        (
            "use crate::percent::decode_checked; decode_checked(a, p)",
            &QUERY_READERS[..],
        ),
        ("b.into_data_stream()", &BODY_READERS[..]),
        ("use http_body_util::BodyExt;", &BODY_READERS[..]),
        (
            "use axum::body::to_bytes; to_bytes(b, 5)",
            &BODY_READERS[..],
        ),
        ("use crate::hosts::record as r;", &REQUEST_WRITERS[..]),
        (
            "use crate::ingress::finish_as_it_is as done;",
            &REQUEST_WRITERS[..],
        ),
        ("use crate::log::RequestServed as R;", &REQUEST_WRITERS[..]),
    ] {
        assert!(!written(code, forms).is_empty(), "{code}");
    }
    // What is not one: a call with no argument, a longer name, a writer.
    for (code, forms) in [
        ("e.file_name().to_bytes()", &BODY_READERS[..]),
        ("out.into_bytes()", &BODY_READERS[..]),
        ("form_urlencoded::Serializer::new(s)", &QUERY_READERS[..]),
    ] {
        assert!(written(code, forms).is_empty(), "{code}");
    }
}

#[test]
fn a_file_is_skipped_by_what_declares_it_and_never_by_its_name() {
    // The three test files of the routes are declared `#[cfg(test)]` by their parents.
    for shown in [
        "crates/vibe/src/api/routes_tests.rs",
        "crates/vibe/src/dashboard/routes_tests.rs",
        "crates/vibe/src/oidc/routes_tests.rs",
    ] {
        assert!(is_test_module(shown), "{shown}");
    }
    // A file of the program is not one, whatever it is called.
    for shown in [
        "crates/vibe/src/api/mod.rs",
        "crates/vibe/src/hosts.rs",
        "crates/vibe/src/api/not_declared_tests.rs",
    ] {
        assert!(!is_test_module(shown), "{shown}");
    }
}

// ---------------------------------------------------------------------------
// A path is written once (ADR 0030, rule 17): the API's, the Dashboard's, the
// sign-in address's and the local run's, each in its one home, which the
// server registers and the tool, a page and a redirect build from.
// ---------------------------------------------------------------------------

/// What a path of the program begins with: the API's, the Dashboard's, the
/// sign-in address's and the local run's own.
const PATH_PREFIXES: [&str; 11] = [
    "/v1",
    "/admin",
    "/applications",
    "/_vm",
    "/sign-in",
    "/sign-out",
    "/callback",
    "/tool",
    "/me",
    "/resources",
    "/oidc",
];

/// The files that are the homes: a path is written there and nowhere else.
const PATH_HOMES: [&str; 4] = [
    "crates/vibe/src/api_path.rs",
    "crates/vibe/src/dashboard/path.rs",
    "crates/vibe/src/oidc/path.rs",
    "crates/vibe/src/tool/local/path.rs",
];

/// The rows that are no path of the program, each with its reason: a text a
/// person reads, or a path of something else's. A row is a file, a piece of
/// the literal that holds the path, how many literals have it, and why. The
/// count only shrinks.
const PATH_EXCEPTIONS: [(&str, &str, usize, &str); 2] = [
    (
        "crates/vibe/src/api/error.rs",
        "/v1/",
        5,
        "the sentences of `404`s that tell a person where to go (`POST /v1/applications`, \
         `/v1/resources`, the list of every path of `NoPath`); the black-box tests pin their \
         words, and `routes_tests` holds that `NoPath` names every pattern of `ApiPattern`",
    ),
    (
        "crates/vibe/src/platform_db/steps.rs",
        "GET /v1/applications",
        2,
        "a comment inside the text of a migration step (SQL): applied steps are never edited",
    ),
];

/// Whether `text` holds a path of the program: one of the prefixes, ending
/// there or at `/`, `?`, `#` or `{`, at the start of the literal or after a
/// quote, `=`, `}`, `(`, a backtick or white space inside it (`"{base}/v1/me"`,
/// `"href=\"/admin"`).
///
/// **Not caught:** a path written without its leading `/` where the `/` is
/// joined later (`"v1/me"` after `format!("{}/", base)`), a path made of
/// pieces (`"/v" + "1"`, `concat!`), a path read from a file or built from a
/// `char` list, and text that holds a prefix after another character
/// (`"x/v1/me"`, a URL's `https://host/v1/me`: the `/` follows `t`). The
/// homes are the only place a path is meant to be spelled, so a miss is a
/// review finding, not a guarantee.
fn is_a_program_path(text: &str) -> bool {
    text.match_indices('/').any(|(at, _)| {
        let before = text.get(..at).and_then(|head| head.chars().next_back());
        let starts = before.is_none_or(|c| {
            c == '"'
                || c == '='
                || c == '}'
                || c == '('
                || c == '`'
                || c == '\''
                || c.is_whitespace()
        });
        starts
            && text.get(at..).is_some_and(|tail| {
                PATH_PREFIXES.iter().any(|prefix| {
                    tail.strip_prefix(prefix).is_some_and(|rest| {
                        rest.is_empty()
                            || rest.starts_with(['/', '?', '#', '{', ',', '.', ';', ')', '"', '\''])
                            || rest.starts_with(char::is_whitespace)
                    })
                })
            })
    })
}

/// Every string literal of `code` (its text as the source wrote it, escapes
/// decoded), in expressions and in the tokens of a macro's arguments
/// (`format!`, `html!`, `words!`), outside a test module or function.
fn string_literals(code: &str) -> Vec<String> {
    use proc_macro2::TokenTree;
    use syn::visit::Visit;

    fn is_test(attrs: &[syn::Attribute]) -> bool {
        attrs.iter().any(|attr| {
            let path = attr.path();
            path.is_ident("test")
                || (path.is_ident("cfg")
                    && attr.meta.require_list().is_ok_and(|list| {
                        let tokens = list.tokens.to_string();
                        // `test`, `all(test, ..)`: not `not(test)`, and not
                        // a feature whose name has `test` in it.
                        tokens
                            .split(|c: char| !c.is_alphanumeric() && c != '_')
                            .any(|w| w == "test")
                            && !tokens.contains("not")
                    }))
        })
    }

    fn in_tokens(stream: proc_macro2::TokenStream, into: &mut Vec<String>) {
        for tree in stream {
            match tree {
                TokenTree::Group(group) => in_tokens(group.stream(), into),
                TokenTree::Literal(literal) => {
                    match syn::parse_str::<syn::Lit>(&literal.to_string()) {
                        Ok(syn::Lit::Str(text)) => into.push(text.value()),
                        Ok(syn::Lit::ByteStr(bytes)) => {
                            into.push(String::from_utf8_lossy(&bytes.value()).into_owned());
                        }
                        _ => {}
                    }
                }
                TokenTree::Ident(_) | TokenTree::Punct(_) => {}
            }
        }
    }

    struct Found(Vec<String>);

    impl<'ast> Visit<'ast> for Found {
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
        fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
            if !is_test(&item.attrs) {
                syn::visit::visit_impl_item_fn(self, item);
            }
        }
        fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
            if !is_test(&item.attrs) {
                syn::visit::visit_item_impl(self, item);
            }
        }
        fn visit_item_const(&mut self, item: &'ast syn::ItemConst) {
            if !is_test(&item.attrs) {
                syn::visit::visit_item_const(self, item);
            }
        }
        fn visit_item_static(&mut self, item: &'ast syn::ItemStatic) {
            if !is_test(&item.attrs) {
                syn::visit::visit_item_static(self, item);
            }
        }
        fn visit_impl_item_const(&mut self, item: &'ast syn::ImplItemConst) {
            if !is_test(&item.attrs) {
                syn::visit::visit_impl_item_const(self, item);
            }
        }
        fn visit_lit_str(&mut self, text: &'ast syn::LitStr) {
            self.0.push(text.value());
        }
        fn visit_lit_byte_str(&mut self, bytes: &'ast syn::LitByteStr) {
            self.0
                .push(String::from_utf8_lossy(&bytes.value()).into_owned());
        }
        fn visit_macro(&mut self, found: &'ast syn::Macro) {
            in_tokens(found.tokens.clone(), &mut self.0);
        }
    }

    let file = syn::parse_file(code).unwrap_or_else(|e| panic!("not Rust: {e}"));
    let mut found = Found(Vec::new());
    found.visit_file(&file);
    found.0
}

/// The string literals of the program that are a path, by file, outside the
/// homes.
fn paths_written(files: &[(String, String)]) -> BTreeMap<(String, String), usize> {
    let mut written = BTreeMap::new();
    for (shown, code) in files {
        if PATH_HOMES.contains(&shown.as_str()) {
            continue;
        }
        for text in string_literals(code) {
            if is_a_program_path(&text) {
                *written.entry((shown.clone(), text)).or_insert(0) += 1;
            }
        }
    }
    written
}

#[test]
fn a_path_of_the_program_is_written_in_its_home_and_nowhere_else() {
    let written = paths_written(&sources());
    // Each row takes the literals of its file that have its piece, and must
    // take exactly its count; what no row takes is a path written outside its
    // home.
    let mut left = written;
    for (file, piece, count, _reason) in PATH_EXCEPTIONS {
        let taken: Vec<(String, String)> = left
            .keys()
            .filter(|(f, text)| f == file && text.contains(piece))
            .cloned()
            .collect();
        let have: usize = taken.iter().map(|key| left[key]).sum();
        assert_eq!(
            have, count,
            "{file}: the exception for {piece:?} counts {count}, and {have} are found (the \
             count only shrinks)"
        );
        for key in taken {
            left.remove(&key);
        }
    }
    assert!(
        left.is_empty(),
        "a path written outside its home (api_path.rs, dashboard/path.rs, oidc/path.rs, \
         tool/local/path.rs): build it from the table there, so that the server and the \
         client cannot drift: {:?}",
        left.keys().collect::<Vec<_>>()
    );
}

#[test]
fn the_homes_are_files_of_the_program_and_hold_the_paths() {
    for home in PATH_HOMES {
        assert!(root().join(home).is_file(), "{home}");
        let literals = string_literals(&code_of(&fs::read_to_string(root().join(home)).unwrap()));
        assert!(
            literals.iter().any(|text| is_a_program_path(text)),
            "{home} holds no path"
        );
    }
}

#[test]
fn a_path_written_by_hand_is_found_in_every_spelling() {
    let code = r##"
        fn a() { get("/v1/me"); }
        fn b(name: &str) { let _ = format!("/v1/applications/{name}/logs"); }
        fn c() { let _ = html! { a href="/admin/applications" { "x" } }; }
        fn d() { let _ = "/applications/{name}"; }
        fn e() { let _ = r#"/_vm/session"#; }
        fn f() { let _ = "/admin"; let _ = "/sign-out"; let _ = "/tool?x=1"; }
        fn g() { let _ = "/version"; let _ = "/metrics"; let _ = "/me-too"; let _ = "vibe sign-in"; }
        #[cfg(test)]
        mod tests { fn t() { let _ = "/v1/me"; } }
        #[test]
        fn h() { let _ = "/v1/me"; }
        fn i(base: &str) { let _ = format!("{base}/v1/me"); let _ = b"/v1/oidc"; }
        fn j() { let _ = "a href=\"/admin"; let _ = "see /sign-out now"; let _ = "x=/tool"; }
        fn k() { let _ = "https://host/v1/me"; let _ = "v1/me"; let _ = "a/admin"; }
        #[cfg(all(test, unix))]
        fn l() { let _ = "/v1/me/skipped"; }
        #[cfg(test)]
        impl X { fn m() { let _ = "/v1/impl-skipped"; } }
        #[cfg(test)]
        const N: &str = "/v1/const-skipped";
        impl X { #[cfg(test)] const O: &str = "/v1/assoc-skipped"; }
        #[cfg(not(test))]
        fn p() { let _ = "/v1/not-test"; }
    "##;
    let found: Vec<String> = string_literals(code)
        .into_iter()
        .filter(|text| is_a_program_path(text))
        .collect();
    assert_eq!(
        found,
        [
            "/v1/me",
            "/v1/applications/{name}/logs",
            "/admin/applications",
            "/applications/{name}",
            "/_vm/session",
            "/admin",
            "/sign-out",
            "/tool?x=1",
            "{base}/v1/me",
            "/v1/oidc",
            "a href=\"/admin",
            "see /sign-out now",
            "x=/tool",
            "/v1/not-test",
        ]
    );
}

/// The Scheduler consumes a typed decision, never the HTTP compatibility
/// fields written to the request log. Inspect imports (including aliases
/// and globs), qualified paths and access to inferred response values.
fn scheduler_http(code: &str) -> std::collections::BTreeSet<String> {
    use syn::visit::{self, Visit};

    #[derive(Default)]
    struct Check(std::collections::BTreeSet<String>);

    impl Check {
        fn response_member(&mut self, member: &syn::Ident) {
            let name = member.to_string();
            if matches!(
                name.as_str(),
                "status"
                    | "status_mut"
                    | "headers"
                    | "headers_mut"
                    | "extensions"
                    | "extensions_mut"
            ) {
                self.0.insert(name);
            }
        }
    }

    impl<'ast> Visit<'ast> for Check {
        fn visit_ident(&mut self, ident: &'ast syn::Ident) {
            let name = ident.to_string();
            if matches!(
                name.as_str(),
                "axum"
                    | "hyper"
                    | "http"
                    | "http_body"
                    | "http_body_util"
                    | "StatusCode"
                    | "HeaderMap"
                    | "Extensions"
            ) {
                self.0.insert(name);
            }
        }

        fn visit_path(&mut self, path: &'ast syn::Path) {
            let mut segments = path.segments.iter().rev();
            if let (Some(method), Some(owner)) = (segments.next(), segments.next()) {
                if owner.ident == "Request"
                    && matches!(
                        method.ident.to_string().as_str(),
                        "new" | "builder" | "post" | "from_parts"
                    )
                {
                    self.0.insert(format!("Request::{}", method.ident));
                }
                if owner.ident == "Response" {
                    self.response_member(&method.ident);
                }
            }
            visit::visit_path(self, path);
        }

        fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
            self.response_member(&call.method);
            visit::visit_expr_method_call(self, call);
        }

        fn visit_expr_field(&mut self, field: &'ast syn::ExprField) {
            if let syn::Member::Named(member) = &field.member {
                self.response_member(member);
            }
            visit::visit_expr_field(self, field);
        }
    }

    let mut check = Check::default();
    check.visit_file(&syn::parse_file(code).expect("Scheduler parses"));
    check.0
}

#[test]
fn scheduler_http_check_finds_imports_construction_and_inferred_response_access() {
    let sample = r#"
        use ::http::{Request as R, StatusCode as Code};
        use axum::body::*;
        fn schedule() {
            let request = Request::post("/");
            let other = hyper::Request::builder();
            request.extensions_mut().insert(job);
            let headers = response.headers();
            match response.status() {}
            let _ = parts.extensions;
        }
    "#;
    let found = scheduler_http(sample);
    assert_eq!(
        found.into_iter().collect::<Vec<_>>(),
        [
            "Request::builder",
            "Request::post",
            "StatusCode",
            "axum",
            "extensions",
            "extensions_mut",
            "headers",
            "http",
            "hyper",
            "status",
        ]
    );
    assert!(
        scheduler_http(
            r#"
        use crate::jobs::{Claim, ResultOfRun};
        fn schedule(job: Claim) -> ResultOfRun {
            // http::Request::post("/")
            let note = "response.status()";
            dispatch(job)
        }
    "#
        )
        .is_empty()
    );
}

#[test]
fn the_scheduler_neither_builds_http_requests_nor_interprets_http_responses() {
    let mut checked = 0;
    for (file, code) in sources() {
        if file == "crates/vibe/src/scheduler.rs" || file.starts_with("crates/vibe/src/scheduler/")
        {
            checked += 1;
            let found = scheduler_http(&code);
            assert!(
                found.is_empty(),
                "{file} uses {found:?}. Dispatch held work and match its typed outcome in the Scheduler."
            );
        }
    }
    assert!(checked > 0, "Scheduler source not found");
}

/// The API and Dashboard submit Application and Resource commands. Keep
/// the underlying writes, directory claims and audited database work with
/// their owners. Distinguish unrelated calls by receiver or module.
fn command_steps(code: &str) -> std::collections::BTreeSet<String> {
    use syn::visit::{self, Visit};

    #[derive(Default)]
    struct Steps(std::collections::BTreeSet<String>);

    impl Steps {
        fn named_step(&mut self, name: &syn::Ident) {
            let name = name.to_string();
            if matches!(
                name.as_str(),
                "change_sharing"
                    | "make_change"
                    | "check_logins"
                    | "replace_connection"
                    | "install_connection"
                    | "change_texts"
                    | "change_location"
                    | "structure_and_roles"
                    | "pulling"
                    | "begin_structure"
            ) {
                self.0.insert(name);
            }
        }
    }

    impl<'ast> Visit<'ast> for Steps {
        fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
            if let syn::Type::Path(owner) = item.self_ty.as_ref()
                && owner
                    .path
                    .segments
                    .last()
                    .is_some_and(|name| name.ident == "Resources")
                && item.items.iter().any(
                    |method| matches!(method, syn::ImplItem::Fn(f) if f.sig.ident == "grant_local"),
                )
            {
                self.0.insert("Resources::grant_local".into());
            }
            visit::visit_item_impl(self, item);
        }

        fn visit_expr_struct(&mut self, value: &'ast syn::ExprStruct) {
            if value
                .path
                .segments
                .last()
                .is_some_and(|name| name.ident == "Ingress")
            {
                self.0.insert("Ingress literal".into());
            }
            visit::visit_expr_struct(self, value);
        }

        fn visit_use_path(&mut self, path: &'ast syn::UsePath) {
            if path.ident == "structure" {
                match path.tree.as_ref() {
                    syn::UseTree::Name(name) if name.ident == "pull" => {
                        self.0.insert("structure::pull".into());
                    }
                    syn::UseTree::Rename(name) if name.ident == "pull" => {
                        self.0.insert("structure::pull".into());
                    }
                    _ => {}
                }
            }
            visit::visit_use_path(self, path);
        }

        fn visit_use_rename(&mut self, import: &'ast syn::UseRename) {
            self.named_step(&import.ident);
        }

        fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
            let mut parts = path.path.segments.iter().rev();
            if let Some(last) = parts.next() {
                self.named_step(&last.ident);
                if last.ident == "new" && parts.next().is_some_and(|name| name.ident == "Api") {
                    self.0.insert("Api::new".into());
                }
                if last.ident == "pull"
                    && parts
                        .next()
                        .is_some_and(|module| module.ident == "structure")
                {
                    self.0.insert("structure::pull".into());
                }
            }
            visit::visit_expr_path(self, path);
        }

        fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
            self.named_step(&call.method);
            let receiver = match call.receiver.as_ref() {
                syn::Expr::Path(p) => p.path.get_ident(),
                syn::Expr::Field(f) => match &f.member {
                    syn::Member::Named(name) => Some(name),
                    syn::Member::Unnamed(_) => None,
                },
                _ => None,
            };
            if let Some(receiver) = receiver {
                let method = call.method.to_string();
                if (receiver == "root"
                    && matches!(
                        method.as_str(),
                        "claim_guard" | "release" | "undo" | "prepare"
                    ))
                    || (receiver == "prepared" && method == "claim")
                    || (receiver == "registry" && method == "set_disabled")
                    || (receiver == "resources"
                        && matches!(
                            method.as_str(),
                            "register" | "remove" | "unregister" | "grant_local"
                        ))
                {
                    self.0.insert(format!("{receiver}.{method}"));
                }
            }
            visit::visit_expr_method_call(self, call);
        }
    }

    let mut steps = Steps::default();
    steps.visit_file(&syn::parse_file(code).expect("surface parses"));
    steps.0
}

#[test]
fn application_commands_keep_the_list_and_disable_writes_out_of_the_adapters() {
    let steps = command_steps(
        r#"
        fn change() {
            self.change_sharing(user, body);
            registry.make_change(change);
            self.registry.set_disabled(name, user.id.as_str());
            button.set_disabled(true);
        }
        "#,
    );
    assert_eq!(
        steps.into_iter().collect::<Vec<_>>(),
        ["change_sharing", "make_change", "registry.set_disabled"]
    );
    assert!(command_steps("fn view() { button.set_disabled(true); }").is_empty());
}

#[test]
fn resource_steps_are_calls_and_distinguish_unrelated_methods() {
    let steps = command_steps(
        r#"
        fn write() {
            use executor::check_logins as probe;
            probe(login);
            crate::structure::pull(connection);
            let place = resource.pulling();
            let roles = resource.structure_and_roles();
            log.begin_structure(user);
            self.resources.grant_local(user);
            other.grant_local(user);
            other::pull(input);
            queue.pull();
            registry::install_connection(checked);
            registry.replace_connection(checked);
            resources::change_texts(name, texts);
            self.resources.change_location(name, dir);
            self.resources.register(candidate);
            resources.remove(name);
            self.resources.unregister(name);
            root.prepare(directory);
            root.claim_guard(prepared.claim());
            root.release(prepared.claim());
            self.root.undo(files, prepared);
            throttle.claim();
            transaction.prepare(statement);
            guard.release();
            self.routes.register(path);
            items.remove(index);
            self.routes.unregister(path);
            let message = "root.undo() resources.remove() change_texts()";
        }
    "#,
    );
    assert_eq!(
        steps.into_iter().collect::<Vec<_>>(),
        [
            "begin_structure",
            "change_location",
            "change_texts",
            "check_logins",
            "install_connection",
            "prepared.claim",
            "pulling",
            "replace_connection",
            "resources.grant_local",
            "resources.register",
            "resources.remove",
            "resources.unregister",
            "root.claim_guard",
            "root.prepare",
            "root.release",
            "root.undo",
            "structure::pull",
            "structure_and_roles",
        ]
    );
    assert!(command_steps("use crate::structure::pull as read;").contains("structure::pull"));
    assert!(
        command_steps("fn unrelated() { other::pull(); queue.pull(); other.grant_local(user); }")
            .is_empty()
    );
}

fn misplaced_command_step(path: &str, step: &str) -> bool {
    let surface = path.starts_with("api/")
        || path == "api.rs"
        || path.starts_with("dashboard/")
        || path == "dashboard.rs";
    match step {
        "Api::new" | "Ingress literal" => {
            path == "main.rs" || path == "tool/local.rs" || path.starts_with("tool/local/")
        }
        "Resources::grant_local" => true,
        "structure::pull" | "structure_and_roles" | "pulling" | "begin_structure" => {
            path != "resource_access/pull.rs"
        }
        "resources.grant_local" => path != "tool/local/run.rs",
        "prepared.claim" => surface || path.starts_with("tool/local/") || path == "tool/local.rs",
        _ => surface,
    }
}

#[test]
fn neither_entry_point_assembles_ingress_or_the_api_and_only_local_resources_make_local_grants() {
    let steps = command_steps(
        r#"
        impl crate::resources::Resources {
            fn grant_local(&self, group: Group) {}
        }
        fn start() {
            let api = crate::api::Api::new(settings);
            let ingress = ingress::Ingress { api };
        }
        "#,
    );
    assert_eq!(
        steps.into_iter().collect::<Vec<_>>(),
        ["Api::new", "Ingress literal", "Resources::grant_local"]
    );
    assert!(command_steps(
        "impl StandIns { fn grant_local(&self) {} } fn read(ingress: &Ingress) { Other::new(); }"
    ).is_empty());
    for entry in ["main.rs", "tool/local.rs", "tool/local/run.rs"] {
        assert!(misplaced_command_step(entry, "Api::new"));
        assert!(misplaced_command_step(entry, "Ingress literal"));
    }
    assert!(misplaced_command_step(
        "resources/mod.rs",
        "Resources::grant_local"
    ));
}

#[test]
fn local_grants_and_audited_pulls_belong_to_different_owners() {
    let local = "tool/local/run.rs";
    let pull = "resource_access/pull.rs";
    for step in [
        "structure::pull",
        "structure_and_roles",
        "pulling",
        "begin_structure",
    ] {
        assert!(!misplaced_command_step(pull, step));
        assert!(misplaced_command_step(local, step));
        assert!(misplaced_command_step("resource_access/mod.rs", step));
    }
    assert!(!misplaced_command_step(local, "resources.grant_local"));
    assert!(misplaced_command_step(pull, "resources.grant_local"));
    assert!(misplaced_command_step(
        "tool/local/mod.rs",
        "resources.grant_local"
    ));
}

#[test]
fn application_changes_resource_changes_local_grants_and_pulls_stay_with_their_owners() {
    let mut found = BTreeMap::new();
    for (file, code) in sources() {
        let Some(path) = file.strip_prefix("crates/vibe/src/") else {
            continue;
        };
        let mut steps = command_steps(&code);
        steps.retain(|step| misplaced_command_step(path, step));
        if !steps.is_empty() {
            found.insert(file, steps);
        }
    }
    assert!(
        found.is_empty(),
        "Application or Resource steps outside their owner: {found:#?}"
    );
}

/// The runner consumes the prepared work. Neither the Version nor the
/// Trusted context can be supplied independently at the call.
fn consumes_prepared(signature: &syn::Signature) -> bool {
    let mut args = signature.inputs.iter();
    let (Some(syn::FnArg::Receiver(receiver)), Some(syn::FnArg::Typed(work)), None) =
        (args.next(), args.next(), args.next())
    else {
        return false;
    };
    receiver.reference.is_some()
        && receiver.mutability.is_none()
        && matches!(work.ty.as_ref(), syn::Type::Path(ty)
            if ty.path.segments.last().is_some_and(|s| s.ident == "Prepared"))
}

#[test]
fn a_borrow_or_a_separate_version_is_not_prepared_work() {
    let accepts = |sig| consumes_prepared(&syn::parse_str(sig).unwrap());
    assert!(accepts("fn run(&self, work: Prepared)"));
    assert!(accepts(
        "async fn run(&self, work: admission::Prepared<'_>)"
    ));
    assert!(!accepts("fn run(&self, work: &Prepared)"));
    assert!(!accepts("fn run(&self, work: Prepared, version: Serving)"));
    assert!(!accepts("fn run(&self, invocation: Invocation)"));
}

#[test]
fn the_request_runner_consumes_one_prepared_input_private_to_the_runner() {
    use syn::{ImplItem, Item, Path, Token, Type, Visibility, punctuated::Punctuated};

    let copies = |path: &Path| {
        path.segments
            .last()
            .is_some_and(|s| s.ident == "Clone" || s.ident == "Copy")
    };
    let mut runs = 0;
    let mut declarations = 0;
    for (file, code) in sources() {
        if file != "crates/vibe/src/runner.rs" && !file.starts_with("crates/vibe/src/runner/") {
            continue;
        }
        for item in syn::parse_file(&code).expect("runner parses").items {
            match item {
                Item::Impl(block) => {
                    let Type::Path(ty) = block.self_ty.as_ref() else {
                        continue;
                    };
                    let Some(name) = ty.path.segments.last() else {
                        continue;
                    };
                    if let Some((_, path, _)) = block.trait_ {
                        assert!(
                            !(name.ident == "Prepared" && copies(&path)),
                            "{file}: Prepared is single use"
                        );
                    } else if name.ident == "RequestRunner" {
                        for item in block.items {
                            if let ImplItem::Fn(method) = item
                                && method.sig.ident == "run"
                            {
                                assert!(
                                    consumes_prepared(&method.sig),
                                    "{file}: RequestRunner::run must take &self and one owned Prepared"
                                );
                                runs += 1;
                            }
                        }
                    }
                }
                Item::Struct(work) if work.ident == "Prepared" => {
                    declarations += 1;
                    for attr in work
                        .attrs
                        .iter()
                        .filter(|attr| attr.path().is_ident("derive"))
                    {
                        let traits = attr
                            .parse_args_with(Punctuated::<Path, Token![,]>::parse_terminated)
                            .unwrap();
                        assert!(!traits.iter().any(copies), "{file}: Prepared is single use");
                    }
                    let child = file.starts_with("crates/vibe/src/runner/")
                        && file != "crates/vibe/src/runner/mod.rs";
                    for field in work.fields {
                        let inside = match field.vis {
                            Visibility::Inherited => true,
                            Visibility::Restricted(v) => {
                                v.path.is_ident("self")
                                    || (child && v.path.is_ident("super"))
                                    || v.path
                                        .segments
                                        .iter()
                                        .map(|s| &s.ident)
                                        .eq(["crate", "runner"])
                            }
                            Visibility::Public(_) => false,
                        };
                        assert!(
                            inside,
                            "{file}: a Prepared field is visible outside the runner"
                        );
                    }
                }
                _ => {}
            }
        }
    }
    assert_eq!(runs, 1, "expected one RequestRunner::run");
    assert_eq!(
        declarations, 1,
        "expected one Prepared struct in the runner"
    );
}
