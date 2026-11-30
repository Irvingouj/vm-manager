//! A point in time and a length of time are types (AGENTS.md, the rule on
//! time): this reads the program's Rust as a tree (`syn`, `cfg(test)` skipped
//! by its attribute) and fails on
//!
//! - a struct field (a tuple struct's by the struct's name), enum variant
//!   member or function parameter whose name says time (its last word is
//!   `at`, `time`, `when`, `expires`, `expiry`, `created`, `deadline`, `ttl`,
//!   `lifetime`, `age`, `ms`, `us`, `micros`, `millis`, `secs`, `seconds`,
//!   `duration`, `since`, `until`, `modified`, `timestamp`, `timeout`,
//!   `started`, `ended`, `renewed`, `iat`, `exp`, `nbf`, `epoch`, `stamp`,
//!   `before`, `after`, `valid`) and whose type is `i64`, `u64`, `u32`, `i32`,
//!   `i128`, `usize`, `u16`, `f64`, `String`, `str`, `Arc<str>` or
//!   `Cow<str>`, through `Option`, `Vec`, references and `type` aliases. The
//!   noisy words (`before`, `after`, `epoch`, `valid`, `stamp`, `exp`: a
//!   cursor, a generation, a flag) count for a number only, except in
//!   `not_before` and `not_after`;
//! - `SystemTime::now` or `UNIX_EPOCH` outside `clock.rs`;
//! - time made or read in SQL text (a string, a `concat!` of strings, a
//!   `.sql` file) outside `calendar.rs`: `to_char(`, `to_timestamp(`,
//!   `extract(` (any spacing or case), `date_part('epoch'`, a cast of text
//!   to a time (`::text::timestamptz`, `::text::interval`, ...) and
//!   `now()::text`;
//! - `+ $n` or `- $n` with no cast in a statement that is about time (the
//!   Interval bound to `now() - $1` must be written `$1::interval`);
//! - arithmetic with `86_400`, `3_600` or `1_000_000` in a function that has a
//!   time-named binding, outside `clock.rs` and `calendar.rs`.
//!
//! The exceptions that remain are named below with their number and a
//! reason, and the number must be exact: one that is removed makes the test
//! fail until the number is lowered, so the lists only shrink.
//!
//! Files only: nothing is built.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice,
    clippy::collapsible_if,
    reason = "test code: a failed expectation is a failing test"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use syn::visit::{self, Visit};
use syn::{
    Attribute, FnArg, ImplItem, Item, Meta, Signature, Token, TraitItem, Type,
    punctuated::Punctuated,
};

mod support;
use support::{root, rust_files};

#[derive(Debug, Default, PartialEq)]
struct Hits {
    /// `Owner.field` or `fn(param)`: a time-named member typed as a number or text.
    named: Vec<String>,
    /// `SystemTime::now`, `UNIX_EPOCH`.
    system_clock: Vec<String>,
    /// A string with `to_char(`, `to_timestamp(`, `extract(epoch`.
    sql: Vec<String>,
    /// `fn`: a unit constant in arithmetic beside a time-named binding.
    arithmetic: Vec<String>,
    /// A string with `+ $n` or `- $n` and no cast on the `$n`: a value that
    /// is added to or taken from a time must name its type.
    uncast: Vec<String>,
}

fn is_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if attr
            .path()
            .segments
            .last()
            .is_some_and(|s| s.ident == "test")
        {
            return true;
        }
        attr.path().is_ident("cfg") && attr.parse_args::<Meta>().is_ok_and(|meta| test_only(&meta))
    })
}

fn test_only(meta: &Meta) -> bool {
    match meta {
        Meta::Path(p) => p.is_ident("test"),
        Meta::List(l) if l.path.is_ident("all") => l
            .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            .is_ok_and(|inner| inner.iter().any(test_only)),
        _ => false,
    }
}

const WORDS: &[&str] = &[
    "at",
    "time",
    "when",
    "expires",
    "expiry",
    "created",
    "deadline",
    "ttl",
    "lifetime",
    "age",
    "ms",
    "us",
    "micros",
    "millis",
    "secs",
    "seconds",
    "duration",
    "since",
    "until",
    "modified",
    "timestamp",
    "timeout",
    "started",
    "ended",
    "renewed",
    "iat",
    "exp",
    "nbf",
    "epoch",
    "stamp",
    "before",
    "after",
    "valid",
];

/// Whether a name says time: its last word is one of `WORDS`.
fn says_time(name: &str) -> bool {
    name.rsplit('_')
        .next()
        .is_some_and(|last| WORDS.contains(&last))
}

/// `ExpiresAt` as `expires_at`.
fn snake(name: &str) -> String {
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

/// Whether a constant's name says a length of time (not a point, and not an
/// OID that is called `TIME`): its last word is a unit or a bound.
fn says_length(name: &str) -> bool {
    name.rsplit('_').next().is_some_and(|last| {
        [
            "ms", "us", "micros", "millis", "secs", "seconds", "lifetime", "ttl", "age",
            "duration", "deadline", "expiry",
        ]
        .contains(&last)
    })
}

/// The names `type X = i64;` (and of another such name) gives to a number or
/// text: a number by another name is a number.
type Aliases = BTreeSet<String>;

const NUMBERS: &[&str] = &["i64", "u64", "u32", "i32", "i128", "usize", "u16", "f64"];
const PLAIN: &[&str] = &[
    "i64", "u64", "u32", "i32", "i128", "usize", "u16", "f64", "String", "str",
];

/// Words that are noisy as text: a cursor (`after`, `before`), a generation
/// (`epoch`), a flag (`valid`). They say time only when the member is a
/// number, so a text of that name is not read.
const WEAK: &[&str] = &["before", "after", "epoch", "valid", "stamp", "exp"];

/// The type of a member is read as plain text or a number by the word its
/// name ends in.
fn plain_for(name: &str, ty: &Type, aliases: &Aliases) -> bool {
    // `not_before` and `not_after` are the two ends of a validity: time.
    let weak = name.rsplit('_').next().is_some_and(|w| WEAK.contains(&w))
        && !name.ends_with("not_before")
        && !name.ends_with("not_after");
    is_plain(ty, aliases, if weak { NUMBERS } else { PLAIN })
}

fn is_plain(ty: &Type, aliases: &Aliases, set: &[&str]) -> bool {
    match ty {
        Type::Path(p) if p.qself.is_none() => {
            if let Some(i) = p.path.get_ident() {
                let name = i.to_string();
                return set.contains(&name.as_str()) || aliases.contains(&name);
            }
            // Option<T>, Vec<T>, Box<T>: through to T.
            if let Some(last) = p.path.segments.last() {
                if matches!(
                    last.ident.to_string().as_str(),
                    "Option" | "Vec" | "Box" | "Arc" | "Cow"
                ) {
                    if let syn::PathArguments::AngleBracketed(a) = &last.arguments {
                        return a.args.iter().any(|arg| {
                            matches!(arg, syn::GenericArgument::Type(t) if is_plain(t, aliases, set))
                        });
                    }
                }
            }
            false
        }
        Type::Reference(r) => is_plain(&r.elem, aliases, set),
        Type::Paren(p) => is_plain(&p.elem, aliases, set),
        Type::Group(g) => is_plain(&g.elem, aliases, set),
        Type::Slice(s) => is_plain(&s.elem, aliases, set),
        _ => false,
    }
}

fn alias_names(file: &syn::File, known: &mut Aliases) {
    struct Find<'a>(&'a mut Aliases);
    impl<'ast> Visit<'ast> for Find<'_> {
        fn visit_item_type(&mut self, t: &'ast syn::ItemType) {
            if is_plain(&t.ty, self.0, PLAIN) {
                self.0.insert(t.ident.to_string());
            }
        }
    }
    Find(known).visit_file(file);
}

/// A statement that is about time: it names the clock, a timestamp, an
/// interval or a column of `_at` or `expir…`.
fn says_time_in_sql(compact: &str) -> bool {
    ["now()", "timestamp", "interval", "_at", "expir"]
        .iter()
        .any(|w| compact.contains(w))
}

/// How many `+$n` or `-$n` of a statement (its whitespace removed) have no
/// `::` after the number. Postgres reads `now() - $1` with an untyped `$1`
/// as a time taken from a time, and a length of time bound there fails at
/// run time: the type is named (`$1::interval`).
fn uncast(compact: &str) -> usize {
    let bytes = compact.as_bytes();
    let mut found = 0;
    for (i, pair) in bytes.windows(2).enumerate() {
        if matches!(pair, [b'+' | b'-', b'$']) {
            let digits = bytes[i + 2..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count();
            if digits > 0 && !compact[i + 2 + digits..].starts_with("::") {
                found += 1;
            }
        }
    }
    found
}

/// The first words of a statement, to name it in a failure.
fn shorten(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(70)
        .collect()
}

const SQL_WORDS: &[&str] = &[
    "to_char(",
    "to_timestamp(",
    "extract(",
    "date_part('epoch'",
    "::text::timestamptz",
    "::text::timestamp",
    "::text::interval",
    "::text::date",
    "now()::text",
    "clock_timestamp()::text",
    "current_timestamp::text",
];

/// Every string literal in a token stream, joined without a separator.
fn literals(tokens: proc_macro2::TokenStream, out: &mut String) {
    for tree in tokens {
        match tree {
            proc_macro2::TokenTree::Group(g) => literals(g.stream(), out),
            proc_macro2::TokenTree::Literal(l) => {
                if let Ok(lit) = syn::parse_str::<syn::LitStr>(&l.to_string()) {
                    out.push_str(&lit.value());
                }
            }
            _ => {}
        }
    }
}

struct Scan<'a> {
    hits: Hits,
    aliases: &'a Aliases,
    /// The file is `clock.rs` or `calendar.rs`: the home of the readings.
    home: bool,
    /// The file is `calendar.rs`: the one home of time in SQL text.
    sql_home: bool,
}

/// The text of every string literal, and every integer literal, in a function.
#[derive(Default)]
struct Body {
    time_binding: bool,
    unit: bool,
}

impl<'ast> Visit<'ast> for Body {
    fn visit_pat_ident(&mut self, p: &'ast syn::PatIdent) {
        if says_time(&p.ident.to_string()) {
            self.time_binding = true;
        }
    }
    fn visit_expr_binary(&mut self, b: &'ast syn::ExprBinary) {
        use syn::BinOp::{Div, DivAssign, Mul, MulAssign, Rem, RemAssign};
        if matches!(
            b.op,
            Div(_) | Mul(_) | Rem(_) | DivAssign(_) | MulAssign(_) | RemAssign(_)
        ) {
            for side in [&*b.left, &*b.right] {
                if let syn::Expr::Lit(l) = side {
                    if let syn::Lit::Int(i) = &l.lit {
                        if matches!(
                            i.base10_digits(),
                            "86400" | "3600" | "1000000" | "86_400" | "3_600" | "1_000_000"
                        ) {
                            self.unit = true;
                        }
                    }
                }
            }
        }
        visit::visit_expr_binary(self, b);
    }
    fn visit_lit_int(&mut self, _: &'ast syn::LitInt) {}
}

impl Scan<'_> {
    /// Time made in SQL text: what `to_char`, `to_timestamp`, `extract`,
    /// `date_part('epoch'` or a cast through text writes, or reads, by hand.
    /// The text is read with its whitespace and case removed, so `EXTRACT (`
    /// is `extract(`; the strings of a macro are joined, so `to_char` split
    /// across `concat!` pieces is read whole.
    fn sql_words(&mut self, texts: &[String]) {
        for text in texts {
            let compact: String = text
                .to_lowercase()
                .replace("pg_catalog.", "")
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            let found = if says_time_in_sql(&compact) {
                uncast(&compact)
            } else {
                0
            };
            if found > 0 && texts.last() == Some(text) {
                self.hits
                    .uncast
                    .push(format!("{found} in `{}`", shorten(text)));
            }
        }
        if self.sql_home {
            return;
        }
        let mut seen = BTreeSet::new();
        for text in texts {
            let text: String = text
                .to_lowercase()
                .replace("pg_catalog.", "")
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            for word in SQL_WORDS {
                if text.contains(word) {
                    seen.insert(*word);
                }
            }
        }
        for word in seen {
            self.hits.sql.push(word.to_owned());
        }
    }

    fn member(&mut self, owner: &str, name: &str, ty: &Type) {
        if !self.home && says_time(name) && plain_for(name, ty, self.aliases) {
            self.hits.named.push(format!("{owner}.{name}"));
        }
    }

    fn members(&mut self, owner: &str, fields: &syn::Fields, tuple: bool) {
        for field in fields {
            if let Some(name) = &field.ident {
                self.member(owner, &name.to_string(), &field.ty);
            } else if tuple {
                // A tuple struct: its own name is the field's.
                let own = owner.rsplit("::").next().unwrap_or(owner);
                self.member(owner, &snake(own), &field.ty);
            }
        }
    }

    fn signature(&mut self, sig: &Signature, body: Option<&syn::Block>) {
        let name = sig.ident.to_string();
        for input in &sig.inputs {
            if let FnArg::Typed(t) = input {
                if let syn::Pat::Ident(i) = &*t.pat {
                    let param = i.ident.to_string();
                    // A bare `at` is a place (`at: &str` in a page's words), not a
                    // time: a field `at` is read, a parameter `at` is not.
                    if !self.home
                        && param != "at"
                        && says_time(&param)
                        && plain_for(&param, &t.ty, self.aliases)
                    {
                        self.hits.named.push(format!("{name}({param})"));
                    }
                }
            }
        }
        if let Some(block) = body {
            if !self.home {
                let mut body = Body::default();
                for input in &sig.inputs {
                    if let FnArg::Typed(t) = input {
                        body.visit_pat(&t.pat);
                    }
                }
                body.visit_block(block);
                if body.time_binding && body.unit {
                    self.hits.arithmetic.push(name);
                }
            }
        }
    }
}

impl<'ast> Visit<'ast> for Scan<'_> {
    fn visit_item(&mut self, item: &'ast Item) {
        let attrs: &[Attribute] = match item {
            Item::Const(i) => &i.attrs,
            Item::Enum(i) => &i.attrs,
            Item::Fn(i) => &i.attrs,
            Item::Impl(i) => &i.attrs,
            Item::Mod(i) => &i.attrs,
            Item::Static(i) => &i.attrs,
            Item::Struct(i) => &i.attrs,
            Item::Trait(i) => &i.attrs,
            Item::Use(i) => &i.attrs,
            _ => &[],
        };
        if is_test(attrs) {
            return;
        }
        match item {
            Item::Struct(s) => self.members(&s.ident.to_string(), &s.fields, true),
            Item::Enum(e) => {
                for v in &e.variants {
                    self.members(&format!("{}::{}", e.ident, v.ident), &v.fields, false);
                }
            }
            Item::Const(c)
                if !self.home
                    && says_length(&c.ident.to_string().to_lowercase())
                    && plain_for(&c.ident.to_string().to_lowercase(), &c.ty, self.aliases) =>
            {
                self.hits.named.push(format!("const {}", c.ident));
            }
            _ => {}
        }
        visit::visit_item(self, item);
    }
    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        self.signature(&f.sig, Some(&f.block));
        visit::visit_item_fn(self, f);
    }
    fn visit_impl_item(&mut self, item: &'ast ImplItem) {
        if let ImplItem::Fn(f) = item {
            if is_test(&f.attrs) {
                return;
            }
            self.signature(&f.sig, Some(&f.block));
        }
        visit::visit_impl_item(self, item);
    }
    fn visit_trait_item(&mut self, item: &'ast TraitItem) {
        if let TraitItem::Fn(f) = item {
            if is_test(&f.attrs) {
                return;
            }
            self.signature(&f.sig, f.default.as_ref());
        }
        visit::visit_trait_item(self, item);
    }
    fn visit_path(&mut self, p: &'ast syn::Path) {
        if !self.home {
            let last = p.segments.last().map(|s| s.ident.to_string());
            let before = p.segments.iter().rev().nth(1).map(|s| s.ident.to_string());
            if last.as_deref() == Some("UNIX_EPOCH")
                || (last.as_deref() == Some("now") && before.as_deref() == Some("SystemTime"))
            {
                self.hits.system_clock.push(last.unwrap_or_default());
            }
        }
        visit::visit_path(self, p);
    }
    fn visit_use_name(&mut self, u: &'ast syn::UseName) {
        if !self.home && u.ident == "UNIX_EPOCH" {
            self.hits.system_clock.push("UNIX_EPOCH".to_owned());
        }
    }
    /// A doc comment is text for a person, not a statement.
    fn visit_attribute(&mut self, a: &'ast Attribute) {
        if !a.path().is_ident("doc") {
            visit::visit_attribute(self, a);
        }
    }
    fn visit_lit_str(&mut self, s: &'ast syn::LitStr) {
        self.sql_words(&[s.value()]);
    }
    /// The strings inside a macro (`concat!`, `sql!`, a `macro_rules!` body)
    /// are not parsed by `syn`: its tokens are read as text.
    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        let mut joined = String::new();
        literals(m.tokens.clone(), &mut joined);
        self.sql_words(&[m.tokens.to_string(), joined]);
        visit::visit_macro(self, m);
    }
}

fn hits_of(source: &str, aliases: &Aliases, file: &str) -> Hits {
    let parsed = syn::parse_file(source).expect("a file of the program parses");
    let mut scan = Scan {
        hits: Hits::default(),
        aliases,
        home: file.ends_with("/clock.rs") || file.ends_with("/calendar.rs"),
        sql_home: file.ends_with("/calendar.rs"),
    };
    scan.visit_file(&parsed);
    scan.hits
}

fn aliases_of(sources: &[&str]) -> Aliases {
    let files: Vec<syn::File> = sources
        .iter()
        .map(|s| syn::parse_file(s).expect("a file of the program parses"))
        .collect();
    let mut known = Aliases::new();
    for _ in 0..4 {
        for file in &files {
            alias_names(file, &mut known);
        }
    }
    known
}

fn is_test_module(shown: &str) -> bool {
    let Some(stem) = shown
        .rsplit('/')
        .next()
        .and_then(|f| f.strip_suffix("_tests.rs"))
    else {
        return false;
    };
    let folder = &shown[..shown.rfind('/').unwrap()];
    let parent = fs::read_to_string(root().join(folder).join("mod.rs")).unwrap();
    let declared = format!("mod {stem}_tests;");
    let lines: Vec<&str> = parent.lines().collect();
    lines.iter().enumerate().any(|(i, l)| {
        l.trim_end().ends_with(&declared) && i > 0 && lines[i - 1].trim() == "#[cfg(test)]"
    })
}

fn sql_files_in(folder: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sql_files_in(&path, out);
        } else if path.extension().is_some_and(|e| e == "sql") {
            out.push(path);
        }
    }
}

fn all() -> BTreeMap<String, Hits> {
    let mut files = Vec::new();
    for folder in ["crates/vibe/src", "crates/authz/src"] {
        rust_files(&root().join(folder), &mut files);
    }
    files.sort();
    let mut texts = Vec::new();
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
        texts.push((shown, fs::read_to_string(&file).unwrap()));
    }
    let mut sql_files = Vec::new();
    sql_files_in(&root().join("crates/vibe/src"), &mut sql_files);
    sql_files.sort();
    let aliases = aliases_of(&texts.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>());
    let mut out = BTreeMap::new();
    for (shown, text) in &texts {
        out.insert(shown.clone(), hits_of(text, &aliases, shown));
    }
    // The `.sql` files the program carries are read as SQL text too.
    for file in sql_files {
        let shown = file
            .strip_prefix(root())
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/");
        let mut scan = Scan {
            hits: Hits::default(),
            aliases: &aliases,
            home: false,
            sql_home: false,
        };
        scan.sql_words(&[fs::read_to_string(&file).unwrap()]);
        out.insert(shown, scan.hits);
    }
    assert!(out.len() > 80, "the source was not found: {}", out.len());
    out
}

fn hold(what: &str, found: &BTreeMap<String, Vec<String>>, allowed: &[(&str, usize, &str)]) {
    let mut wrong = Vec::new();
    for (file, names) in found {
        let may = allowed
            .iter()
            .find(|(f, _, _)| f == file)
            .map_or(0, |(_, n, _)| *n);
        if names.len() > may {
            wrong.push(format!(
                "{file} has {} of {what}, {may} allowed: {}. A point in time is a \
                 `Timestamp`, a length of time a `Duration`.",
                names.len(),
                names.join(", ")
            ));
        }
    }
    for (file, may, _) in allowed {
        let has = found.get(*file).map_or(0, Vec::len);
        if has < *may {
            wrong.push(format!(
                "{file} now has {has} of {what}, and this test allows {may}: lower the number \
                 (the list only shrinks)."
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn pick<F: Fn(&Hits) -> &Vec<String>>(pick: F) -> BTreeMap<String, Vec<String>> {
    let listing = std::env::var_os("VIBE_TIME_LIST").is_some();
    all()
        .into_iter()
        .filter(|(_, h)| !pick(h).is_empty())
        .map(|(f, h)| {
            let v = pick(&h).clone();
            if listing {
                println!("HIT {f}: {}", v.join(", "));
            }
            (f, v)
        })
        .collect()
}

/// Rows: a file, how many, and why. Each row is one thing left, and is
/// removed (the number lowered) with the thing it waits for.
const AFTER_100: &str = "called by or part of a file after #100 (the work on a process per Application owns it: main.rs, boundary.rs, runner/, engine/): the integer crosses that boundary (a clap argument in seconds, a limit in milliseconds); convert with it";

const CURSOR: &str = "`before` is an Operation log entry's number (a cursor: the page that ends before it), not a time";
const COUNT: &str = "`dropped_before` counts the entries dropped before one that was written (a number of entries), not a time";
const GENERATION: &str = "`epoch` is a generation counter of the forgetting memory (it orders reads against forgets), not a time";

const NAMED: &[(&str, usize, &str)] = &[
    (
        "crates/vibe/src/api/queries.rs",
        3,
        "`OperationLogQuery.since` and `until`: the query string the API reads, text by the contract (blackbox/CONTRACT.md, the Operation log's filters); `LogQuery::of_filters` reads each into a `Timestamp` and refuses what is not RFC 3339 with the filter's own reason. `LogQuery.before`: the entry number of a page's end, not a time",
    ),
    ("crates/vibe/src/app_logs.rs", 3, COUNT),
    ("crates/vibe/src/boundary.rs", 4, AFTER_100),
    (
        "crates/vibe/src/dashboard/admin.rs",
        2,
        "`LogParams.since` and `until`: the Operation log page's form as the browser sends it (text, a `datetime-local` field's or RFC 3339); `asked` turns each into the API's text and `LogQuery` into a `Timestamp`",
    ),
    (
        "crates/vibe/src/dashboard/admin_pages.rs",
        3,
        "`Typed.since` and `until`: the text of the form's two time fields as the person typed it, written back into the form (a time that cannot be read is not a `Timestamp`); `log_address(before)`: an entry number, not a time",
    ),
    (
        "crates/vibe/src/log.rs",
        3,
        "the log line's `time_ms` is an integer by the contract (`Line.time_ms`, `assemble`'s argument, and the `time_ms` field of the `tracing` event the layer reads, `Taken.time_ms`); every producer holds a `Duration` and `millis` converts once",
    ),
    ("crates/vibe/src/main.rs", 3, AFTER_100),
    (
        "crates/vibe/src/oplog.rs",
        2,
        "`LoggedEntry.duration_ms`: the API's member, an integer of milliseconds by the contract; the writers hold a `Duration` (`Ending.duration`) and `millis_of` converts once. `Filter.before`: an entry number, not a time",
    ),
    ("crates/vibe/src/own_db/history.rs", 1, CURSOR),
    ("crates/vibe/src/registry/types.rs", 1, GENERATION),
    ("crates/vibe/src/resources/resource.rs", 2, GENERATION),
    ("crates/vibe/src/runner/host.rs", 2, AFTER_100),
    ("crates/vibe/src/runner/mod.rs", 1, AFTER_100),
    (
        "crates/vibe/src/tool/admin.rs",
        4,
        "`Connected.connected_at`: the tool reads `GET /v1/oidc` member by member, leniently, as text to show a person (`lenient`: a member of another type is shown as it is, never an error); the platform writes it as a `Timestamp`. `OperationLogArgs.since` and `until`: text by the command line's contract, validated by `Timestamp::parse_asked` and sent unchanged, so that the query string on the wire is what was typed; `OperationLogArgs.before`: an entry number, not a time",
    ),
    ("crates/vibe/src/tool/logs.rs", 1, COUNT),
];
const UNCAST: &[(&str, usize, &str)] = &[];
const SYSTEM_CLOCK: &[(&str, usize, &str)] = &[];
const SQL: &[(&str, usize, &str)] = &[
    (
        "crates/vibe/src/own_db_schema.sql",
        1,
        "`EXTRACT(epoch FROM transaction_timestamp())` in the history trigger of an Application's own database: the Change history key is the commit's microseconds since the epoch as text (`<n>` after `/`), which the stored rows already have; the tenant's own schema runs in the tenant's database, where the program's types are not",
    ),
    (
        "crates/vibe/src/registry/admin.rs",
        1,
        "`to_char(p.from_day, 'YYYY-MM-DD')`: a `date` column, a day and not a point in time, written as the API's `usage.from` text (`AdminApplication.usage_from`); no type holds a day yet",
    ),
];
const ARITHMETIC: &[(&str, usize, &str)] = &[];

#[test]
fn a_member_that_says_time_is_a_time_type() {
    hold(
        "time-named members of a plain type",
        &pick(|h| &h.named),
        NAMED,
    );
}

#[test]
fn the_system_clock_is_read_by_clock_rs_only() {
    hold(
        "readings of the system clock",
        &pick(|h| &h.system_clock),
        SYSTEM_CLOCK,
    );
}

#[test]
fn time_is_not_made_in_sql_text_outside_the_sql_home() {
    hold("time made in SQL text", &pick(|h| &h.sql), SQL);
}

/// What this catches: in a statement that names the clock, a timestamp, an interval or an `_at`/`expir…` column, a `+ $n` or `- $n` in a string of the program (or a
/// `.sql` file it carries) whose number has no `::type` after it, so that
/// `now() - $1` with a `Duration` bound as `Interval` is `now() - $1::interval`.
/// What it does not: a bound value used another way (`WHERE x < $1`,
/// `make_interval(secs => $1)`), a statement made by `format!` from parts
/// where the operator and the number are in different strings, or a cast to
/// a type that is not the type the Rust side binds. The black-box files of the
/// sign-in and credential statements run each of those statements against
/// Postgres.
#[test]
fn a_value_added_to_or_taken_from_a_time_names_its_type() {
    hold(
        "`+ $n` or `- $n` with no cast",
        &pick(|h| &h.uncast),
        UNCAST,
    );
}

#[test]
fn units_of_time_are_converted_by_the_home() {
    hold(
        "functions that convert units of time by hand",
        &pick(|h| &h.arithmetic),
        ARITHMETIC,
    );
}

fn sample(source: &str, file: &str) -> Hits {
    hits_of(source, &aliases_of(&[source]), file)
}

#[test]
fn the_reader_sees_what_it_should() {
    let h = sample(
        "type Secs = i64;\n\
         struct S { created_at: String, expires_at: Option<i64>, name: String, age: Secs, \
             at: Timestamp, created_by: String }\n\
         enum E { A { time_ms: u64 } }\n\
         fn f(when: &str, n: u32, max_age: u64) {}\n\
         fn g(x: i64) { let seconds = x / 86_400; }\n\
         fn h() { let n = std::time::SystemTime::now(); let _ = UNIX_EPOCH; }\n\
         fn i() -> &'static str { \"to_char(x)\" }\n\
         macro_rules! m { () => { concat!(\"SELECT to_timestamp(1)\") }; }\n\
         #[cfg(test)] mod t { struct T { at: String } fn z(at: String) {} }\n",
        "crates/vibe/src/x.rs",
    );
    assert_eq!(
        h.named,
        [
            "S.created_at",
            "S.expires_at",
            "S.age",
            "E::A.time_ms",
            "f(when)",
            "f(max_age)"
        ]
    );
    assert_eq!(h.arithmetic, ["g"]);
    assert_eq!(h.system_clock.len(), 2);
    assert_eq!(h.sql, ["to_char(", "to_timestamp("]);
}

#[test]
fn the_reader_sees_the_wider_words_types_and_sql() {
    let h = sample(
        "struct ExpiresAt(i64);\n\
         struct Plain(i64);\n\
         struct S { not_before: String, after: String, before: u64, timeout: usize, iat: i64, \
             started: f64, renewed: Arc<str>, ended: Cow<'static, str>, valid: bool, exp: u16, \
             epoch: i128 }\n\
         enum E { Ended(String) }\n\
         fn f() { let a = \"SELECT EXTRACT (EPOCH FROM now())\"; let b = \"x date_part('epoch', y)\"; \
             let c = \"$1::text::pg_catalog.interval\"; let d = \"now()::pg_catalog.text\"; \
             let e = concat!(\"SELECT to_\", \"char(x)\"); }\n\
         fn g() { let a = \"SELECT now() - $1\"; let b = \"SELECT now() + $2::interval\"; \
             let c = \"SELECT n - $1 FROM t\"; }\n\
         /// SELECT now() - $1\n\
         fn h() {}\n",
        "crates/vibe/src/x.rs",
    );
    assert_eq!(
        h.named,
        [
            "ExpiresAt.expires_at",
            "S.not_before",
            "S.before",
            "S.timeout",
            "S.iat",
            "S.started",
            "S.renewed",
            "S.ended",
            "S.exp",
            "S.epoch"
        ]
    );
    for word in [
        "extract(",
        "date_part('epoch'",
        "::text::interval",
        "now()::text",
        "to_char(",
    ] {
        assert!(h.sql.iter().any(|w| w == word), "{word} in {:?}", h.sql);
    }
    assert_eq!(h.uncast.len(), 1, "{:?}", h.uncast);
}

#[test]
fn the_homes_are_not_read() {
    let h = sample(
        "fn f() { let seconds = 1 / 86_400; let n = SystemTime::now(); }\n",
        "crates/vibe/src/clock.rs",
    );
    assert!(h.arithmetic.is_empty() && h.system_clock.is_empty());
}
