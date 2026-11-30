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
//!   makes it. A single read (a count, a `RETURNING id`) stays where it is.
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
/// by file and function, each with its number of reads. The list only
/// shrinks.
const MANY_READS_ALLOWED: [(&str, &str); 0] = [];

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
    /// Each read whose name is not a string literal.
    unnamed: Vec<String>,
    /// The functions that read two columns or more outside an
    /// `impl .. FromRow for ..`, with their number of reads.
    many: Vec<(String, usize)>,
}

fn reads_of(code: &str, file: &str) -> Reads {
    let original: Vec<char> = code.chars().collect();
    let masked = masked(&original);
    // The functions: name, and the range of the body.
    let mut fns: Vec<(String, usize, usize)> = Vec::new();
    for at in word_at(&masked, "fn") {
        let mut i = at + 2;
        while masked.get(i).is_some_and(|c| c.is_whitespace()) {
            i += 1;
        }
        let name: String = masked[i..].iter().take_while(|c| is_word(**c)).collect();
        let mut j = i + name.chars().count();
        let mut round = 0_usize;
        let body = loop {
            match masked.get(j) {
                None | Some(';') if round == 0 => break None,
                Some('(' | '[') => round += 1,
                Some(')' | ']') => round = round.saturating_sub(1),
                Some('{') if round == 0 => break Some(j),
                _ => {}
            }
            j += 1;
        };
        if let Some(open) = body
            && let Some(close) = closing(&masked, open)
        {
            fns.push((name, open, close));
        }
    }
    // The bodies of `impl .. FromRow for ..`.
    let mut readers: Vec<(usize, usize)> = Vec::new();
    for at in word_at(&masked, "impl") {
        let Some(open) = (at..masked.len()).find(|i| masked[*i] == '{') else {
            continue;
        };
        let header: String = masked[at..open].iter().collect();
        if header.contains("FromRow for")
            && let Some(close) = closing(&masked, open)
        {
            readers.push((open, close));
        }
    }
    let mut reads = Reads::default();
    let mut per_fn: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for (name, is_method) in [("column", false), ("try_get", true)] {
        for at in word_at(&masked, name) {
            let before = masked[..at].iter().rev().find(|c| !c.is_whitespace());
            let dotted = before == Some(&'.');
            if dotted != is_method {
                continue;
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
                continue;
            };
            if !is_method && args.len() < 2 {
                continue;
            }
            let named = if is_method { args.first() } else { args.get(1) };
            // The innermost function around the call.
            let around = fns
                .iter()
                .filter(|(_, open, close)| *open < at && at < *close)
                .min_by_key(|(_, open, close)| close - open);
            let literal = named.is_some_and(|a| a.starts_with('"'));
            let passes_on = around.is_some_and(|(f, ..)| (file, f.as_str()) == NAME_PASSED_ON);
            if !literal && !passes_on {
                reads.unnamed.push(format!("{name}({})", args.join(", ")));
            }
            if let Some((f, open, _)) = around {
                let key = format!("{f}@{open}");
                per_fn.entry(key).or_default().0 += 1;
                let inside_reader = readers.iter().any(|(o, c)| *o < *open && *open < *c);
                per_fn.entry(format!("{f}@{open}")).or_default().1 = usize::from(inside_reader);
            }
        }
    }
    for (key, (count, inside)) in per_fn {
        if count >= 2 && inside == 0 {
            let name = key.split('@').next().unwrap_or_default().to_owned();
            reads.many.push((name, count));
        }
    }
    reads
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
}
fn one(row: &Row) -> i64 { column(row, "n").unwrap() }
fn two(row: &Row) -> (i64, i64) {
    let sql = "SELECT { a, b }";
    (column(row, "a").unwrap(), column(row, "b").unwrap())
}
impl FromRow for Thing {
    type Error = DbError;
    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self { a: column(row, "a")?, b: column(row, "b")? })
    }
}
fn outer(row: &Row) -> i64 {
    fn inner(row: &Row) -> i64 { column(row, "x").unwrap() }
    column(row, "y").unwrap() + inner(row)
}
"#;
    let reads = reads_of(code, "x.rs");
    assert_eq!(
        reads.unnamed,
        vec![
            "column(&row, 0)".to_owned(),
            "column(row, at + 1)".to_owned(),
            "column(row, which(1, \"two\"))".to_owned(),
            "try_get(3)".to_owned(),
            "try_get(index)".to_owned(),
            "try_get(which.column())".to_owned(),
            "try_get(name)".to_owned(),
        ]
    );
    assert_eq!(
        reads.many,
        vec![("a".to_owned(), 10), ("two".to_owned(), 2)]
    );
}

#[test]
fn every_row_is_read_by_name_into_a_type() {
    let allowed: Vec<(&str, &str)> = MANY_READS_ALLOWED.to_vec();
    let mut problems = Vec::new();
    let mut seen: Vec<(String, String)> = Vec::new();
    for (file, code) in sources() {
        let reads = reads_of(&code, &file);
        for read in reads.unnamed {
            problems.push(format!(
                "{file}: {read} names its column by a position or a variable"
            ));
        }
        for (function, count) in reads.many {
            seen.push((file.clone(), function.clone()));
            if !allowed.contains(&(file.as_str(), function.as_str())) {
                problems.push(format!(
                    "{file}: `{function}` reads {count} columns outside an `impl FromRow for`"
                ));
            }
        }
    }
    assert!(
        problems.is_empty(),
        "a row is read by the names of its columns, into a type that implements \
         `platform_db::FromRow` (AGENTS.md, rule 16):\n{}",
        problems.join("\n")
    );
    for (file, function) in allowed {
        assert!(
            seen.iter().any(|(f, g)| f == file && g == function),
            "{file}: `{function}` no longer reads many columns: take it off \
             MANY_READS_ALLOWED (the list only shrinks)."
        );
    }
}
