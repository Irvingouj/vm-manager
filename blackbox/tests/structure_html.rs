//! Every HTML page the program writes is built by one auto-escaping template
//! mechanism, `maud::html!`, and never by `format!` or `push_str` with a hand
//! call to an escape function (AGENTS.md, Rust rule 20; docs/adr/0033). This
//! reads the program's source and fails on:
//!
//! - a string literal outside `html!` that holds an HTML tag (`<p`, `</a>`,
//!   `<svg `, `<!doctype`, `<!--`; a known element name, not any `<word>`, so
//!   that the placeholders of an error's words, `<name>`, are not tags),
//!   except the counted literals of `TAG_LITERALS`, each a text that is not
//!   HTML;
//! - a string literal outside `html!` that holds an HTML entity (`&lt;`,
//!   `&amp;`, `&quot;`, `&#39;`): that is a hand escape;
//! - a function named for escaping HTML (`escape`, `escape_html`, `html_escape`,
//!   `escape_attr`, `escape_text`);
//! - `PreEscaped(` anywhere but the table `PRE_ESCAPED`, each use with its
//!   reason and its one argument, a constant text the program owns;
//! - `maud` used in a file that is not one of `MAUD_HOMES`, the theme and the
//!   page modules (a surface's response writer takes a `Markup` from them);
//! - the text `text/html` in a file that is not in `TEXT_HTML`, the response
//!   writers of the pages, each of which takes a `Markup`.
//!
//! The counts are exact: one that falls makes this test fail until the number
//! is lowered, so the tables only shrink. Files only: nothing is built.
//! Comments and test modules are not read.
//!
//! **After #100.** Off-limits files of this effort (`engine/`, `runner/`,
//! `main.rs`, `boundary.rs`, `tool/project_tools.rs`) build no HTML today; if
//! one ever does, it is a row in `TAG_LITERALS` marked "after #100".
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
        // A file that is a test module whole (`routes_tests.rs`) is test code.
        if shown.ends_with("_tests.rs") {
            continue;
        }
        let code = code_of(&fs::read_to_string(&file).unwrap());
        read.push((shown, code));
    }
    assert!(read.len() > 80, "the source was not found: {}", read.len());
    read
}

/// The literals outside `html!` that look like a tag and are not HTML: the
/// placeholders of a form or of a SQL comment written in angle brackets.
/// (file, how many, what they are)
const TAG_LITERALS: [(&str, usize, &str); 5] = [
    (
        "crates/vibe/src/api/admin.rs",
        1,
        "`<a Resource's name>`, a placeholder in the words of a refused query",
    ),
    (
        "crates/vibe/src/api/forms.rs",
        4,
        "`<a string>`, `<a declared Resource>`, `<a Version ...>`: placeholders in a form's shape",
    ),
    (
        "crates/vibe/src/platform_db/steps.rs",
        1,
        "`<table>` in a SQL comment of a migration",
    ),
    (
        "crates/vibe/src/tool/generate.rs",
        1,
        "`<table>` in the words the tool prints",
    ),
    (
        "crates/vibe/src/tool/local/mod.rs",
        1,
        "`<table>` in the words the tool prints",
    ),
];

/// `PreEscaped(` and why it is safe: the one argument is a constant the
/// program owns and nothing that came from a request, the database or a file.
/// (file, how many, the argument, why)
const PRE_ESCAPED: [(&str, usize, &str, &str); 1] = [(
    "crates/vibe/src/theme.rs",
    1,
    "PreEscaped(STYLE)",
    "the stylesheet, a `const` of this file: CSS is not markup, and its `>` and `\"` must not be escaped",
)];

/// The files that name `maud`: the one home of the markup the pages share and
/// the pages' own modules, each by how many lines name it.
const MAUD_HOMES: [&str; 6] = [
    "crates/vibe/src/dashboard/admin_pages.rs",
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
const TEXT_HTML: [(&str, usize, &str); 7] = [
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
        "writer: the page of the loopback address, head and body written apart",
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

/// The element names a page of the platform writes (and a few it could):
/// `<` and one of them, then a space, `>` or `/`, is a tag.
const ELEMENTS: &[&str] = &[
    "html", "head", "body", "title", "style", "main", "header", "footer", "nav", "section",
    "article", "aside", "div", "span", "p", "a", "h1", "h2", "h3", "h4", "h5", "h6", "ul", "ol",
    "li", "table", "thead", "tbody", "tr", "td", "th", "form", "input", "button", "select",
    "option", "label", "code", "pre", "svg", "path", "circle", "rect", "ellipse", "time", "dl",
    "dt", "dd", "meta", "strong", "b", "em", "small", "br", "hr", "details", "summary", "textarea",
    "link", "script", "img",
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
            let rest: String = chars[k..].iter().collect();
            if chars[k] == '"' {
                let mut m = k + 1;
                while m < chars.len() && chars[m] != '"' {
                    m += if chars[m] == '\\' { 2 } else { 1 };
                }
                k = m + 1;
                continue;
            }
            if chars[k] == '\''
                && (rest.chars().nth(2) == Some('\'')
                    || (rest.chars().nth(1) == Some('\\') && rest.chars().nth(3) == Some('\'')))
            {
                k += if rest.chars().nth(1) == Some('\\') {
                    4
                } else {
                    3
                };
                continue;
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

/// The tag a literal holds, if it holds one: `<p`, `</a>`, `<svg `,
/// `<!doctype`, `<!--`.
fn tag_in(text: &str) -> Option<String> {
    let lower = text.to_ascii_lowercase();
    if lower.contains("<!doctype") || lower.contains("<!--") {
        return Some("<!".to_owned());
    }
    for (at, _) in lower.match_indices('<') {
        let rest = &lower[at + 1..];
        let rest = rest.strip_prefix('/').unwrap_or(rest);
        for element in ELEMENTS {
            if let Some(after) = rest.strip_prefix(element)
                && after
                    .chars()
                    .next()
                    .is_some_and(|c| c == ' ' || c == '>' || c == '/')
            {
                return Some(format!("<{element}"));
            }
        }
    }
    None
}

/// Whether a literal holds an HTML entity: text that was escaped by hand.
fn entity_in(text: &str) -> bool {
    [
        "&lt;", "&gt;", "&amp;", "&quot;", "&#39;", "&#x27;", "&apos;",
    ]
    .iter()
    .any(|entity| text.contains(entity))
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

/// The names of the functions of `code` that escape HTML by name.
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
        if [
            "escape",
            "escape_html",
            "html_escape",
            "escape_attr",
            "escape_text",
        ]
        .contains(&name.as_str())
        {
            found.push(name);
        }
    }
    found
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
        "fn a() -> Markup { html_cut!() }\nlet y = \"<i>\";\nhtml_cut!()"
    );
    assert!(literals(&cut).iter().all(|l| l != "<b>"));
    // `html!` as the end of a longer word is not the macro.
    assert!(without_html_macros("not_html!{ \"<p>\" }").contains("not_html!"));

    for tagged in [
        "<p>",
        "a <a href=x>b</a>",
        "</div>",
        "<svg class=\"i\"",
        "<!doctype html>",
        "<!-- c -->",
        "<BR/>",
        "x<code>y",
    ] {
        assert!(tag_in(tagged).is_some(), "{tagged}");
    }
    for plain in [
        "<name>",
        "a < b and b > c",
        "<hidden>",
        "<url>:<port>",
        "if a<x {",
        "<schema>.<table>x",
        "<password>",
    ] {
        // `<table>` is a tag; the others are placeholders and comparisons.
        if plain.contains("<table>") {
            assert!(tag_in(plain).is_some(), "{plain}");
        } else {
            assert!(tag_in(plain).is_none(), "{plain}");
        }
    }

    assert!(entity_in("a &lt; b"));
    assert!(entity_in("&#39;"));
    assert!(!entity_in("a & b; c"));

    assert_eq!(
        count_word("PreEscaped(a) MyPreEscaped(b)", "PreEscaped("),
        1
    );
    assert_eq!(
        escape_functions(
            "pub fn escape(t: &str) -> String {}\nfn escaped_lines() {}\nfn html_escape(){}"
        ),
        ["escape", "html_escape"]
    );
}

#[test]
fn no_page_is_built_from_tags_in_a_literal() {
    let mut found: BTreeMap<String, usize> = BTreeMap::new();
    for (file, code) in sources() {
        let n = literals(&without_html_macros(&code))
            .iter()
            .filter(|literal| tag_in(literal).is_some())
            .count();
        if n > 0 {
            found.insert(file, n);
        }
    }
    let table: BTreeMap<String, usize> = TAG_LITERALS
        .iter()
        .map(|(file, n, _)| ((*file).to_owned(), *n))
        .collect();
    assert_eq!(
        found, table,
        "a string literal outside `html!` holds an HTML tag (or the count fell: lower the table). \
         A page is built by `maud::html!`, which escapes what it interpolates (docs/adr/0033)."
    );
}

#[test]
fn no_text_is_escaped_by_hand() {
    for (file, code) in sources() {
        let outside = without_html_macros(&code);
        let entities: Vec<String> = literals(&outside)
            .into_iter()
            .filter(|literal| entity_in(literal))
            .collect();
        assert!(
            entities.is_empty(),
            "{file} writes an HTML entity by hand in {entities:?}: `maud` escapes what a page \
             interpolates (docs/adr/0033)."
        );
        let functions = escape_functions(&outside);
        assert!(
            functions.is_empty(),
            "{file} defines {functions:?}: there is no hand escape of HTML, `maud` escapes."
        );
        for form in [
            ".replace('<'",
            ".replace(\"<\"",
            ".replace('&'",
            ".replace(\"&\"",
        ] {
            assert!(
                !outside.contains(form),
                "{file} replaces a character of HTML by hand with {form}: `maud` escapes."
            );
        }
    }
}

#[test]
fn pre_escaped_is_used_only_where_the_table_says() {
    let mut found: BTreeMap<String, usize> = BTreeMap::new();
    let mut arguments: Vec<(String, String)> = Vec::new();
    for (file, code) in sources() {
        let n = count_word(&code, "PreEscaped(");
        if n > 0 {
            found.insert(file.clone(), n);
            for (at, _) in code.match_indices("PreEscaped(") {
                let argument: String = code[at..]
                    .chars()
                    .take_while(|c| *c != ')')
                    .chain(std::iter::once(')'))
                    .collect();
                arguments.push((file.clone(), argument));
            }
        }
    }
    let table: BTreeMap<String, usize> = PRE_ESCAPED
        .iter()
        .map(|(file, n, _, _)| ((*file).to_owned(), *n))
        .collect();
    assert_eq!(
        found, table,
        "`PreEscaped(` is written somewhere the table does not say (or the count fell): it is for \
         a constant text the program owns, with its reason in the table, never for a request's, \
         the database's or a file's text (docs/adr/0033)."
    );
    let expected: Vec<(String, String)> = PRE_ESCAPED
        .iter()
        .map(|(file, _, argument, _)| ((*file).to_owned(), (*argument).to_owned()))
        .collect();
    arguments.sort();
    assert_eq!(
        arguments, expected,
        "`PreEscaped` holds another argument than its row names"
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
         what the pages share, a surface's response writer takes a `Markup` (docs/adr/0033)."
    );
}

#[test]
fn text_html_is_written_only_by_the_response_writers_of_the_pages() {
    let mut found: BTreeMap<String, usize> = BTreeMap::new();
    for (file, code) in sources() {
        let n = literals(&code)
            .iter()
            .filter(|literal| literal.contains("text/html"))
            .count();
        if n > 0 {
            found.insert(file, n);
        }
    }
    let table: BTreeMap<String, usize> = TEXT_HTML
        .iter()
        .map(|(file, n, _)| ((*file).to_owned(), *n))
        .collect();
    assert_eq!(
        found, table,
        "`text/html` is written in a file the table does not say (or the count fell): a page's \
         body is a `Markup` that a surface's one response writer turns into bytes."
    );
}

#[test]
fn the_tables_say_what_their_rows_are_for() {
    for (file, _, why) in TAG_LITERALS {
        assert!(!why.is_empty(), "{file}");
    }
    for (file, _, _, why) in PRE_ESCAPED {
        assert!(why.len() > 20, "{file} needs its reason");
    }
    for (file, _, what) in TEXT_HTML {
        assert!(!what.is_empty(), "{file}");
    }
}
