//! Every HTML page the program writes is built by one auto-escaping template
//! mechanism, `maud::html!`, and never by `format!` or `push_str` with a hand
//! call to an escape function (AGENTS.md, Rust rule 26; docs/adr/0034). This
//! reads the program's source (comments and test modules cut; a file is test
//! code whole only when its parent declares it `#[cfg(test)] mod x;`) and
//! fails on, outside `html!`:
//!
//! - a string literal (normal, raw, byte) that holds `<` followed by an ASCII
//!   letter, `/`, `!` or `{`, or that ends with `<`, or that spells `<` as
//!   `\u{3c}` or `\x3c`: a tag, a tag split from its attributes (`"<p"`,
//!   `"<li\n"`), a tag whose name is interpolated (`"<{tag}>"`), the pieces of
//!   a `concat!`. The only ones allowed are the counted rows of
//!   `ANGLE_LITERALS`, the placeholders of the program's words (`<name>`),
//!   so a new one is a decision made here;
//! - `include_str!` or `include_bytes!` of a `.html`, `.htm` or `.svg` file;
//! - a character literal `'<'`;
//! - an HTML entity written by hand (`&lt;`, `&#39;`, `&#{..}`, `&nbsp;`);
//! - `.replace` of `<`, `>`, `&` or `"` by one or by the other;
//! - a function named for escaping or sanitizing (`escape`, `*_escape*`,
//!   `esc`, `esc_*`, `sanitize*`, `encode_html*`) but the named rows of
//!   `ESCAPE_NAMED`, none of which is HTML.
//!
//! and, anywhere:
//!
//! - the identifier `PreEscaped` (imported, aliased, called with or without a
//!   space) beyond the counted rows of `PRE_ESCAPED`, each use with its
//!   reason and its one argument, a constant text the program owns;
//! - a hand `impl Render for`, `render_to` or `Escaper` (a `Render` that
//!   writes raw bytes); there is none, and a new one is `fn render(&self) ->
//!   Markup` built with `html!`, which this test does not flag (it is not an
//!   `impl Render for` that writes through `render_to`);
//! - `.0` of a `Markup` in the maud homes (`.0.push`, `.0 =`, any `.0`);
//! - `maud` named in a file that is not one of `MAUD_HOMES`;
//! - `text/html` (any case), `application/xhtml` or `TEXT_HTML` in a file that
//!   is not in `TEXT_HTML_FILES`, the response writers of the pages and the
//!   files that only read the type.
//!
//! The counts are exact: one that falls makes this test fail until the number
//! is lowered, so the tables only shrink. Files only: nothing is built.
//!
//! `structure_http.rs` skips a file by its name (`_tests.rs`); this test ties
//! the skip to the declaration instead. `structure_classes.rs` and the others
//! have their own `sources()`, not this one.
//!
//! The engine, the runner, `main.rs`, `boundary.rs` and
//! `tool/project_tools.rs` build no HTML (`main.rs` holds two `<domain>`
//! placeholders in words, a row below).
#![expect(
    clippy::string_slice,
    reason = "source text is sliced at positions found in that same text"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

mod support;
use support::{code_of, root, rust_files};

/// The files that are test modules whole: `foo_tests.rs` (or any file) that
/// its parent declares as `#[cfg(test)] mod foo_tests;`.
fn declared_test_files(files: &[(String, String)]) -> BTreeSet<String> {
    let mut found = BTreeSet::new();
    for (file, code) in files {
        let folder = match file.strip_suffix("/mod.rs") {
            Some(folder) => folder.to_owned(),
            None => file.trim_end_matches(".rs").to_owned(),
        };
        let compact: String = code.split_whitespace().collect::<Vec<_>>().join(" ");
        for (at, _) in compact.match_indices("#[cfg(test)]") {
            let mut rest = compact[at + "#[cfg(test)]".len()..].trim_start();
            for visibility in ["pub(crate) ", "pub(super) ", "pub "] {
                if let Some(after) = rest.strip_prefix(visibility) {
                    rest = after;
                }
            }
            if let Some(after) = rest.strip_prefix("mod ")
                && let Some((name, _)) = after.split_once(';')
                && name.chars().all(|c| c.is_alphanumeric() || c == '_')
            {
                found.insert(format!("{folder}/{name}.rs"));
                found.insert(format!("{folder}/{name}/mod.rs"));
            }
        }
    }
    found
}

/// The program's source: its path from the repository's root and its text
/// without comments and without its test modules.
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
        let code = code_of(&fs::read_to_string(&file).unwrap());
        read.push((shown, code));
    }
    assert!(read.len() > 80, "the source was not found: {}", read.len());
    let tests = declared_test_files(&read);
    read.retain(|(file, _)| !tests.contains(file));
    read
}

/// The literals outside `html!` that hold `<` and a letter, `/`, `!` or `{`,
/// or end with `<`, and are not HTML: the placeholders of the program's
/// words and forms (`<name>`), a SQL comment, `<hidden>`.
/// (file, how many, what they are)
const ANGLE_LITERALS: &[(&str, usize, &str)] = &[
    (
        "crates/vibe/src/api/credentials.rs",
        1,
        "the shape of a request body in words",
    ),
    (
        "crates/vibe/src/api/error.rs",
        4,
        "paths and commands with `<name>`, `<host>` in a refusal's words",
    ),
    (
        "crates/vibe/src/api/forms.rs",
        13,
        "the shapes of forms in words, with `<name>`, `<text>`, `<host>`",
    ),
    (
        "crates/vibe/src/executor/mod.rs",
        1,
        "`Target(<hidden>)`, a Debug that hides a secret",
    ),
    (
        "crates/vibe/src/gateway/fetch.rs",
        3,
        "`<host>` in the words refused to Application code",
    ),
    (
        "crates/vibe/src/hidden.rs",
        1,
        "`<hidden>`, what a secret prints",
    ),
    (
        "crates/vibe/src/main.rs",
        2,
        "`<domain>`, `<Group>`: placeholders in the words of a start-up failure and of `vibe setup`, no HTML",
    ),
    (
        "crates/vibe/src/oidc/connection.rs",
        2,
        "the shape of the connection form and `https://<host>` in words",
    ),
    (
        "crates/vibe/src/own_db/provision.rs",
        1,
        "`_app_<n>_platform` in a refusal's words",
    ),
    (
        "crates/vibe/src/own_tls.rs",
        2,
        "`<encrypted>`, `*.<domain>` in the words of a refused certificate",
    ),
    (
        "crates/vibe/src/platform_db/address.rs",
        4,
        "`<role>:<password>@<host>:<port>` in the words of a refused address",
    ),
    (
        "crates/vibe/src/platform_db/steps.rs",
        3,
        "`<schema>.<table>`, `<hex>` in SQL comments of migrations",
    ),
    (
        "crates/vibe/src/resources/connection.rs",
        1,
        "`Connection(<hidden>)`, a Debug that hides a secret",
    ),
    (
        "crates/vibe/src/statement.rs",
        1,
        "`<unparsed>`, what a statement that cannot be read is shown as",
    ),
    (
        "crates/vibe/src/storage/directory.rs",
        2,
        "`<directory>` in words, `Prepared(<hidden>)`",
    ),
    (
        "crates/vibe/src/storage/mod.rs",
        1,
        "`Location(<hidden>)`, a Debug that hides a secret",
    ),
    (
        "crates/vibe/src/structure/definition.rs",
        1,
        "TypeScript source text with generics (`customType<{ .. }>`), not HTML",
    ),
    (
        "crates/vibe/src/tool/admin.rs",
        6,
        "`<name>`, `<group>`, `<level>` in the commands the tool prints",
    ),
    (
        "crates/vibe/src/tool/check.rs",
        1,
        "`<seconds>` in the words the tool prints",
    ),
    (
        "crates/vibe/src/tool/deploy.rs",
        1,
        "`<seconds>` in the words the tool prints",
    ),
    (
        "crates/vibe/src/tool/generate.rs",
        2,
        "`<seconds>`, `<name>` in the words the tool prints",
    ),
    (
        "crates/vibe/src/tool/local/dev.rs",
        2,
        "`<n>` in the words the tool prints",
    ),
    (
        "crates/vibe/src/tool/local/mod.rs",
        3,
        "`<name>: <value>`, `<table>`, `<seconds>` in the words the tool prints",
    ),
    (
        "crates/vibe/src/tool/local/page.rs",
        1,
        "`<id>` in a plain-text 401 body (not HTML)",
    ),
    (
        "crates/vibe/src/tool/local/run.rs",
        2,
        "`<resource>`, `<id>` in the words the tool prints",
    ),
    (
        "crates/vibe/src/tool/mod.rs",
        2,
        "`<domain>`, `<id>` in the words the tool prints",
    ),
    (
        "crates/vibe/src/tool/groups.rs",
        2,
        "`<name>`, `<id>` in the commands the tool prints",
    ),
    (
        "crates/vibe/src/tool/outbound.rs",
        1,
        "`<host>` in the words the tool prints",
    ),
    (
        "crates/vibe/src/tool/sharing.rs",
        3,
        "`<id>` in the words the tool prints",
    ),
    (
        "crates/vibe/src/tool/versions.rs",
        1,
        "`<n>` in the words the tool prints",
    ),
];

/// `PreEscaped` as an identifier and why it is safe: the use has one
/// argument, a constant the program owns, never a request's, the database's
/// or a file's text; the other occurrence is the import.
/// (file, how many, what, why)
const PRE_ESCAPED: [(&str, usize, &str, &str); 1] = [(
    "crates/vibe/src/theme.rs",
    2,
    "use maud::{..PreEscaped..}; PreEscaped(STYLE)",
    "the stylesheet, a `const` of this file: CSS is not markup, and its `>` and `\"` must not be escaped",
)];

/// Functions whose names say escape or sanitize and that are not HTML.
/// (file, name, what)
const ESCAPE_NAMED: &[(&str, &str, &str)] = &[
    (
        "crates/vibe/src/tool/local/mod.rs",
        "escaped_lines",
        "escapes control characters of terminal text",
    ),
    (
        "crates/vibe/src/tool/mod.rs",
        "escaped_line",
        "escapes control characters of terminal text",
    ),
    (
        "crates/vibe/src/tool/theirs.rs",
        "is_escaped",
        "a character the terminal text escapes",
    ),
    (
        "crates/vibe/src/structure/ts_text.rs",
        "escaped",
        "a character TypeScript text escapes",
    ),
];

/// Files that `.replace` a `"` and are not HTML (file, how many, what).
/// The doubling of a SQL identifier's quote is `platform_db::Ident`'s, and
/// the table is empty.
const HAND_REPLACES: &[(&str, usize, &str)] = &[];

/// The files that name `maud`: the one home of the markup the pages share and
/// the pages' own modules.
const MAUD_HOMES: [&str; 7] = [
    "crates/vibe/src/dashboard/admin_pages.rs",
    "crates/vibe/src/dashboard/groups.rs",
    "crates/vibe/src/dashboard/pages.rs",
    "crates/vibe/src/oidc/pages.rs",
    "crates/vibe/src/theme.rs",
    "crates/vibe/src/tool/browser.rs",
    "crates/vibe/src/tool/local/page.rs",
];

/// The files that write `text/html`, and how many times: the writers of a
/// page (each turns a `Markup` into its body), and the files that only read
/// it (an `Accept`, a file's type by its extension).
/// (file, how many, what it does)
const TEXT_HTML_FILES: &[(&str, usize, &str)] = &[
    (
        "crates/vibe/src/dashboard/pages.rs",
        1,
        "writer: the Dashboard's page",
    ),
    (
        "crates/vibe/src/oidc/pages.rs",
        1,
        "writer: the sign-in address's page",
    ),
    (
        "crates/vibe/src/tool/browser.rs",
        1,
        "writer: the page of the loopback address, in hyper's response",
    ),
    (
        "crates/vibe/src/tool/local/page.rs",
        1,
        "writer: the local run's page",
    ),
    (
        "crates/vibe/src/oidc/mod.rs",
        1,
        "reads `Accept` (not a page)",
    ),
    (
        "crates/vibe/src/tool/local/dev.rs",
        1,
        "reads `Accept` (not a page)",
    ),
    (
        "crates/vibe/src/storage/mod.rs",
        1,
        "the type of a stored file by its extension (not a page)",
    ),
];

/// The content of each string literal of `code` (a `"` string, a raw string),
/// escapes left as written. A character literal and a lifetime are not one.
fn literals(code: &str) -> Vec<String> {
    let chars: Vec<char> = code.chars().collect();
    let mut found = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let word_before = i > 0 && (chars[i - 1].is_alphanumeric() || chars[i - 1] == '_');
        if c == '"' {
            let mut j = i + 1;
            while j < chars.len() && chars[j] != '"' {
                j += if chars[j] == '\\' { 2 } else { 1 };
            }
            found.push(chars[i + 1..j.min(chars.len())].iter().collect());
            i = j + 1;
        } else if (c == 'r' || c == 'b') && !word_before {
            // r"..", r#".."#, b"..", br#".."#
            let mut j = i + 1;
            if c == 'b' && chars.get(j) == Some(&'r') {
                j += 1;
            }
            let raw = c == 'r' || j > i + 1;
            let mut hashes = 0;
            while raw && chars.get(j) == Some(&'#') {
                hashes += 1;
                j += 1;
            }
            if chars.get(j) == Some(&'"') && (raw || c == 'b') {
                let start = j + 1;
                let mut end = start;
                loop {
                    if end >= chars.len() {
                        break;
                    }
                    if raw {
                        if chars[end] == '"'
                            && (0..hashes).all(|k| chars.get(end + 1 + k) == Some(&'#'))
                        {
                            break;
                        }
                        end += 1;
                    } else if chars[end] == '"' {
                        break;
                    } else {
                        end += if chars[end] == '\\' { 2 } else { 1 };
                    }
                }
                found.push(chars[start..end.min(chars.len())].iter().collect());
                i = end + 1 + hashes;
            } else {
                i += 1;
            }
        } else if c == '\'' {
            // A character literal `'x'` or `'\n'`; else a lifetime.
            let next = chars.get(i + 1);
            if next == Some(&'\\') && chars.get(i + 3) == Some(&'\'') {
                i += 4;
            } else if next.is_some() && next != Some(&'\\') && chars.get(i + 2) == Some(&'\'') {
                i += 3;
            } else {
                i += 1;
            }
        } else {
            i += 1;
        }
    }
    found
}

/// `code` with every `html! { .. }` (and `html!( .. )`) cut out: what is left
/// is the Rust that builds no markup.
fn without_html_macros(code: &str) -> String {
    let chars: Vec<char> = code.chars().collect();
    let mut out = String::with_capacity(code.len());
    let mut i = 0;
    while i < chars.len() {
        let starts = chars[i] == 'h'
            && chars[i..].iter().take(5).collect::<String>() == "html!"
            && !(i > 0 && (chars[i - 1].is_alphanumeric() || chars[i - 1] == '_'));
        if !starts {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let mut j = i + 5;
        while chars.get(j).is_some_and(|c| c.is_whitespace()) {
            j += 1;
        }
        let Some(&open) = chars.get(j) else { break };
        let close = match open {
            '{' => '}',
            '(' => ')',
            '[' => ']',
            _ => {
                out.push(chars[i]);
                i += 1;
                continue;
            }
        };
        // To the delimiter that closes this one, skipping literals.
        let mut depth = 0;
        let mut k = j;
        while k < chars.len() {
            if chars[k] == '"' {
                let mut m = k + 1;
                while m < chars.len() && chars[m] != '"' {
                    m += if chars[m] == '\\' { 2 } else { 1 };
                }
                k = m + 1;
                continue;
            }
            if chars[k] == '\'' {
                let escaped = chars.get(k + 1) == Some(&'\\') && chars.get(k + 3) == Some(&'\'');
                let plain = chars.get(k + 1) != Some(&'\\') && chars.get(k + 2) == Some(&'\'');
                if escaped || plain {
                    k += if escaped { 4 } else { 3 };
                    continue;
                }
            }
            if chars[k] == open {
                depth += 1;
            } else if chars[k] == close {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            k += 1;
        }
        out.push_str("html_cut!()");
        i = k + 1;
    }
    out
}

/// The content of each string literal of `code`'s kinds above are read by
/// `literals`; this is the one place `<` is judged.
fn angle_in(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    let lower = text.to_ascii_lowercase();
    if lower.contains("\\u{3c}") || lower.contains("\\x3c") || lower.contains("\\u{003c}") {
        return true;
    }
    chars.iter().enumerate().any(|(at, c)| {
        *c == '<'
            && chars
                .get(at + 1)
                .is_none_or(|next| next.is_ascii_alphabetic() || "/!{".contains(*next))
    })
}

/// Whether a literal holds an HTML entity: text that was escaped by hand.
fn entity_in(text: &str) -> bool {
    let chars: Vec<char> = text.chars().collect();
    chars.iter().enumerate().any(|(at, c)| {
        if *c != '&' {
            return false;
        }
        let rest: String = chars[at + 1..].iter().take(10).collect();
        if let Some(after) = rest.strip_prefix('#') {
            return after
                .chars()
                .next()
                .is_some_and(|n| n.is_ascii_digit() || n == '{' || n == 'x' || n == 'X');
        }
        let word: String = rest
            .chars()
            .take_while(|c| c.is_ascii_alphabetic())
            .collect();
        (2..=8).contains(&word.len()) && rest[word.len()..].starts_with(';')
    })
}

/// How many times `form` is written (not as the end of a longer word).
fn count_word(code: &str, form: &str) -> usize {
    code.match_indices(form)
        .filter(|(at, _)| {
            !code[..*at]
                .chars()
                .next_back()
                .is_some_and(|before| before.is_alphanumeric() || before == '_')
        })
        .count()
}

/// How many times the identifier `word` is written (a word on both ends).
fn count_identifier(code: &str, word: &str) -> usize {
    code.match_indices(word)
        .filter(|(at, _)| {
            let before = code[..*at].chars().next_back();
            let after = code[*at + word.len()..].chars().next();
            !before.is_some_and(|c| c.is_alphanumeric() || c == '_')
                && !after.is_some_and(|c| c.is_alphanumeric() || c == '_')
        })
        .count()
}

/// The names of the functions of `code` that are named for escaping.
fn escape_functions(code: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (at, _) in code.match_indices("fn ") {
        if code[..at]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        let name: String = code[at + 3..]
            .trim_start()
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        let lower = name.to_ascii_lowercase();
        if lower.contains("escape")
            || lower.contains("sanitize")
            || lower.contains("sanitise")
            || lower == "esc"
            || lower.starts_with("esc_")
            || lower.starts_with("encode_html")
            || lower.contains("html_encode")
        {
            found.push(name);
        }
    }
    found
}

/// A `.replace` or `.replacen` whose first argument is one of the characters
/// of HTML: `.replace('<'`, `.replace("&"`, `.replace('"'`.
fn hand_replaces(code: &str) -> Vec<String> {
    let mut found = Vec::new();
    for call in [".replace(", ".replacen("] {
        for (at, _) in code.match_indices(call) {
            let rest = code[at + call.len()..].trim_start();
            for first in [
                "'<'", "'>'", "'&'", "'\"'", "\"<\"", "\">\"", "\"&\"", "\"\\\"\"", "'\\\"'",
            ] {
                if rest.starts_with(first) {
                    found.push(format!("{call}{first}"));
                }
            }
        }
    }
    found
}

/// The macros that read a page or a mark from a file: `include_str!` and
/// `include_bytes!` of `.html`, `.htm` or `.svg`; and `concat!` of a `<`.
fn built_from_files_or_pieces(code: &str) -> Vec<String> {
    let mut found = Vec::new();
    for call in ["include_str!", "include_bytes!", "concat!"] {
        for (at, _) in code.match_indices(call) {
            let arguments: String = code[at..].chars().take_while(|c| *c != ')').collect();
            let lower = arguments.to_ascii_lowercase();
            let page = [".html", ".htm\"", ".svg"]
                .iter()
                .any(|e| lower.contains(e));
            if (call != "concat!" && page) || (call == "concat!" && arguments.contains('<')) {
                found.push(arguments);
            }
        }
    }
    found
}

/// The hand `Render`s: `impl Render for`, `impl maud::Render for`,
/// `render_to` and `Escaper`.
fn hand_render(code: &str) -> Vec<String> {
    let mut found = Vec::new();
    let flat: String = code.split_whitespace().collect::<Vec<_>>().join(" ");
    for form in ["Render for ", "render_to", "Escaper"] {
        for (at, _) in flat.match_indices(form) {
            let before = flat[..at].chars().next_back();
            let ok_before = !before.is_some_and(|c| c.is_alphanumeric() || c == '_');
            let render_for = form == "Render for "
                && (flat[..at].ends_with("impl ")
                    || flat[..at].ends_with("maud::")
                    || flat[..at].ends_with("> "));
            if (form == "Render for " && render_for) || (form != "Render for " && ok_before) {
                found.push(form.to_owned());
            }
        }
    }
    found
}

/// Where `.0` is read or written (a tuple field, not a number like `1.0`).
fn tuple_zero(code: &str) -> usize {
    code.match_indices(".0")
        .filter(|(at, _)| {
            let before = code[..*at].chars().next_back();
            let after = code[*at + 2..].chars().next();
            !before.is_some_and(|c| c.is_ascii_digit())
                && !after.is_some_and(|c| c.is_alphanumeric() || c == '_')
        })
        .count()
}

/// The uses of `PreEscaped` that are not an import and not `(STYLE)`.
fn stray_pre_escaped(code: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (at, _) in code.match_indices("PreEscaped") {
        let before = code[..at].chars().next_back();
        let after = code[at + "PreEscaped".len()..].chars().next();
        if before.is_some_and(|c| c.is_alphanumeric() || c == '_')
            || after.is_some_and(|c| c.is_alphanumeric() || c == '_')
        {
            continue;
        }
        let line_start = code[..at].rfind('\n').map_or(0, |n| n + 1);
        let imported = code[line_start..at].trim_start().starts_with("use ");
        let rest = code[at + "PreEscaped".len()..].trim_start();
        if !imported && !rest.starts_with("(STYLE)") {
            found.push(rest.chars().take(30).collect());
        }
    }
    found
}

/// How many literals of `code` hold `<` in a way `angle_in` judges, and are
/// outside `html!`; plus the character literals `'<'`.
fn angle_literals(code: &str) -> usize {
    let outside = without_html_macros(code);
    literals(&outside).iter().filter(|l| angle_in(l)).count()
}

#[test]
fn the_scanner_reads_what_it_should() {
    let code = r##"let a = "x<p>y"; let b = r#"<a href="z">"#; let c = '"'; let d: &'static str = "ok";
        let e = b"<b>"; let f = "tail";"##;
    assert_eq!(
        literals(code),
        ["x<p>y", "<a href=\"z\">", "ok", "<b>", "tail"]
    );
    assert_eq!(literals("let q = \"a\\\"<p>\";"), ["a\\\"<p>"]);

    let cut = without_html_macros(
        "fn a() -> Markup { html! { p { \"<b>\" (x) } div { \"}\" } } }\nlet y = \"<i>\";\nhtml!(q)",
    );
    assert_eq!(
        cut,
        "fn a() -> Markup { html_cut!() }\nlet y = \"<i>\";\nhtml!(q)"
            .replace("html!(q)", "html_cut!()")
    );
    assert!(literals(&cut).iter().all(|l| l != "<b>"));
    assert!(without_html_macros("not_html!{ \"<p>\" }").contains("not_html!"));

    // Every way to write a tag in a literal outside `html!`.
    for bypass in [
        "let s = format!(\"<div{attrs}>\");",
        "let s = format!(\"<{tag}>\");",
        "let s = \"<p\";",
        "let s = \"<li\\n\";",
        "let s = \"<i>\";",
        "let s = \"<iframe src=\";",
        "let s = r#\"<custom-element a=\"b\">\"#;",
        "let s = r\"</main>\";",
        "let s = b\"<br/>\";",
        "let s = \"<!doctype html>\";",
        "let s = \"<!-- x -->\";",
        "let s = \"<\"; let t = \"p\";",
        "let s = \"</\";",
        "let s = \"\\u{3c}p>\";",
        "let s = \"\\x3cp>\";",
        "let s = concat!(\"<\", \"p>\");",
        "let s = \"<math>\";",
        "let s = \"<foreignObject>\";",
    ] {
        assert!(angle_literals(bypass) >= 1, "{bypass}");
    }
    // Not tags: comparisons, generics and text without a bracket.
    for plain in [
        "let s = \"a < b\";",
        "let s = \"a <= b\";",
        "let s = \"<>\";",
        "let s = \"x > y\";",
        "let s: Vec<u8> = Vec::new();",
        "html! { p { \"<p>\" } }",
    ] {
        assert_eq!(angle_literals(plain), 0, "{plain}");
    }
    assert!(built_from_files_or_pieces("include_str!(\"../page.html\")").len() == 1);
    assert!(built_from_files_or_pieces("include_bytes!(\"mark.SVG\")").len() == 1);
    assert!(built_from_files_or_pieces("include_str!(\"../schema.sql\")").is_empty());
    assert_eq!(built_from_files_or_pieces("concat!(\"<\", \"p\")").len(), 1);

    assert!(entity_in("a &lt; b"));
    assert!(entity_in("&#39;"));
    assert!(entity_in("&#{code};"));
    assert!(entity_in("&#x27;"));
    assert!(entity_in("&nbsp;"));
    assert!(!entity_in("a & b; c"));
    assert!(!entity_in("?a=1&b=2"));

    assert_eq!(hand_replaces("s.replace('>', \"x\")").len(), 1);
    assert_eq!(hand_replaces("s.replace('\"', \"&quot;\")").len(), 1);
    assert_eq!(hand_replaces("s.replace( \"&\", \"x\")").len(), 1);
    assert_eq!(hand_replaces("s.replacen('<', \"x\", 1)").len(), 1);
    assert!(hand_replaces("s.replace('a', \"x\")").is_empty());

    assert_eq!(
        count_identifier("PreEscaped(a) MyPreEscaped(b)", "PreEscaped"),
        1
    );
    assert_eq!(
        stray_pre_escaped("use maud::{Markup, PreEscaped};\nPreEscaped(STYLE)"),
        Vec::<String>::new()
    );
    assert_eq!(stray_pre_escaped("x(PreEscaped (format!(\"a\")))").len(), 1);
    assert_eq!(
        stray_pre_escaped("use maud::PreEscaped as Raw;\nRaw(x)").len(),
        0
    );
    assert_eq!(stray_pre_escaped("PreEscaped::<String>(x)").len(), 1);
    assert_eq!(stray_pre_escaped("let a: PreEscaped<String> = x;").len(), 1);

    assert_eq!(
        hand_render("impl Render for Raw { fn render_to(&self, b: &mut String) {} }").len(),
        2
    );
    assert_eq!(hand_render("impl maud::Render for Raw {}").len(), 1);
    assert_eq!(hand_render("impl<'a> maud::Render for Raw<'a> {}").len(), 1);
    assert_eq!(hand_render("impl<'a> Render for Raw<'a> {}").len(), 1);
    assert!(hand_render("fn f(words: impl Render) {}").is_empty());
    assert_eq!(hand_render("let e = maud::Escaper::new(b);").len(), 1);
    assert_eq!(hand_render("impl\n    Render\n    for X {}").len(), 1);
    assert_eq!(tuple_zero("m.0.push_str(x); y.0 = z; 1.0; a.0b"), 2);

    assert_eq!(
        escape_functions(
            "pub fn escape(t: &str) {}\nfn escaped_lines() {}\nfn html_escape(){}\nfn sanitize_name(){}\nfn esc(){}\nfn encode_html_text(){}\nfn rescue(){}"
        ),
        [
            "escape",
            "escaped_lines",
            "html_escape",
            "sanitize_name",
            "esc",
            "encode_html_text"
        ]
    );

    let files = vec![
        (
            "crates/vibe/src/dashboard/mod.rs".to_owned(),
            "#[cfg(test)]\npub(crate) mod routes_tests;\nmod pages;\n#[cfg(test)]\nmod tests {}"
                .to_owned(),
        ),
        (
            "crates/vibe/src/api.rs".to_owned(),
            "#[cfg(test)] mod a_tests;".to_owned(),
        ),
    ];
    let tests = declared_test_files(&files);
    assert!(tests.contains("crates/vibe/src/dashboard/routes_tests.rs"));
    assert!(tests.contains("crates/vibe/src/api/a_tests.rs"));
    assert!(!tests.contains("crates/vibe/src/dashboard/pages.rs"));
}

#[test]
fn no_page_is_built_from_tags_in_a_literal() {
    let mut found: BTreeMap<String, usize> = BTreeMap::new();
    let mut leftovers = Vec::new();
    for (file, code) in sources() {
        let n = angle_literals(&code);
        if n > 0 {
            found.insert(file.clone(), n);
        }
        let outside = without_html_macros(&code);
        let built = built_from_files_or_pieces(&outside);
        if !built.is_empty() {
            leftovers.push(format!("{file}: {built:?}"));
        }
        if outside.contains("'<'") || outside.contains("'\\u{3c}'") {
            leftovers.push(format!("{file}: a character literal '<'"));
        }
    }
    assert!(
        leftovers.is_empty(),
        "a page or a mark is built from a file or from pieces: {leftovers:?} (docs/adr/0034)"
    );
    let table: BTreeMap<String, usize> = ANGLE_LITERALS
        .iter()
        .map(|(file, n, _)| ((*file).to_owned(), *n))
        .collect();
    assert_eq!(
        found, table,
        "a string literal outside `html!` holds `<` and a letter, `/`, `!` or `{{`, or ends with \
         `<` (or the count fell: lower the table). A page is built by `maud::html!`, which \
         escapes what it interpolates; a text with a placeholder in angle brackets is a row of \
         `ANGLE_LITERALS` (docs/adr/0034)."
    );
}

#[test]
fn no_text_is_escaped_by_hand() {
    let named: BTreeSet<(String, String)> = ESCAPE_NAMED
        .iter()
        .map(|(file, name, _)| ((*file).to_owned(), (*name).to_owned()))
        .collect();
    let mut seen_named = BTreeSet::new();
    for (file, code) in sources() {
        let outside = without_html_macros(&code);
        let entities: Vec<String> = literals(&outside)
            .into_iter()
            .filter(|literal| entity_in(literal))
            .collect();
        assert!(
            entities.is_empty(),
            "{file} writes an HTML entity by hand in {entities:?}: `maud` escapes what a page \
             interpolates (docs/adr/0034)."
        );
        for name in escape_functions(&code) {
            let key = (file.clone(), name.clone());
            assert!(
                named.contains(&key),
                "{file} defines `{name}`: there is no hand escape of HTML, `maud` escapes \
                 (a function that is not HTML is a row of `ESCAPE_NAMED`)."
            );
            seen_named.insert(key);
        }
        let replaces = hand_replaces(&outside).len();
        let allowed = HAND_REPLACES
            .iter()
            .find(|(f, _, _)| *f == file)
            .map_or(0, |(_, n, _)| *n);
        assert_eq!(
            replaces, allowed,
            "{file} replaces a character of HTML by hand (or the count fell): `maud` escapes."
        );
    }
    assert_eq!(
        seen_named, named,
        "a row of `ESCAPE_NAMED` names a function that is gone: remove it"
    );
}

#[test]
fn pre_escaped_and_a_hand_render_are_used_only_where_the_table_says() {
    let mut found: BTreeMap<String, usize> = BTreeMap::new();
    for (file, code) in sources() {
        let n = count_identifier(&code, "PreEscaped");
        if n > 0 {
            found.insert(file.clone(), n);
        }
        let stray = stray_pre_escaped(&code);
        assert!(
            stray.is_empty(),
            "{file}: `PreEscaped` is used on {stray:?}: it is for a constant text the program \
             owns (`PreEscaped(STYLE)`), never for a request's, the database's or a file's text \
             (docs/adr/0034)."
        );
        let render = hand_render(&code);
        assert!(
            render.is_empty(),
            "{file} writes a `Render` by hand ({render:?}): it writes raw bytes. Build a part of \
             a page with a function that returns `Markup` from `html!`."
        );
        if MAUD_HOMES.contains(&file.as_str()) {
            assert_eq!(
                tuple_zero(&code),
                0,
                "{file} reads or writes the `.0` of a `Markup`: that is the raw text"
            );
        }
    }
    let table: BTreeMap<String, usize> = PRE_ESCAPED
        .iter()
        .map(|(file, n, _, _)| ((*file).to_owned(), *n))
        .collect();
    assert_eq!(
        found, table,
        "`PreEscaped` is written somewhere the table does not say (or the count fell) \
         (docs/adr/0034)."
    );
}

#[test]
fn maud_is_named_only_in_the_theme_and_the_page_modules() {
    let mut found: Vec<String> = Vec::new();
    for (file, code) in sources() {
        if count_word(&code, "maud") > 0 {
            found.push(file);
        }
    }
    let table: Vec<String> = MAUD_HOMES.iter().map(|file| (*file).to_owned()).collect();
    assert_eq!(
        found, table,
        "`maud` is named in a file the table does not say (or no longer in one): the theme holds \
         what the pages share, a surface's response writer takes a `Markup` (docs/adr/0034)."
    );
}

#[test]
fn text_html_is_written_only_by_the_response_writers_of_the_pages() {
    let mut found: BTreeMap<String, usize> = BTreeMap::new();
    for (file, code) in sources() {
        let n = literals(&code)
            .iter()
            .map(|literal| literal.to_ascii_lowercase())
            .filter(|literal| {
                literal.contains("text/html") || literal.contains("application/xhtml")
            })
            .count()
            + count_identifier(&code, "TEXT_HTML")
            + count_identifier(&code, "TEXT_HTML_UTF_8");
        if n > 0 {
            found.insert(file, n);
        }
    }
    let table: BTreeMap<String, usize> = TEXT_HTML_FILES
        .iter()
        .map(|(file, n, _)| ((*file).to_owned(), *n))
        .collect();
    assert_eq!(
        found, table,
        "`text/html` (or `TEXT_HTML`) is written in a file the table does not say (or the count \
         fell): a page's body is a `Markup` that a surface's one response writer turns into bytes."
    );
}

#[test]
fn the_tables_say_what_their_rows_are_for() {
    for (file, _, why) in ANGLE_LITERALS {
        assert!(!why.is_empty(), "{file}");
    }
    for (file, _, _, why) in PRE_ESCAPED {
        assert!(why.len() > 20, "{file} needs its reason");
    }
    for (file, name, what) in ESCAPE_NAMED {
        assert!(!what.is_empty(), "{file} {name}");
    }
    for (file, _, what) in TEXT_HTML_FILES {
        assert!(!what.is_empty(), "{file}");
    }
}
