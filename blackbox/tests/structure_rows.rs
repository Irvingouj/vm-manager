//! A row is read by the names of its columns, into a type that reads itself
//! (AGENTS.md, Rust rule 16). This reads the program's source and fails on:
//!
//! - a `.try_get(` or `.try_get::<..>(` whose first argument is not a string
//!   literal, and a `column(` (`platform_db::column`) whose second argument
//!   is not one: a column is named in the call, never by its position or by
//!   a variable. The one exception is the body of `platform_db::column`
//!   itself, which passes its own `&str` on;
//! - a function (a closure counts for the function around it) that reads two
//!   columns or more and is not the body of an `impl .. FromRow for ..`: the
//!   columns of a row are read by the row's type, beside the statement that
//!   makes it. A single read (a count, a `RETURNING id`) stays where it is;
//! - a typed binding of a `Row` (`row: &Row`, `|row: &Row|`, `: Row`,
//!   `: &tokio_postgres::Row`, `: &[Row]`) outside an `impl .. FromRow for ..`:
//!   a function that takes a row would read its columns one at a time, each
//!   in a function of its own, and the two-reads rule would not see it;
//! - `column` renamed on import (`column as ..`);
//! - `SimpleQueryRow` and `SimpleQueryMessage::Row`: a simple query's row
//!   is read by position only.
//!
//! What remains allowed, exactly: in a function that does not take a `Row`,
//! one read of a named column of a row that function got from its own query
//! (`column(&row, "n")` after a `query_one`, a `RETURNING id`); and the
//! `impl FromRow for ..` of a type, which may read as many as it likes. The
//! impl is recognized by its header being `impl FromRow for`, `impl
//! platform_db::FromRow for` or `impl crate::platform_db::FromRow for` (with
//! generics before the trait), and nothing looser.
//!
//! `Row::get` (which also panics) is forbidden by type, in `clippy.toml`.
//!
//! The exceptions that remain are named below with their number, and the
//! number must be exact: one that is removed makes this test fail until the
//! number is lowered, so the list only shrinks.
//!
//! Not read: the engine, the runner, `main.rs`, `boundary.rs` and
//! `tool/project_tools.rs`, which ADR 0024 is rewriting, vendored code, and
//! test modules. Files only: nothing is built.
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

/// The functions that read two columns or more outside an `impl FromRow`,
/// by file, function and number of reads (the number is exact). The list
/// only shrinks.
const MANY_READS_ALLOWED: [(&str, &str, usize); 0] = [];

/// The places outside an `impl FromRow` that hold a `Row` or `&[Row]` as a
/// typed binding (a parameter, a closure parameter, a `let`, a field), by
/// file, function and number of such places (exact). A function that takes a
/// row reads it in pieces; the columns of a row are read by its type.
///
/// `platform_db/mod.rs` is the one home of the reader: `column` takes the
/// row it reads, `all` the rows it hands to `FromRow`, and `FromRow::from_row`
/// is the trait's own method.
const ROW_TAKERS_ALLOWED: [(&str, &str, usize); 3] = [
    ("crates/vibe/src/platform_db/mod.rs", "all", 1),
    ("crates/vibe/src/platform_db/mod.rs", "column", 1),
    ("crates/vibe/src/platform_db/mod.rs", "from_row", 1),
];

/// The one function whose `try_get` passes a name on.
const NAME_PASSED_ON: (&str, &str) = ("crates/vibe/src/platform_db/mod.rs", "column");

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
        if NOT_READ.iter().any(|not| shown.starts_with(not)) {
            continue;
        }
        let code = code_of(&fs::read_to_string(&file).unwrap());
        read.push((shown, code));
    }
    assert!(read.len() > 80, "the source was not found: {}", read.len());
    read
}

fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `chars` with every string, raw string and character literal blanked out
/// (same length), so that brackets and commas in them count for nothing.
fn masked(chars: &[char]) -> Vec<char> {
    let mut out = chars.to_vec();
    let mut i = 0;
    while i < chars.len() {
        let end = match chars[i] {
            '"' => Some(string_end(chars, i)),
            'r' | 'b' if i == 0 || !is_word(chars[i - 1]) => raw_or_byte_end(chars, i),
            '\'' => char_end(chars, i),
            _ => None,
        };
        match end {
            Some(end) => {
                for slot in out.iter_mut().take(end).skip(i) {
                    *slot = ' ';
                }
                i = end;
            }
            None => i += 1,
        }
    }
    out
}

/// The end of the `"` string that starts at `from`.
fn string_end(chars: &[char], from: usize) -> usize {
    let mut i = from + 1;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 2,
            '"' => return i + 1,
            _ => i += 1,
        }
    }
    chars.len()
}

/// The end of `r"..`, `r#".."#`, `b".."` and `br#".."#` at `at`, if one starts there.
fn raw_or_byte_end(chars: &[char], at: usize) -> Option<usize> {
    let mut i = at + 1;
    if chars[at] == 'b' {
        if chars.get(i) == Some(&'"') {
            return Some(string_end(chars, i));
        }
        if chars.get(i) != Some(&'r') {
            return None;
        }
        i += 1;
    }
    let mut hashes = 0;
    while chars.get(i) == Some(&'#') {
        hashes += 1;
        i += 1;
    }
    if chars.get(i) != Some(&'"') {
        return None;
    }
    i += 1;
    while i < chars.len() {
        if chars[i] == '"' && (0..hashes).all(|h| chars.get(i + 1 + h) == Some(&'#')) {
            return Some(i + 1 + hashes);
        }
        i += 1;
    }
    Some(chars.len())
}

/// The end of the character literal at `at` (`'x'`, `'\n'`, `'"'`); `None`
/// for a lifetime.
fn char_end(chars: &[char], at: usize) -> Option<usize> {
    if chars.get(at + 1) == Some(&'\\') {
        let mut i = at + 2;
        while i < chars.len() && chars[i] != '\'' {
            i += 1;
        }
        Some((i + 1).min(chars.len()))
    } else if chars.get(at + 2) == Some(&'\'') {
        Some(at + 3)
    } else {
        None
    }
}

/// The index of the bracket that closes the one at `open` in `masked`.
fn closing(masked: &[char], open: usize) -> Option<usize> {
    let mut depth = 0_usize;
    for (i, c) in masked.iter().enumerate().skip(open) {
        match c {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

/// The text (from `original`) of each argument of the call whose `(` is at
/// `open`, split at the commas outside any bracket.
fn arguments(original: &[char], masked: &[char], open: usize) -> Option<Vec<String>> {
    let close = closing(masked, open)?;
    let (mut depth, mut start, mut args) = (0_usize, open + 1, Vec::new());
    for i in open..=close {
        match masked[i] {
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => depth -= 1,
            ',' if depth == 1 => {
                args.push(
                    original[start..i]
                        .iter()
                        .collect::<String>()
                        .trim()
                        .to_owned(),
                );
                start = i + 1;
            }
            _ => {}
        }
    }
    let last: String = original[start..close].iter().collect();
    if !last.trim().is_empty() {
        args.push(last.trim().to_owned());
    }
    Some(args)
}

/// The `(` of a call to `name` at `at` (past an optional `::<..>`).
fn call_open(masked: &[char], at: usize, name: &str) -> Option<usize> {
    let mut i = at + name.chars().count();
    if masked.get(i) == Some(&':')
        && masked.get(i + 1) == Some(&':')
        && masked.get(i + 2) == Some(&'<')
    {
        let mut depth = 0_usize;
        while i < masked.len() {
            match masked[i] {
                '<' => depth += 1,
                '>' if masked.get(i.wrapping_sub(1)) == Some(&'-') => {}
                '>' => {
                    depth -= 1;
                    if depth == 0 {
                        i += 1;
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }
    }
    (masked.get(i) == Some(&'(')).then_some(i)
}

/// Where `word` starts in `masked`, as a whole word.
fn word_at(masked: &[char], word: &str) -> Vec<usize> {
    let w: Vec<char> = word.chars().collect();
    let mut found = Vec::new();
    let mut i = 0;
    while i + w.len() <= masked.len() {
        if masked[i..i + w.len()] == w[..]
            && (i == 0 || !is_word(masked[i - 1]))
            && masked.get(i + w.len()).is_none_or(|c| !is_word(*c))
        {
            found.push(i);
        }
        i += 1;
    }
    found
}

/// What one file's reads of rows come to.
#[derive(Debug, Default, PartialEq)]
struct Reads {
    /// Each read whose name is not a string literal, and each `column as`.
    unnamed: Vec<String>,
    /// The functions that read two columns or more outside an
    /// `impl .. FromRow for ..`, with their number of reads.
    many: Vec<(String, usize)>,
    /// The functions with a typed `Row` binding outside an
    /// `impl .. FromRow for ..`, with their number.
    takers: Vec<(String, usize)>,
    /// The reads whose name is passed on, inside `NAME_PASSED_ON`.
    passed_on: usize,
    /// What the scanner could not follow (unbalanced brackets).
    broken: Vec<String>,
}

/// The impl headers that make a body "the row's type reads itself".
fn is_from_row_header(header: &str) -> bool {
    let mut rest = header.trim_start();
    let Some(after) = rest.strip_prefix("impl") else {
        return false;
    };
    rest = after.trim_start();
    if rest.starts_with('<') {
        let mut depth = 0_usize;
        let mut end = None;
        for (i, c) in rest.char_indices() {
            match c {
                '<' => depth += 1,
                '>' => {
                    depth = depth.saturating_sub(1);
                    if depth == 0 {
                        end = Some(i + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        let Some(end) = end else { return false };
        rest = rest[end..].trim_start();
    }
    let words: Vec<&str> = rest.split_whitespace().collect();
    matches!(
        words.as_slice(),
        [
            "FromRow" | "platform_db::FromRow" | "crate::platform_db::FromRow",
            "for",
            ..
        ]
    )
}

/// Whether `Row` at `at` is the type of a binding: past a path
/// (`tokio_postgres::`), `&`, `mut`, `[` and a lifetime, a single `:`.
fn typed_binding(masked: &[char], at: usize) -> bool {
    let mut i = at;
    loop {
        while i > 0 && masked[i - 1].is_whitespace() {
            i -= 1;
        }
        if i >= 2 && masked[i - 1] == ':' && masked[i - 2] == ':' {
            i -= 2;
            while i > 0 && masked[i - 1].is_whitespace() {
                i -= 1;
            }
            while i > 0 && is_word(masked[i - 1]) {
                i -= 1;
            }
            continue;
        }
        if i > 0 && matches!(masked[i - 1], '&' | '[') {
            i -= 1;
            continue;
        }
        let word_end = i;
        while i > 0 && is_word(masked[i - 1]) {
            i -= 1;
        }
        if i < word_end {
            let word: String = masked[i..word_end].iter().collect();
            if word == "mut" || (i > 0 && masked[i - 1] == '\'') {
                if i > 0 && masked[i - 1] == '\'' {
                    i -= 1;
                }
                continue;
            }
            return false;
        }
        return i > 0 && masked[i - 1] == ':' && (i < 2 || masked[i - 2] != ':');
    }
}

/// The most brackets deep, and the most characters, a function's header is
/// followed through before the scanner gives up and the test fails.
const HEADER_LIMIT: usize = 20_000;

fn reads_of(code: &str, file: &str) -> Reads {
    let original: Vec<char> = code.chars().collect();
    let masked = masked(&original);
    let mut reads = Reads::default();
    // The functions: name, and the range of the body.
    let mut fns: Vec<(String, usize, usize)> = Vec::new();
    for at in word_at(&masked, "fn") {
        let mut i = at + 2;
        while masked.get(i).is_some_and(|c| c.is_whitespace()) {
            i += 1;
        }
        let name: String = masked[i..].iter().take_while(|c| is_word(**c)).collect();
        let mut j = i + name.chars().count();
        let start = j;
        let mut round = 0_usize;
        let body = loop {
            match masked.get(j) {
                None => {
                    if round > 0 {
                        reads
                            .broken
                            .push(format!("`fn {name}`: brackets of its header never close"));
                    }
                    break None;
                }
                Some(';') if round == 0 => break None,
                Some('(' | '[') => round += 1,
                Some(')' | ']') => round = round.saturating_sub(1),
                Some('{') if round == 0 => break Some(j),
                _ => {}
            }
            j += 1;
            if j - start > HEADER_LIMIT {
                reads.broken.push(format!(
                    "`fn {name}`: no body or `;` within {HEADER_LIMIT} characters of its name"
                ));
                break None;
            }
        };
        if let Some(open) = body {
            match closing(&masked, open) {
                Some(close) => fns.push((name, open, close)),
                None => reads
                    .broken
                    .push(format!("`fn {name}`: its body's brackets never close")),
            }
        }
    }
    // The bodies of `impl .. FromRow for ..`.
    let mut readers: Vec<(usize, usize)> = Vec::new();
    for at in word_at(&masked, "impl") {
        let Some(open) = (at..masked.len()).find(|i| masked[*i] == '{') else {
            continue;
        };
        let header: String = masked[at..open].iter().collect();
        if is_from_row_header(&header) {
            match closing(&masked, open) {
                Some(close) => readers.push((open, close)),
                None => reads
                    .broken
                    .push("an `impl FromRow for` whose brackets never close".to_owned()),
            }
        }
    }
    // A simple query's row is read by position only (`SimpleQueryRow::get`
    // and `try_get`). Clippy cannot ban them for the program alone: the
    // workspace's `blackbox` harness (not this program) reads them. So the
    // program is held to name neither the type nor the message that holds one.
    let text: String = masked.iter().collect();
    for word in ["SimpleQueryRow", "SimpleQueryMessage::Row"] {
        for _ in text.matches(word) {
            reads.unnamed.push(format!(
                "`{word}`: a simple query's row is read by position"
            ));
        }
    }
    let inside_reader = |at: usize| readers.iter().any(|(o, c)| *o < at && at < *c);
    // The innermost function around a place.
    let around = |at: usize| {
        fns.iter()
            .filter(|(_, open, close)| *open < at && at < *close)
            .min_by_key(|(_, open, close)| close - open)
    };
    let mut per_fn: BTreeMap<(String, usize), (usize, bool)> = BTreeMap::new();
    for (name, is_method) in [("column", false), ("try_get", true)] {
        for at in word_at(&masked, name) {
            let before: Vec<&char> = masked[..at]
                .iter()
                .rev()
                .skip_while(|c| c.is_whitespace())
                .take(2)
                .collect();
            let dotted = before.first() == Some(&&'.');
            // `Row::try_get(&row, "n")`: the row is the first argument.
            let path = before.first() == Some(&&':') && before.get(1) == Some(&&':');
            if is_method && !(dotted || path) || !is_method && dotted {
                continue;
            }
            // `column as c`: the reader under another name.
            let after: String = masked[at + name.chars().count()..]
                .iter()
                .skip_while(|c| c.is_whitespace())
                .take_while(|c| is_word(**c))
                .collect();
            if !is_method && after == "as" {
                reads
                    .unnamed
                    .push("`column as ..`: the reader renamed".to_owned());
            }
            // `fn column(..)` is a definition, not a call.
            let defined = masked[..at]
                .iter()
                .rev()
                .skip_while(|c| c.is_whitespace())
                .take(2)
                .collect::<String>()
                == "nf";
            if defined {
                continue;
            }
            let Some(open) = call_open(&masked, at, name) else {
                continue;
            };
            let Some(args) = arguments(&original, &masked, open) else {
                reads
                    .broken
                    .push(format!("`{name}(`: its brackets never close"));
                continue;
            };
            if !is_method && args.len() < 2 {
                continue;
            }
            let named = match (is_method, path) {
                (true, false) => args.first(),
                _ => args.get(1),
            };
            let place = around(at);
            let literal = named.is_some_and(|a| a.starts_with('"'));
            let passes_on = place.is_some_and(|(f, ..)| (file, f.as_str()) == NAME_PASSED_ON);
            if passes_on && !literal {
                reads.passed_on += 1;
            } else if !literal {
                reads.unnamed.push(format!("{name}({})", args.join(", ")));
            }
            if let Some((f, open, _)) = place {
                let entry = per_fn.entry((f.clone(), *open)).or_default();
                entry.0 += 1;
                entry.1 = inside_reader(*open);
            }
        }
    }
    for ((name, _), (count, inside)) in per_fn {
        if count >= 2 && !inside {
            reads.many.push((name, count));
        }
    }
    // A typed `Row` binding outside a reader.
    let mut takers: BTreeMap<String, usize> = BTreeMap::new();
    for at in word_at(&masked, "Row") {
        if inside_reader(at) || !typed_binding(&masked, at) {
            continue;
        }
        let name = around_header(&fns, &masked, at);
        *takers.entry(name).or_default() += 1;
    }
    reads.takers = takers.into_iter().collect();
    reads
}

/// The name of the function whose header or body holds `at`: the innermost
/// body, else the nearest `fn` word before it (a header, or a trait's
/// method with no body).
fn around_header(fns: &[(String, usize, usize)], masked: &[char], at: usize) -> String {
    if let Some((name, ..)) = fns
        .iter()
        .filter(|(_, open, close)| *open < at && at < *close)
        .min_by_key(|(_, open, close)| close - open)
    {
        return name.clone();
    }
    let Some(found) = word_at(&masked[..at], "fn").last().copied() else {
        return "<outside a function>".to_owned();
    };
    let mut i = found + 2;
    while masked.get(i).is_some_and(|c| c.is_whitespace()) {
        i += 1;
    }
    masked[i..].iter().take_while(|c| is_word(**c)).collect()
}
#[test]
fn the_reader_reads_what_it_should() {
    let code = r#"
fn a(row: &Row) {
    let x: i64 = column(&row, 0)?;
    let y: i64 = column(row, at + 1)?;
    let z: &str = column::<&str>(row, "name")?;
    let w = row.try_get(3).map_err(bad)?;
    let v = row.try_get::<_, Option<String>>(index)?;
    let u: String = row.try_get("name")?;
    let t = row.try_get::<_, i64>("n")?;
    let s = which.column();
    let l = row.try_get(which.column())?;
    let k = row.try_get(name)?;
    let n = cmd.try_get_matches_from(["vibe"]);
    let q = '"';
    let m = column(row, which(1, "two"))?;
    let o = Row::try_get(&row, 0)?;
    let p: i64 = tokio_postgres::Row::try_get::<_, i64>(&row, "n")?;
}
fn one() -> i64 { let row = query_one().await?; column(&row, "n").unwrap() }
fn two() -> (i64, i64) {
    let sql = "SELECT { a, b }";
    let row = query_one().await?;
    (column(&row, "a").unwrap(), column(&row, "b").unwrap())
}
impl FromRow for Thing {
    type Error = DbError;
    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self { a: column(row, "a")?, b: column(row, "b")? })
    }
}
impl<T: Sized> platform_db::FromRow for Wrapped<T> {
    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self(column(row, "a")?, column(row, "b")?))
    }
}
impl crate::platform_db::FromRow for Third {
    fn from_row(row: &Row) -> Result<Self, DbError> { Ok(Self(column(row, "a")?)) }
}
impl NotFromRow for Fourth {
    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self(column(row, "a")?, column(row, "b")?))
    }
}
fn outer() -> i64 {
    fn inner() -> i64 { let r = q(); column(&r, "x").unwrap() }
    let r = q();
    column(&r, "y").unwrap() + inner()
}
fn takes(row: &Row) -> i64 { column(row, "n").unwrap() }
fn takes_mut(row: &mut tokio_postgres::Row, rows: &[Row]) {}
fn closure() { let f = |row: &Row| column(row, "n"); let r: Row = q(); }
fn returns() -> Result<Row, E> { let r = query_one().await?; Ok(r) }
fn no_body(row: &Row);
use platform_db::{column as c, FromRow};
fn simple(m: SimpleQueryMessage) { if let SimpleQueryMessage::Row(r) = m { r.get(0); } }
"#;
    let reads = reads_of(code, "x.rs");
    assert_eq!(
        reads.unnamed,
        vec![
            "`SimpleQueryMessage::Row`: a simple query's row is read by position".to_owned(),
            "column(&row, 0)".to_owned(),
            "column(row, at + 1)".to_owned(),
            "column(row, which(1, \"two\"))".to_owned(),
            "`column as ..`: the reader renamed".to_owned(),
            "try_get(3)".to_owned(),
            "try_get(index)".to_owned(),
            "try_get(which.column())".to_owned(),
            "try_get(name)".to_owned(),
            "try_get(&row, 0)".to_owned(),
        ]
    );
    assert_eq!(
        reads.many,
        vec![
            ("a".to_owned(), 12),
            ("from_row".to_owned(), 2),
            ("two".to_owned(), 2)
        ]
    );
    assert_eq!(
        reads.takers,
        vec![
            ("a".to_owned(), 1),
            ("closure".to_owned(), 2),
            ("from_row".to_owned(), 1),
            ("no_body".to_owned(), 1),
            ("takes".to_owned(), 1),
            ("takes_mut".to_owned(), 2),
        ]
    );
    assert!(reads.broken.is_empty(), "{:?}", reads.broken);
}

#[test]
fn the_trait_is_matched_by_its_path_and_no_looser() {
    for header in [
        "impl FromRow for A ",
        "impl platform_db::FromRow for A ",
        "impl crate::platform_db::FromRow for A ",
        "impl<T: X<Y>> FromRow for A<T> ",
    ] {
        assert!(is_from_row_header(header), "{header}");
    }
    for header in [
        "impl NotFromRow for A ",
        "impl FromRowish for A ",
        "impl other::FromRow for A ",
        "impl Foo for FromRow ",
        "impl FromRow ",
        "impl<'a> FromSql<'a> for A ",
    ] {
        assert!(!is_from_row_header(header), "{header}");
    }
}

#[test]
fn a_header_whose_brackets_never_close_ends_the_scan_and_is_said() {
    let reads = reads_of("fn broken(row: &Row { column(row, \"a\") }", "x.rs");
    assert!(!reads.broken.is_empty());
    let reads = reads_of("fn body() { let a = column(row, \"a\"", "x.rs");
    assert!(!reads.broken.is_empty());
}

#[test]
fn every_row_is_read_by_name_into_a_type() {
    let mut problems = Vec::new();
    let mut many: Vec<(String, String, usize)> = Vec::new();
    let mut takers: Vec<(String, String, usize)> = Vec::new();
    let mut passed_on = 0;
    for (file, code) in sources() {
        let reads = reads_of(&code, &file);
        for broken in reads.broken {
            problems.push(format!("{file}: the scanner could not follow {broken}"));
        }
        for read in reads.unnamed {
            problems.push(format!(
                "{file}: {read} names its column by a position or a variable"
            ));
        }
        if file == NAME_PASSED_ON.0 {
            passed_on = reads.passed_on;
        }
        for (function, count) in reads.many {
            many.push((file.clone(), function, count));
        }
        for (function, count) in reads.takers {
            takers.push((file.clone(), function, count));
        }
    }
    for (list, allowed, what) in [
        (
            &many,
            MANY_READS_ALLOWED.as_slice(),
            "reads that many columns outside an `impl FromRow for`",
        ),
        (
            &takers,
            ROW_TAKERS_ALLOWED.as_slice(),
            "holds a typed `Row` outside an `impl FromRow for`",
        ),
    ] {
        for (file, function, count) in list {
            let may = allowed
                .iter()
                .find(|(f, g, _)| f == file && g == function)
                .map(|(.., n)| *n);
            if may != Some(*count) {
                problems.push(format!(
                    "{file}: `{function}` {what} ({count} times; the list allows {may:?})"
                ));
            }
        }
        for (file, function, n) in allowed {
            if !list.iter().any(|(f, g, _)| f == file && g == function) {
                problems.push(format!(
                    "{file}: `{function}` ({n}) no longer {what}: take it off the list (it only shrinks)"
                ));
            }
        }
    }
    if passed_on == 0 {
        problems.push(format!(
            "{}: `{}` no longer passes a name on: NAME_PASSED_ON is stale",
            NAME_PASSED_ON.0, NAME_PASSED_ON.1
        ));
    }
    assert!(
        problems.is_empty(),
        "a row is read by the names of its columns, into a type that implements \
         `platform_db::FromRow` (AGENTS.md, rule 16):\n{}",
        problems.join("\n")
    );
}
