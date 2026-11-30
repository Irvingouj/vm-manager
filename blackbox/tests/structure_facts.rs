//! A fact that is written in more than one file is the same in each. These
//! are the ones no build ties together: the program is Rust, the SDK's
//! tooling is JavaScript, a fixture project is a folder of plain files, and
//! the release's image is named in a workflow, a script and the harness.
//!
//! - The names no Application may take: `crates/vibe/src/origin.rs` and the
//!   SDK's check of a Manifest (`sdk/src/tooling/manifest.ts`), which refuses
//!   before the API would.
//! - The `tsconfig.json` a new project is given (`crates/vibe/template/`)
//!   and the copies the fixture projects carry: the fixtures stand for what
//!   `vibe new` writes, so they are held to it.
//! - The exact versions of the tools the npm workspace pins, one each
//!   wherever a `package.json` pins one exactly.
//! - The image a release publishes.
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

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

mod support;
use support::{read, root};

/// The texts between double quotes in `text`.
fn quoted(text: &str) -> Vec<String> {
    text.split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

/// The first line of `path` that has `mark`.
fn line_with(path: &str, mark: &str) -> String {
    read(path)
        .lines()
        .find(|line| line.contains(mark))
        .unwrap_or_else(|| panic!("{path}: no line with {mark:?}"))
        .to_owned()
}

/// The files named `name` under `folder`, outside what is installed or
/// built.
fn files_named(folder: &Path, name: &str, into: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let last = path.file_name().unwrap().to_str().unwrap().to_owned();
        if path.is_dir() {
            if last != "node_modules" && last != "target" && !last.starts_with('.') {
                files_named(&path, name, into);
            }
        } else if last == name {
            into.push(path);
        }
    }
}

#[test]
fn the_sdk_reserves_the_names_the_program_reserves() {
    let origin = read("crates/vibe/src/origin.rs");
    // `pub const API_NAME: &str = "api";` and its like, by name.
    let named: BTreeMap<&str, String> = origin
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("pub const ")?;
            let (name, value) = rest.split_once(": &str = ")?;
            Some((name, quoted(value).into_iter().next()?))
        })
        .collect();
    let list = line_with("crates/vibe/src/origin.rs", "pub const RESERVED_NAMES");
    let list = &list[list.find("= [").unwrap() + 3..list.rfind(']').unwrap()];
    let program: BTreeSet<String> = list
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| match part.strip_prefix('"') {
            Some(text) => text.trim_end_matches('"').to_owned(),
            None => named
                .get(part)
                .unwrap_or_else(|| panic!("origin.rs: {part} is not a text constant"))
                .clone(),
        })
        .collect();
    let sdk: BTreeSet<String> = quoted(&line_with(
        "sdk/src/tooling/manifest.ts",
        "const RESERVED = new Set(",
    ))
    .into_iter()
    .collect();
    assert!(
        program.len() >= 3,
        "origin.rs: the reserved names were not read: {program:?}"
    );
    assert_eq!(
        program, sdk,
        "the names no Application may take differ between crates/vibe/src/origin.rs (left) \
         and sdk/src/tooling/manifest.ts (right): `vibe check` and the API would disagree about \
         a name. Change both."
    );
}

#[test]
fn a_fixture_project_has_the_tsconfig_a_new_project_is_given() {
    let given = read("crates/vibe/template/tsconfig.json");
    let mut copies = Vec::new();
    files_named(
        &root().join("blackbox/fixtures"),
        "tsconfig.json",
        &mut copies,
    );
    files_named(
        &root().join("blackbox/sdk-types/projects"),
        "tsconfig.json",
        &mut copies,
    );
    assert!(
        copies.len() >= 5,
        "the fixture projects were not found: {copies:?}"
    );
    let differing: Vec<_> = copies
        .iter()
        .filter(|path| fs::read_to_string(path).unwrap() != given)
        .collect();
    assert!(
        differing.is_empty(),
        "these fixture projects' tsconfig.json is not the one `vibe new` writes \
         (crates/vibe/template/tsconfig.json): {differing:?}. A fixture stands for a real \
         project: when the template's file changes, copy it to each."
    );
}

#[test]
fn a_tool_pinned_exactly_is_one_version_everywhere() {
    let mut manifests = Vec::new();
    for folder in ["sdk", "blackbox"] {
        files_named(&root().join(folder), "package.json", &mut manifests);
    }
    let mut pins: BTreeMap<&str, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    for manifest in &manifests {
        let text = fs::read_to_string(manifest).unwrap();
        for tool in ["drizzle-orm", "esbuild", "typescript"] {
            let mark = format!("\"{tool}\": \"");
            let Some(at) = text.find(&mark) else { continue };
            let version: String = text[at + mark.len()..]
                .chars()
                .take_while(|c| *c != '"')
                .collect();
            // A range (the SDK's peer dependence) is not a pin.
            if version.chars().all(|c| c.is_ascii_digit() || c == '.') {
                let shown = manifest.strip_prefix(root()).unwrap().display().to_string();
                pins.entry(tool)
                    .or_default()
                    .entry(version)
                    .or_default()
                    .push(shown);
            }
        }
    }
    assert_eq!(pins.len(), 3, "the pins were not found: {pins:?}");
    for (tool, versions) in &pins {
        assert_eq!(
            versions.len(),
            1,
            "{tool} is pinned at more than one version: {versions:?}. One version, in every \
             package.json and in package-lock.json."
        );
    }
}

#[test]
fn the_released_image_has_one_name() {
    let after = |path: &str, mark: &str| {
        let line = line_with(path, mark);
        let rest = line.split_once(mark).unwrap().1;
        rest.trim()
            .trim_matches('"')
            .trim_end_matches("\";")
            .to_owned()
    };
    let workflow = after(".github/workflows/release.yml", "      IMAGE: ");
    let script = after("scripts/release-check.sh", "image=");
    let harness = after("blackbox/src/release.rs", "pub const IMAGE: &str = ");
    assert!(
        workflow.contains('/'),
        "the workflow's image was not read: {workflow:?}"
    );
    assert_eq!(
        (workflow.as_str(), workflow.as_str()),
        (script.as_str(), harness.as_str()),
        "the image's name differs between .github/workflows/release.yml ({workflow}), \
         scripts/release-check.sh ({script}) and blackbox/src/release.rs ({harness})"
    );
}

#[test]
fn the_released_tool_has_one_list_of_targets() {
    // `            target: x86_64-unknown-linux-gnu` in the workflow's matrix.
    let workflow: BTreeSet<String> = read(".github/workflows/release.yml")
        .lines()
        .filter_map(|line| line.trim().strip_prefix("target: "))
        .map(|target| target.trim().to_owned())
        .collect();
    // `for target in x86_64-unknown-linux-gnu aarch64-apple-darwin; do`.
    let script: BTreeSet<String> = line_with("scripts/release-check.sh", "for target in ")
        .split_once("for target in ")
        .unwrap()
        .1
        .trim_end_matches("; do")
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    assert!(
        workflow.len() >= 2 && workflow.iter().all(|t| t.contains('-')),
        "the workflow's targets were not read: {workflow:?}"
    );
    assert_eq!(
        workflow, script,
        "the tool's targets differ between .github/workflows/release.yml ({workflow:?}) and \
         scripts/release-check.sh ({script:?}): make the two lists the same"
    );
}

// ---------------------------------------------------------------- the host's words in the SDK
//
// The words the host says to Application code are written in Rust (the
// gateway), and again in the SDK's vocabulary (`sdk/src/vocabulary.ts`, rendered from the
// enums of `crates/vibe/src/gateway/vocabulary.rs`), where Application code is typed against
// them. The enums are the one source; the gateway's writers still write literals, so these
// tests hold what the gateway writes to the enums: a word the
// host can say and the types lack makes a correct program not compile (the
// template's own advice once needed a cast for `host-not-listed`); a word the
// types have and the host never says is a branch that never runs.
//
// The words are read from the Rust text, so the way they are written matters:
// each is read where it is made (the first argument of a refusal's
// constructor, the value after `"kind":` or `"limit":`), and what the test
// cannot read FAILS, naming the file and the line, so that a word never
// escapes the check by the way it is spelt.

/// What one source text said, and what in it could not be read.
#[derive(Default)]
struct Words {
    found: BTreeSet<String>,
    /// Each: where, and what was there.
    unreadable: Vec<String>,
}

/// The `const NAME: &str = RHS;` lines of `text` (any visibility), by name.
fn text_constants(text: &str) -> BTreeMap<String, String> {
    text.lines()
        .filter_map(|line| {
            let (head, value) = line.split_once(": &str = ")?;
            if !head.contains("const ") {
                return None;
            }
            let name = head.split_whitespace().last()?;
            Some((
                name.to_owned(),
                value.trim().trim_end_matches(';').to_owned(),
            ))
        })
        .collect()
}

/// The constants a word may be named by: those of the file it is in, then
/// those of the gateway's `mod.rs` (which the other files `use`), then the
/// boundary's (`crate::boundary::NO_REQUEST_REASON`).
struct Constants<'a> {
    own: BTreeMap<String, String>,
    shared: [&'a BTreeMap<String, String>; 2],
}

impl Constants<'_> {
    /// The text a constant is, following `a::b::NAME` and a constant that
    /// is another's name.
    fn resolve(&self, name: &str, depth: usize) -> Option<String> {
        let name = name.rsplit("::").next()?.trim();
        let rhs = self
            .own
            .get(name)
            .or_else(|| self.shared.iter().find_map(|constants| constants.get(name)))?;
        match rhs
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
        {
            Some(text) if !text.contains('"') => Some(text.to_owned()),
            _ if depth < 4 => self.resolve(rhs, depth + 1),
            _ => None,
        }
    }
}

/// The first argument (or the value after a key) at `from` in `code`: up to
/// the first `,`, `)` or `}` outside brackets and strings, trimmed.
fn first_argument(code: &str, from: usize) -> String {
    let mut depth = 0_usize;
    let mut in_text = false;
    let mut escaped = false;
    let mut out = String::new();
    for c in code[from..].chars() {
        if in_text {
            out.push(c);
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_text = false;
            }
            continue;
        }
        match c {
            '"' => in_text = true,
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' | ',' if depth == 0 => break,
            ')' | ']' | '}' => depth -= 1,
            _ => {}
        }
        out.push(c);
    }
    out.trim().to_owned()
}

/// The 1-based line of `at` in `code`.
fn line_of(code: &str, at: usize) -> usize {
    code[..at].matches('\n').count() + 1
}

/// Whether the character before `at` could be part of a name.
fn after_name_char(code: &str, at: usize) -> bool {
    code[..at]
        .chars()
        .next_back()
        .is_some_and(|c| c.is_alphanumeric() || c == '_')
}

/// A spelling the test accepts in place of a literal because it reads the
/// source of the words elsewhere: `argument` is allowed in a file that has
/// `defined_by` (the helper function the argument is the parameter of), or
/// in any file when `defined_by` is empty.
struct Delegate {
    argument: &'static str,
    defined_by: &'static str,
}

/// Reads the word at each place where `marker` precedes it in `code` (the
/// text of `file`, without comments and tests; `places` limits the search to
/// those byte ranges). A word that is a string literal, or a constant that
/// `constants` can resolve, is found; a `delegate` is skipped (its source is
/// read where it is); anything else is unreadable.
fn read_words(
    file: &str,
    code: &str,
    marker: &str,
    places: &[std::ops::Range<usize>],
    constants: &Constants<'_>,
    delegates: &[Delegate],
    words: &mut Words,
) {
    for (at, _) in code.match_indices(marker) {
        if !places.iter().any(|place| place.contains(&at)) {
            continue;
        }
        // A name that ends with the marker is another function's.
        if marker.starts_with(|c: char| c.is_alphanumeric()) && after_name_char(code, at) {
            continue;
        }
        // The definition of the function itself; a method `x.refusal()`
        // reads a refusal, it does not make one.
        if code[..at].ends_with("fn ") || (marker == "refusal(" && code[..at].ends_with('.')) {
            continue;
        }
        let argument = first_argument(code, at + marker.len());
        let literal = argument
            .strip_prefix('"')
            .and_then(|rest| rest.strip_suffix('"'))
            .filter(|text| !text.contains('"'));
        if let Some(text) = literal {
            words.found.insert(text.to_owned());
        } else if let Some(text) = constants.resolve(&argument, 0).filter(|_| {
            argument.rsplit("::").next().is_some_and(|name| {
                !name.is_empty()
                    && name
                        .chars()
                        .all(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit())
            })
        }) {
            words.found.insert(text);
        } else if delegates.iter().any(|delegate| {
            delegate.argument == argument
                && (delegate.defined_by.is_empty() || code.contains(delegate.defined_by))
        }) {
            // Read where the helper is called.
        } else {
            words.unreadable.push(format!(
                "{file}:{}: `{marker}{argument}`",
                line_of(code, at)
            ));
        }
    }
}

/// Fails, listing every unreadable place, when there is one.
fn assert_all_readable(what: &str, words: &Words, how: &str) {
    assert!(
        words.unreadable.is_empty(),
        "a {what} the test cannot read ({how}), at (lines of the file without comments and \
         test modules):\n  {}",
        words.unreadable.join("\n  ")
    );
}

/// The ranges of the `impl Refusal { .. }` blocks of `code`: where `Self` is
/// the refusal.
fn refusal_impls(code: &str) -> Vec<std::ops::Range<usize>> {
    code.match_indices("impl Refusal {")
        .map(|(at, _)| at..code[at..].find("\n}\n").map_or(code.len(), |end| at + end))
        .collect()
}

/// The refusal reasons made in `code` (the gateway file `file`): the first
/// argument of every constructor of the refusal type. `Refusal::new` is the
/// type's only one (its fields are private to the gateway: no `Refusal {`
/// literal but the one inside it, checked here), and `fn refusal(reason, ..)`
/// of `fetch.rs` passes its reason on, so its calls are read as well.
fn reasons_of(file: &str, code: &str, constants: &Constants<'_>, words: &mut Words) {
    let whole = 0..code.len();
    let everywhere = std::slice::from_ref(&whole);
    let delegates = [Delegate {
        argument: "reason",
        defined_by: "fn refusal(reason:",
    }];
    read_words(
        file,
        code,
        "Refusal::new(",
        everywhere,
        constants,
        &delegates,
        words,
    );
    read_words(
        file,
        code,
        "Self::new(",
        &refusal_impls(code),
        constants,
        &delegates,
        words,
    );
    read_words(file, code, "refusal(", everywhere, constants, &[], words);
    // The only literal of the type is the one in `new`.
    let literals = code
        .match_indices("Refusal {")
        .filter(|(at, _)| {
            let before = &code[..*at];
            !before.ends_with("struct ") && !before.ends_with("impl ") && !before.ends_with("-> ")
        })
        .count();
    if literals > 0 {
        words.unreadable.push(format!(
            "{file}: {literals} `Refusal {{ .. }}` literal(s) made outside `Refusal::new`"
        ));
    }
}

/// The kinds of failure made in `code`: the value after each `"kind":`.
fn kinds_of(file: &str, code: &str, constants: &Constants<'_>, words: &mut Words) {
    read_words(
        file,
        code,
        "\"kind\":",
        std::slice::from_ref(&(0..code.len())),
        constants,
        &[],
        words,
    );
}

/// The limits named in `code`: the value after each `"limit":`, and the
/// argument of each call of `limit(` (`fn limit(which)` of `fetch.rs` and
/// `storage.rs` makes the answer from it). `limit.name()` is the executor's
/// `Limit::name`, read separately.
fn limits_of(file: &str, code: &str, constants: &Constants<'_>, words: &mut Words) {
    let delegates = [
        Delegate {
            argument: "which",
            defined_by: "fn limit(which:",
        },
        Delegate {
            argument: "limit.name()",
            defined_by: "",
        },
    ];
    let whole = 0..code.len();
    let everywhere = std::slice::from_ref(&whole);
    read_words(
        file,
        code,
        "\"limit\":",
        everywhere,
        constants,
        &delegates,
        words,
    );
    read_words(file, code, "limit(", everywhere, constants, &[], words);
}

/// The words quoted right after each occurrence of `before` in `text` (white
/// space between them allowed).
fn quoted_after(text: &str, before: &str) -> BTreeSet<String> {
    text.split(before)
        .skip(1)
        .filter_map(|rest| {
            let rest = rest.trim_start().strip_prefix('"')?;
            Some(rest.split('"').next()?.to_owned())
        })
        .collect()
}

/// The words that follow `after` inside the `export type NAME = ...;` of
/// The words of the list `name` in `sdk/src/vocabulary.ts`: the file the
/// host's own enums render (`crates/vibe/src/gateway/vocabulary.rs`), so that
/// the words the gateway's source writes are held to the enums' too.
fn vocabulary_words(name: &str) -> BTreeSet<String> {
    let text = read("sdk/src/vocabulary.ts");
    let at = text
        .find(&format!("export const {name} = ["))
        .unwrap_or_else(|| panic!("sdk/src/vocabulary.ts: no `export const {name}`"));
    let body = &text[at..];
    let end = body
        .find("] as const;")
        .unwrap_or_else(|| panic!("sdk/src/vocabulary.ts: {name} does not end"));
    quoted(&body[..end]).into_iter().collect()
}

/// The gateway's files (every one: any can make a refusal or an answer) and
/// the runner's host calls, as `(path, code)` without comments and tests.
fn answering_sources() -> Vec<(String, String)> {
    let mut files = Vec::new();
    support::rust_files(&root().join("crates/vibe/src/gateway"), &mut files);
    files.push(root().join("crates/vibe/src/runner/host.rs"));
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let text = fs::read_to_string(&path).unwrap();
            (
                path.strip_prefix(root()).unwrap().display().to_string(),
                support::code_of(&text),
            )
        })
        .collect()
}

/// Reads each answering source with `read`, the constants of its own file,
/// the gateway's `mod.rs` and the boundary at hand.
fn read_answering_sources(read_one: impl Fn(&str, &str, &Constants<'_>, &mut Words)) -> Words {
    let module = text_constants(&support::code_of(&read("crates/vibe/src/gateway/mod.rs")));
    let boundary = text_constants(&support::code_of(&read("crates/vibe/src/boundary.rs")));
    let mut words = Words::default();
    for (file, code) in answering_sources() {
        let constants = Constants {
            own: text_constants(&code),
            shared: [&module, &boundary],
        };
        read_one(&file, &code, &constants, &mut words);
    }
    words
}

fn assert_same_words(what: &str, host: &BTreeSet<String>, sdk: &BTreeSet<String>, where_: &str) {
    let missing: Vec<_> = host.difference(sdk).collect();
    let extra: Vec<_> = sdk.difference(host).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "the {what} differ between the host ({where_}) and sdk/src/vocabulary.ts (the host's enums, rendered). The host's source says, and \
         the vocabulary lacks: {missing:?}. The vocabulary has, and the host's source never says: {extra:?}. \
         Change gateway/vocabulary.rs and the source, regenerate the vocabulary, and blackbox/CONTRACT.md."
    );
}

#[test]
fn the_sdk_types_every_reason_the_host_refuses_with_and_no_other() {
    let words = read_answering_sources(reasons_of);
    assert_all_readable(
        "refusal's reason",
        &words,
        "write it as a literal or a constant, so that the vocabulary's `REFUSAL_REASONS` can be held to it; \
         a constant is a `const NAME: &str = \"word\";` line of the same file or of gateway/mod.rs",
    );
    let host = words.found;
    assert!(
        host.len() >= 14,
        "the host's refusal reasons were not read: {host:?}"
    );
    let sdk = vocabulary_words("REFUSAL_REASONS");
    assert_same_words("refusal reasons", &host, &sdk, "crates/vibe/src/gateway/");
}

#[test]
fn the_sdk_types_every_kind_of_failure_the_host_answers_with_and_no_other() {
    let words = read_answering_sources(kinds_of);
    assert_all_readable(
        "failure's kind",
        &words,
        "write it as a literal or a constant, so that the vocabulary's `FAILURE_KINDS` can be held to it",
    );
    let host = words.found;
    assert!(
        host.len() >= 16,
        "the host's kinds of failure were not read: {host:?}"
    );
    let sdk = vocabulary_words("FAILURE_KINDS");
    assert_same_words("kinds of failure", &host, &sdk, "crates/vibe/src/gateway/");
}

#[test]
fn the_sdk_types_every_limit_the_host_names_and_no_other() {
    let mut words = read_answering_sources(limits_of);
    assert_all_readable(
        "limit's name",
        &words,
        "write it as a literal or a constant, so that the vocabulary's `LIMIT_WORDS` can be held to it",
    );
    // `Limit::name` of a statement: `Self::Rows => "rows",`.
    let executor = support::code_of(&read("crates/vibe/src/executor/mod.rs"));
    let limit = executor
        .split("impl Limit {")
        .nth(1)
        .and_then(|rest| rest.split("\n}\n").next())
        .expect("executor/mod.rs: no `impl Limit`");
    words.found.extend(quoted_after(limit, "=>"));
    let host = words.found;
    assert!(host.len() >= 8, "the host's limits were not read: {host:?}");
    let sdk = vocabulary_words("LIMIT_WORDS");
    assert_same_words(
        "limits",
        &host,
        &sdk,
        "crates/vibe/src/gateway/ and executor/mod.rs",
    );
}

/// A sample of every spelling the readers must take or refuse.
#[test]
fn the_readers_of_the_hosts_words_read_what_they_should_and_fail_on_the_rest() {
    let module =
        text_constants("pub const GONE: &str = \"gone\";\npub const ALIAS: &str = other::REAL;");
    let boundary = text_constants("pub const REAL: &str = \"real\";");
    let read_with = |own: &str, read_one: fn(&str, &str, &Constants<'_>, &mut Words)| {
        let constants = Constants {
            own: text_constants(own),
            shared: [&module, &boundary],
        };
        let mut words = Words::default();
        read_one("sample.rs", own, &constants, &mut words);
        words
    };
    let good = r#"
const PRIVATE: &str = "private-one";
impl Refusal {
    fn a() -> Self { Self::new("literal-one", x) }
    fn b() -> Self { Self::new(
        PRIVATE,
        y) }
    fn c() -> Self { Self::new(GONE, z) }
    fn d() -> Self { Self::new(crate::x::ALIAS, z) }
}
fn f() { Refusal::new("literal-two", x); refusal(PRIVATE, None, fix); }
"#;
    let words = read_with(good, reasons_of);
    assert!(words.unreadable.is_empty(), "{:?}", words.unreadable);
    let found: Vec<_> = words.found.iter().map(String::as_str).collect();
    assert_eq!(
        found,
        ["gone", "literal-one", "literal-two", "private-one", "real"]
    );
    // What is no literal and no constant fails, naming the place.
    for (bad, line) in [
        (
            "impl Refusal {\n fn a() { Self::new(&format!(\"x\"), z) }\n}",
            2,
        ),
        ("fn f() { Refusal::new(reason, x) }", 1),
        ("fn f() { Refusal::new(UNKNOWN_ONE, x) }", 1),
        ("fn f() {\n let r = refusal(word, None, fix); }", 2),
        ("fn f() { let r = Refusal { reason: \"x\" }; }", 1),
    ] {
        let words = read_with(bad, reasons_of);
        assert_eq!(words.unreadable.len(), 1, "{bad}: {:?}", words.unreadable);
        assert!(
            words.unreadable[0].starts_with(&format!("sample.rs:{line}"))
                || words.unreadable[0].starts_with("sample.rs: "),
            "{bad}: {:?}",
            words.unreadable
        );
    }
    // A method that reads a refusal does not make one.
    assert!(
        read_with(
            "fn f(w: W) { w.refusal(); }\nimpl T { fn refusal(&self) {} }",
            reasons_of
        )
        .unreadable
        .is_empty()
    );
    // Another type's `Self::new` is not a refusal's.
    assert!(
        read_with("impl Calls {\n fn n() { Self::new(a, b) }\n}", reasons_of)
            .unreadable
            .is_empty()
    );
    // Kinds.
    let words = read_with(
        "json!({ \"kind\": \"unavailable\" }); json!({ \"kind\": PRIVATE_KIND, \"x\": 1 });\nconst PRIVATE_KIND: &str = \"full\";",
        kinds_of,
    );
    assert!(words.unreadable.is_empty(), "{:?}", words.unreadable);
    assert_eq!(
        words.found.iter().map(String::as_str).collect::<Vec<_>>(),
        ["full", "unavailable"]
    );
    let words = read_with("json!({ \"kind\": self.kind() })", kinds_of);
    assert_eq!(words.unreadable.len(), 1);
    let words = read_with("json!({ \"kind\": kind })", kinds_of);
    assert_eq!(words.unreadable.len(), 1);
    // Limits: after any non-identifier character, and a helper's parameter.
    let words = read_with(
        "fn limit(which: &str) -> V { json!({ \"limit\": which }) }\nfn g() { Hop::F(\"t\", limit(\"time\")); x(limit(\"bytes\")); y = limit(\"redirects\"); json!({ \"limit\": \"arguments\" }); json!({ \"limit\": limit.name() }) }",
        limits_of,
    );
    assert!(words.unreadable.is_empty(), "{:?}", words.unreadable);
    assert_eq!(
        words.found.iter().map(String::as_str).collect::<Vec<_>>(),
        ["arguments", "bytes", "redirects", "time"]
    );
    let words = read_with(
        "fn g(w: &str) { x(limit(w)); json!({ \"limit\": w }) }",
        limits_of,
    );
    assert_eq!(words.unreadable.len(), 2, "{:?}", words.unreadable);
    // `which` is a helper's parameter only where the helper is.
    let words = read_with(
        "fn g(which: &str) { json!({ \"limit\": which }) }",
        limits_of,
    );
    assert_eq!(words.unreadable.len(), 1);
    // A cut of a test module takes the module and what is in it, no more.
    let cut = support::code_of(
        "fn a() { Self::new(\"kept\") }\n#[cfg(test)]\nmod tests {\n fn t() { x(\"}\"); { } }\n}\nfn b() { Refusal::new(\"also-kept\", x) }\n",
    );
    assert!(cut.contains("kept") && cut.contains("also-kept") && !cut.contains("fn t()"));
}

#[test]
fn the_sdk_package_ships_its_code_and_not_its_own_checks() {
    // `sdk/package.json`'s `files` names what `npm pack` puts in the package;
    // the SDK's own checks (check.js, the structure it checks against, the
    // table of its casts), its source and its compiler's configuration stay
    // out. A new file of the SDK that is not named there would be missing
    // from the package, so each is either named or one of these.
    const CHECKS: [&str; 9] = [
        "check.js",
        "wire-samples.json",
        "build.js",
        "check-own-structure.d.ts",
        "boundaries.json",
        "tsconfig.json",
        "tsconfig.tooling.json",
        "src",
        "package.json",
    ];
    let package: serde_json::Value = serde_json::from_str(&read("sdk/package.json")).unwrap();
    let files: BTreeSet<String> = package["files"]
        .as_array()
        .expect("sdk/package.json: no `files`")
        .iter()
        .map(|file| file.as_str().unwrap().to_owned())
        .collect();
    // A folder is named by the files in it (`tooling/main.js`), one by one:
    // a folder named whole would pack whatever is left in it.
    let named_folders: BTreeSet<&str> = files
        .iter()
        .filter_map(|file| file.split_once('/').map(|(folder, _)| folder))
        .collect();
    for named in &files {
        assert!(
            !root().join("sdk").join(named).is_dir(),
            "sdk/package.json: `files` names the folder {named}: name its files one by one"
        );
        assert!(
            root().join("sdk").join(named).exists(),
            "sdk/package.json: `files` names {named}, and there is no such file or folder in \
             sdk/ (crates/vibe/build.rs fails the build on it too)"
        );
    }
    for check in CHECKS {
        assert!(
            !files.contains(check),
            "sdk/package.json: `files` names {check}, which is the SDK's own check"
        );
    }
    let mut unnamed = Vec::new();
    for entry in fs::read_dir(root().join("sdk")).unwrap() {
        let name = entry.unwrap().file_name().to_str().unwrap().to_owned();
        if !name.starts_with('.')
            && name != "node_modules"
            && !CHECKS.contains(&name.as_str())
            && !files.contains(&name)
            && !named_folders.contains(name.as_str())
        {
            unnamed.push(name);
        }
    }
    assert!(
        unnamed.is_empty(),
        "sdk/ holds {unnamed:?}, which neither `files` of sdk/package.json names nor is one of \
         the SDK's own checks: name it, or add it to this test's list of checks"
    );
}

/// The number written right after `mark` in `text` (spaces skipped), or a
/// failing test that says what it looked for and where.
fn number_after(path: &str, text: &str, mark: &str) -> u64 {
    let at = text
        .find(mark)
        .unwrap_or_else(|| panic!("{path}: no {mark:?}: the fact this test holds has moved"));
    let digits: String = text[at + mark.len()..]
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits
        .parse()
        .unwrap_or_else(|_| panic!("{path}: no number after {mark:?}"))
}

#[test]
fn the_sdk_and_the_host_bound_a_history_and_a_page_by_the_same_numbers() {
    // The host decides every bound (an SDK call is checked before anything
    // is sent only so that its error is clear), so each number the SDK
    // states is the host's. Three pairs: what the most changes one `history`
    // answers, how many when `limit` is not given, and the same for a
    // Storage list's page.
    let history_sdk = "sdk/src/history.ts";
    let history_host = "crates/vibe/src/gateway/mod.rs";
    let page_host = "crates/vibe/src/storage/mod.rs";
    let types_sdk = "sdk/src/types.ts";
    let sdk = read(history_sdk);
    let host = read(history_host);
    let page = read(page_host);
    let types = read(types_sdk);
    assert_eq!(
        number_after(history_sdk, &sdk, "const MAX_LIMIT ="),
        number_after(history_host, &host, "const HISTORY_LIMIT: i64 ="),
        "the most changes one history answers: {history_sdk} and {history_host} differ"
    );
    assert_eq!(
        number_after(history_sdk, &sdk, "const DEFAULT_LIMIT ="),
        number_after(history_host, &host, "const HISTORY_DEFAULT_LIMIT: i64 ="),
        "the changes a history answers when `limit` is not given: {history_sdk} and {history_host} differ"
    );
    // The same numbers are written in the types, for the Coding agent.
    assert_eq!(
        number_after(
            types_sdk,
            &types,
            "How many changes at most: an integer from 1 to"
        ),
        number_after(history_host, &host, "const HISTORY_LIMIT: i64 =")
    );
    assert_eq!(
        number_after(
            types_sdk,
            &types,
            "The most files and folders a page holds: 1 to"
        ),
        number_after(page_host, &page, "pub const PAGE: usize =")
    );
    let default_of = |after: &str| {
        // "...; 100 when left out" / "...; 100 without it"
        let at = types
            .find(after)
            .unwrap_or_else(|| panic!("{types_sdk}: no {after:?}"));
        number_after(types_sdk, &types[at..], "; ")
    };
    assert_eq!(
        default_of("How many changes at most:"),
        number_after(history_host, &host, "const HISTORY_DEFAULT_LIMIT: i64 =")
    );
    assert_eq!(
        default_of("The most files and folders a page holds:"),
        number_after(page_host, &page, "pub const DEFAULT_PAGE: usize =")
    );
}
