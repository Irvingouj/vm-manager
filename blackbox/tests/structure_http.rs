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
//! The counts are exact: one that falls makes this test fail until the number
//! is lowered, so the table only shrinks. Files only: nothing is built. Test
//! modules are not read.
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

/// The program's source: its path from the repository's root and its text
/// without comments and without its test modules.
fn sources() -> Vec<(String, String)> {
    let mut files = Vec::new();
    rust_files(&root().join("crates/vibe/src"), &mut files);
    files.sort();
    let mut read = Vec::new();
    for file in files {
        let shown = file
            .strip_prefix(root())
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/");
        let code = code_of(&fs::read_to_string(&file).unwrap());
        read.push((shown, code));
    }
    assert!(read.len() > 80, "the source was not found: {}", read.len());
    read
}

/// What builds a router, by file and form. A new place is a review finding:
/// a route is registered in `api::routes`, through `ApiRoute`.
const BUILT: [(&str, &str, usize); 10] = [
    ("crates/vibe/src/api/extract.rs", ".fallback(", 3),
    ("crates/vibe/src/api/extract.rs", "MethodRouter", 6),
    ("crates/vibe/src/api/extract.rs", "axum::routing", 1),
    ("crates/vibe/src/api/mod.rs", ".route(", 2),
    ("crates/vibe/src/api/mod.rs", "routed(", 30),
    ("crates/vibe/src/api/mod.rs", "MethodRouter", 2),
    ("crates/vibe/src/api/mod.rs", "axum::routing", 1),
    ("crates/vibe/src/api/mod.rs", "Router::new(", 1),
    ("crates/vibe/src/api/mod.rs", ".fallback_service(", 1),
    ("crates/vibe/src/hosts.rs", "Router::new(", 1),
];

/// The same for the pages: what builds a router, by file and form. A new
/// place is a review finding: a route of the Dashboard or of the sign-in
/// address is registered in that surface's `routes()`, through its
/// `PageRoute` (crate::page_routes).
const PAGES_BUILT: [(&str, &str, usize); 11] = [
    ("crates/vibe/src/dashboard/routes.rs", ".fallback(", 1),
    ("crates/vibe/src/dashboard/routes.rs", ".route(", 14),
    ("crates/vibe/src/dashboard/routes.rs", "Router::new(", 1),
    ("crates/vibe/src/oidc/routes.rs", ".fallback(", 1),
    ("crates/vibe/src/oidc/routes.rs", ".route(", 6),
    ("crates/vibe/src/oidc/routes.rs", "Router::new(", 2),
    ("crates/vibe/src/page_routes.rs", ".fallback(", 2),
    ("crates/vibe/src/page_routes.rs", ".fallback_service(", 2),
    ("crates/vibe/src/page_routes.rs", "MethodRouter", 5),
    ("crates/vibe/src/page_routes.rs", "Router::new(", 2),
    ("crates/vibe/src/page_routes.rs", "axum::routing", 1),
];

/// The forms that build or wrap a router, which `BUILT` is counted over.
const FORMS: [&str; 10] = [
    ".route(",
    "routed(",
    "Router::new(",
    ".route_layer(",
    ".fallback_service(",
    ".fallback(",
    ".nest(",
    ".merge(",
    "MethodRouter",
    "axum::routing",
];

/// The API's files, where a reason has one writer, `error.rs` first. Not
/// `wire.rs`: it is the one type the tool reads an answer by too, so it
/// names the reasons whose extras it reads (a reader of them, not a writer).
const MOVED: [&str; 11] = [
    "crates/vibe/src/api/error.rs",
    "crates/vibe/src/api/extract.rs",
    "crates/vibe/src/api/inputs.rs",
    "crates/vibe/src/api/credentials.rs",
    "crates/vibe/src/api/admin.rs",
    "crates/vibe/src/api/applications.rs",
    "crates/vibe/src/api/forms.rs",
    "crates/vibe/src/api/mod.rs",
    "crates/vibe/src/api/outbound.rs",
    "crates/vibe/src/api/queries.rs",
    "crates/vibe/src/api/resources.rs",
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

/// Whether `code` takes axum's `Json`, `Query` or `Path` in any way.
fn takes_axums_own_readers(code: &str) -> Vec<String> {
    let mut found = Vec::new();
    for form in [
        "axum::Json",
        "axum::extract::Json",
        "axum::extract::Query",
        "axum::extract::Path",
    ] {
        if code.contains(form) {
            found.push(form.to_owned());
        }
    }
    // `use axum::extract::{Path, ..}`.
    let mut rest = code;
    while let Some(at) = rest.find("axum::extract::{") {
        let inside = &rest[at..];
        let end = inside.find('}').unwrap_or(inside.len());
        for word in inside[..end].split(|c: char| !c.is_alphanumeric() && c != '_') {
            if ["Json", "Query", "Path"].contains(&word) {
                found.push(format!("axum::extract::{{{word}}}"));
            }
        }
        rest = &inside[end..];
    }
    found
}

/// The names `impl Sends for X` is written for.
fn sent_types(code: &str) -> Vec<String> {
    code.match_indices("impl Sends for ")
        .map(|(at, text)| {
            code[at + text.len()..]
                .split(|c: char| !c.is_alphanumeric() && c != '_')
                .next()
                .unwrap_or_default()
                .to_owned()
        })
        .collect()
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
            let from = code[..at].rfind("\n\n").map_or(0, |blank| blank + 2);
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
    let code = "use axum::extract::{FromRequestParts, Path};\n\
                use axum::Json;\n\
                use axum::extract::State;\n";
    assert_eq!(
        takes_axums_own_readers(code),
        ["axum::Json", "axum::extract::{Path}"]
    );
    assert!(takes_axums_own_readers("use axum::extract::{State, Request};").is_empty());

    let code = "impl Sends for A { }\nimpl Sends for B_2 {\n}\n";
    assert_eq!(sent_types(code), ["A", "B_2"]);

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

    let error = "impl E {\n    fn reason(&self) -> &'static str {\n        match self {\n            A | B => \"x-y\",\n            C => \"z\",\n        }\n    }\n}\n";
    let (reasons, function) = reasons_of(error);
    assert_eq!(reasons, ["x-y", "z"]);
    assert!(function.starts_with("fn reason("));
}

#[test]
fn axums_own_json_query_and_path_are_not_used() {
    for (file, code) in sources() {
        let found = takes_axums_own_readers(&code);
        assert!(
            found.is_empty(),
            "{file} takes {found:?}: a body is read by `ApiJson`, a query by `ApiQuery`, a \
             segment by `Named` or `RawSegment` (docs/adr/0030)."
        );
    }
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

#[test]
fn a_type_apijson_reads_refuses_unknown_members_and_has_none_of_no_shape() {
    let sources = sources();
    let mut seen = Vec::new();
    for (file, code) in &sources {
        for name in sent_types(code) {
            // The declarations that are read (derive `Deserialize`): a
            // response's type of the same name is not.
            let read: Vec<&str> = sources
                .iter()
                .flat_map(|(_, other)| structs_of(other, &name))
                .filter(|declaration| declaration.contains("Deserialize"))
                .collect();
            assert!(
                !read.is_empty(),
                "{file}: `impl Sends for {name}` has no struct"
            );
            for declaration in read {
                if let Err(why) = is_strict_and_closed(declaration) {
                    panic!("{file}: {name} is read by `ApiJson` but {why}:\n{declaration}");
                }
            }
            seen.push(name);
        }
    }
    assert!(
        seen.len() >= 3,
        "no `impl Sends for` was found: {seen:?}; the reader does not read the source"
    );
}

#[test]
fn a_reason_has_one_writer_among_the_moved_api_files() {
    let sources = sources();
    let text = |file: &str| {
        sources
            .iter()
            .find(|(shown, _)| shown == file)
            .map(|(_, code)| code.as_str())
            .unwrap()
    };
    let (reasons, function) = reasons_of(text(MOVED[0]));
    assert!(reasons.len() >= 12, "{reasons:?}");
    for file in MOVED {
        let mut code = text(file).to_owned();
        if file == MOVED[0] {
            code = code.replace(&function, "");
        }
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
        .filter(|(file, _)| {
            // `routes_tests.rs` is a test module of its own file.
            file.starts_with("crates/vibe/src/api/") && !file.ends_with("_tests.rs")
        })
        .collect()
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
        if file != MOVED[0] {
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
            ] {
                assert!(
                    !code.contains(form),
                    "{file} makes a refusal with `{form}`: it is an `ApiError`"
                );
            }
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
        // The files of handlers: a method is the route's, never a handler's.
        if [
            "admin.rs",
            "applications.rs",
            "outbound.rs",
            "resources.rs",
            "credentials.rs",
        ]
        .iter()
        .any(|name| file.ends_with(name))
        {
            for form in ["Method::", "method ==", "method !=", "*method"] {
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
        let from = code[..at].rfind("\n\n").map_or(0, |blank| blank + 2);
        let to = rest.find("\n}").map_or(rest.len(), |end| end + 2);
        let declaration = &code[from..at + "struct ".len() + to];
        let attributes = &code[from..at];
        if attributes.contains("derive(") && attributes.contains("Deserialize") {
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
/// query and a form; the rest of what is here is another reader's
/// (`oidc/provider.rs` and `oidc/token.rs` read what the identity provider
/// answers, not a request) or no dispatch at all (`asks_for_a_page` answers
/// whether a request is one a browser makes for a page). The count only
/// shrinks.
const HAND_READ: [(&str, &str, usize); 4] = [
    ("crates/vibe/src/oidc/mod.rs", ".method ==", 2),
    ("crates/vibe/src/oidc/mod.rs", "== Method::", 2),
    (
        "crates/vibe/src/oidc/provider.rs",
        "serde_json::from_slice",
        3,
    ),
    ("crates/vibe/src/oidc/token.rs", "serde_json::from_slice", 1),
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
        // The tests of a surface's routes are a file of their own.
        if !of_the_pages || file.ends_with("_tests.rs") {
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
    let mut chunks = code.split(".route(");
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
        seen += code.matches(".route(").count();
    }
    assert_eq!(
        seen, 20,
        "the routes of the pages were counted where they are written"
    );
}

#[test]
fn a_route_built_by_hand_is_found() {
    let code = r#"
        Router::new()
            .route("/a", PageRoute::new().reading(a::<H>).finish())
            .route("/b", get(b::<H>))
            .route(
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
