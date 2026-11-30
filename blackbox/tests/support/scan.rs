//! A reader of Rust that reads structure and not text: `syn` parses a file,
//! and what a concern's hand-written form looks like is found in the tree,
//! with imports resolved (an alias, a module imported, a glob) and what is
//! `cfg(test)` or `#[test]` skipped by its attribute. Used by
//! `structure_classes.rs`; every detector has a sample in its self-test.
//!
//! What is read, and how well:
//!
//! - **Code in a file**: the whole tree, with imports resolved (`use`
//!   aliases, modules, globs, and `type X = a::B;` aliases, chained up to four
//!   steps; a name imported two ways in one file resolves to both, and each
//!   is counted: the alias maps are per file, not per item, so a name that
//!   means two things in two functions is looked at as both) and a qualified
//!   self path (`<Uuid>::new_v4()`, `<T as Tr>::f`) read as the type's path.
//! - **A macro's arguments, where they parse as comma-separated expressions**
//!   (`format!`, `write!`, `println!`, `assert*!`, `vec![a, b]`, `dbg!`,
//!   `matches!` with an expression pattern): read as expressions, so every
//!   detector sees them as it sees code.
//! - **A macro's arguments that do not parse so** (`tokio::select!` arms,
//!   `json!` objects, `vec![x; n]`, a pattern with a guard, an item-position
//!   macro): the tokens are read for *only three things*: **paths**
//!   (`a::b::c`, resolved like any path; an ident after a single `.` is a
//!   method, not a path), **method names with their number of arguments**
//!   (`.name(..)`, `.name::<T>(..)`), and **string literals**. Everything
//!   that needs the tree is NOT seen there: assignments, comparisons (so no
//!   age comparison), `fill(0)` and other argument values, locals declared
//!   in the macro, closures' bodies as code, types and attributes.
//! - **`record_type!`** (the log's records, `log.rs`) is parsed by its grammar
//!   and its fields are read; a `macro_rules!` that generates a `struct` and
//!   is not one this reader knows fails a test (`unread_macros`).
//! - Not read: `include!`d files (every `include!` is counted), and the code
//!   a macro defined in another crate generates.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::collapsible_if,
    clippy::if_same_then_else,
    reason = "test code: a failed expectation is a failing test"
)]

use std::collections::{BTreeMap, HashSet};

use proc_macro2::{Delimiter, Spacing, TokenStream, TokenTree};
use syn::parse::{Parse, ParseStream, Parser};
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{
    Attribute, BinOp, Expr, ExprAssign, ExprBinary, ExprCall, ExprLit, ExprMethodCall, Fields,
    ImplItem, Item, ItemFn, ItemImpl, ItemMacro, ItemType, ItemUse, Lit, Local, Macro, Meta, Pat,
    Path, Token, TraitItem, Type, UseTree,
};

/// What a file holds of each concern, counted.
#[derive(Debug, Default)]
pub struct Facts {
    /// `Struct.field` (or `Enum::Variant.field`, or `Tuple.0`) for a bare secret.
    pub bare_fields: Vec<String>,
    /// A `Drop` impl (its type) that writes to something.
    pub drop_writes: Vec<String>,
    /// A wipe written by hand outside a `Drop` impl.
    pub wipes: usize,
    pub renames: usize,
    /// `set_permissions`, `from_mode`, `.mode(..)`, `.set_mode(..)`.
    pub modes: usize,
    pub std_locks: usize,
    /// A time compared with `<`, `>`, `<=` or `>=`.
    pub age_compares: usize,
    /// `split(':')` and its kin.
    pub colon_splits: usize,
    /// A client handshake, TLS connector, http2 or hyper-util client.
    pub client_words: usize,
    /// `ClientConfig::builder`, the trust configuration.
    pub trust_builders: usize,
    pub randomness: usize,
    /// `.sealed_form()` calls and `hidden::store`.
    pub sealed_callers: usize,
    /// A hand `impl Serialize` that calls `expose` (its type).
    pub serialize_exposers: Vec<String>,
    /// Every call of the exposing reader of a secret (`.expose()`,
    /// `.expose::<T>()`, `Hidden::expose(&x)`, a path `Hidden::expose` handed
    /// on), also inside macros. `HiddenText::as_str` is the other reader and
    /// cannot be told from any `as_str` without types: it is not counted.
    pub expose_calls: usize,
    /// `#[serde(serialize_with = ..)]` and `#[serde(with = ..)]`: a function
    /// that writes a field out is not an `impl Serialize` and is counted.
    pub serde_with: usize,
    /// `sleep(..).await` inside a `loop`, `while` or `for`: a wait written as
    /// look, pause, look again (`crate::wait` is the one loop that does it).
    /// Also `sleep_until`, an aliased `sleep`, a name bound to either
    /// (`let s = sleep(d); s.await`), and `std::thread::sleep(..)` in a loop.
    /// A `sleep` in a `select!` branch is a timer, has no `.await`, and is
    /// not counted. NOT read: `interval().tick().await` (a paced loop, in
    /// `usage.rs` and `own_tls.rs`), a sleep inside a helper that a loop
    /// calls, a future that is boxed or passed on before it is awaited, and
    /// a sleep inside a macro's tokens.
    pub sleep_loops: usize,
    /// `include!`: code outside the scan.
    pub includes: usize,
    /// A field of a log record (`record_type!`) named like a secret, whatever
    /// its type (`Record.field`).
    pub record_secret_fields: Vec<String>,
    /// A `macro_rules!` whose body has a `struct` and that the scanner does
    /// not know how to read (its fields would be unseen), or a `record_type!`
    /// invocation that does not parse.
    pub unread_macros: Vec<String>,
}

/// The `macro_rules!` that generate a `struct` and are read: `record_type!`
/// (`log.rs`), by its grammar. A new definition with a `struct` in its body
/// is `unread_macros` until the scanner learns it and it is listed here.
const FIELD_MACROS_READ: [&str; 1] = ["record_type"];

const SECRET_WORDS: [&str; 15] = [
    "secret",
    "password",
    "pass",
    "pwd",
    "token",
    "credential",
    "verifier",
    "key",
    "bearer",
    "cookie",
    "grant",
    "seed",
    "nonce",
    "salt",
    "auth",
];

/// Words that are a secret's whatever they are part of (`tokens`,
/// `passwords`, `client_secret`), against short ones that must be a whole
/// segment, or its plural (`key`, `keys`, but not `author`, `monkey`).
const LONG_WORDS: [&str; 8] = [
    "secret",
    "password",
    "token",
    "credential",
    "verifier",
    "bearer",
    "cookie",
    "nonce",
];

fn segments(name: &str) -> Vec<String> {
    // snake_case and CamelCase alike.
    let mut out = Vec::new();
    let mut current = String::new();
    for c in name.chars() {
        if c == '_' {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
        } else if c.is_uppercase() {
            if !current.is_empty() {
                out.push(std::mem::take(&mut current));
            }
            current.push(c.to_ascii_lowercase());
        } else {
            current.push(c);
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

/// Whether `name` says secret by one of its segments.
pub fn says_secret(name: &str) -> bool {
    segments(name).iter().any(|segment| {
        SECRET_WORDS.iter().any(|word| {
            if LONG_WORDS.contains(word) {
                segment.contains(word)
            } else {
                segment == word || *segment == format!("{word}s")
            }
        })
    })
}

/// Whether a `cfg` predicate holds only in a test build: `test`, or `all(..)`
/// with one that does (`any`, `not` and a feature named like a word do not).
fn test_only(predicate: &Meta) -> bool {
    match predicate {
        Meta::Path(path) => path.is_ident("test"),
        Meta::List(list) if list.path.is_ident("all") => list
            .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            .is_ok_and(|inner| inner.iter().any(test_only)),
        _ => false,
    }
}

fn is_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        // `#[test]`, `#[tokio::test]`, `#[sqlx::test]`: by the path's end.
        if attr
            .path()
            .segments
            .last()
            .is_some_and(|s| s.ident == "test")
        {
            return true;
        }
        if attr.path().is_ident("cfg") {
            return attr.parse_args::<Meta>().is_ok_and(|meta| test_only(&meta));
        }
        false
    })
}

fn item_attrs(item: &Item) -> &[Attribute] {
    match item {
        Item::Const(i) => &i.attrs,
        Item::Enum(i) => &i.attrs,
        Item::Fn(i) => &i.attrs,
        Item::Macro(i) => &i.attrs,
        Item::Union(i) => &i.attrs,
        Item::ExternCrate(i) => &i.attrs,
        Item::ForeignMod(i) => &i.attrs,
        Item::Impl(i) => &i.attrs,
        Item::Mod(i) => &i.attrs,
        Item::Static(i) => &i.attrs,
        Item::Struct(i) => &i.attrs,
        Item::Trait(i) => &i.attrs,
        Item::Type(i) => &i.attrs,
        Item::Use(i) => &i.attrs,
        _ => &[],
    }
}

/// Whether `ty` is the bare value of a secret: text, bytes, an array of
/// bytes, `Bytes`, `str` behind a pointer or a reference, in any wrapper.
fn bare(ty: &Type, in_sequence: bool) -> bool {
    match ty {
        Type::Path(p) => {
            let Some(last) = p.path.segments.last() else {
                return false;
            };
            let name = last.ident.to_string();
            match name.as_str() {
                "String" | "Bytes" | "str" => true,
                "u8" => in_sequence,
                "Option" | "Box" | "Arc" | "Rc" | "Cow" | "Vec" | "Cell" | "RefCell" => {
                    let sequence = name == "Vec";
                    match &last.arguments {
                        syn::PathArguments::AngleBracketed(a) => a.args.iter().any(|arg| {
                            matches!(arg, syn::GenericArgument::Type(t) if bare(t, sequence || in_sequence && name != "Option"))
                        }),
                        _ => false,
                    }
                }
                _ => false,
            }
        }
        Type::Reference(r) => bare(&r.elem, in_sequence),
        Type::Array(a) => bare(&a.elem, true),
        Type::Slice(s) => bare(&s.elem, true),
        Type::Paren(p) => bare(&p.elem, in_sequence),
        Type::Group(g) => bare(&g.elem, in_sequence),
        _ => false,
    }
}

fn flatten(
    tree: &UseTree,
    prefix: &mut Vec<String>,
    names: &mut Vec<(String, Vec<String>)>,
    globs: &mut Vec<Vec<String>>,
) {
    match tree {
        UseTree::Path(p) => {
            prefix.push(p.ident.to_string());
            flatten(&p.tree, prefix, names, globs);
            prefix.pop();
        }
        UseTree::Name(n) => {
            let ident = n.ident.to_string();
            if ident == "self" {
                if let Some(last) = prefix.last() {
                    names.push((last.clone(), prefix.clone()));
                }
            } else {
                let mut full = prefix.clone();
                full.push(ident.clone());
                names.push((ident, full));
            }
        }
        UseTree::Rename(r) => {
            let mut full = prefix.clone();
            if r.ident != "self" {
                full.push(r.ident.to_string());
            }
            names.push((r.rename.to_string(), full));
        }
        UseTree::Glob(_) => globs.push(prefix.clone()),
        UseTree::Group(g) => {
            for item in &g.items {
                flatten(item, prefix, names, globs);
            }
        }
    }
}

/// What a file imports, outside tests: alias to full path, and the globs.
#[derive(Default)]
struct Uses {
    names: Vec<(String, Vec<String>)>,
    globs: Vec<Vec<String>>,
}

impl<'ast> Visit<'ast> for Uses {
    fn visit_item(&mut self, item: &'ast Item) {
        if is_test(item_attrs(item)) {
            return;
        }
        visit::visit_item(self, item);
    }
    fn visit_item_use(&mut self, item: &'ast ItemUse) {
        flatten(
            &item.tree,
            &mut Vec::new(),
            &mut self.names,
            &mut self.globs,
        );
    }
    fn visit_item_type(&mut self, item: &'ast ItemType) {
        // `type Id = uuid::Uuid;` is an alias like `use uuid::Uuid as Id;`.
        if let Type::Path(p) = &*item.ty {
            if p.qself.is_none() {
                let full = p
                    .path
                    .segments
                    .iter()
                    .map(|s| s.ident.to_string())
                    .collect();
                self.names.push((item.ident.to_string(), full));
            }
        }
    }
}

/// What the tokens of a macro that is no list of expressions hold.
#[derive(Default)]
struct Tokens {
    /// `a::b::c`, as written (an alias is not resolved yet).
    paths: Vec<Vec<String>>,
    /// `.name(..)`: the name and how many arguments it is given.
    methods: Vec<(String, usize)>,
    /// What a string literal says.
    strings: Vec<String>,
}

/// How many arguments a parenthesized group gives: its top-level commas, and
/// one more when it is not empty.
fn arguments(group: &proc_macro2::Group) -> usize {
    let mut commas = 0;
    let mut any = false;
    let mut last_comma = false;
    for token in group.stream() {
        any = true;
        last_comma = false;
        if let TokenTree::Punct(p) = &token {
            if p.as_char() == ',' {
                commas += 1;
                last_comma = true;
            }
        }
    }
    if !any {
        0
    } else if last_comma {
        commas
    } else {
        commas + 1
    }
}

fn walk_tokens(stream: TokenStream, out: &mut Tokens) {
    let tokens: Vec<TokenTree> = stream.into_iter().collect();
    let punct = |at: usize, c: char, spacing: Option<Spacing>| {
        matches!(tokens.get(at), Some(TokenTree::Punct(p))
            if p.as_char() == c && spacing.is_none_or(|s| p.spacing() == s))
    };
    let mut i = 0;
    while i < tokens.len() {
        match &tokens[i] {
            TokenTree::Ident(ident) => {
                // After `..` or `..=` is a path, not a method: the `.` before
                // is joined to another.
                let range = i > 1 && punct(i - 2, '.', Some(Spacing::Joint));
                if i > 0 && punct(i - 1, '.', None) && !range {
                    // A method (or a field): its arguments, when it is called,
                    // after a turbofish `::<..>` if there is one.
                    let mut after = i + 1;
                    if punct(after, ':', Some(Spacing::Joint))
                        && punct(after + 1, ':', None)
                        && punct(after + 2, '<', None)
                    {
                        let mut depth = 0_usize;
                        after += 2;
                        while after < tokens.len() {
                            if punct(after, '<', None) {
                                depth += 1;
                            } else if punct(after, '>', None) {
                                depth -= 1;
                                if depth == 0 {
                                    after += 1;
                                    break;
                                }
                            }
                            after += 1;
                        }
                    }
                    let args = match tokens.get(after) {
                        Some(TokenTree::Group(g)) if g.delimiter() == Delimiter::Parenthesis => {
                            Some(arguments(g))
                        }
                        _ => None,
                    };
                    if let Some(args) = args {
                        out.methods.push((ident.to_string(), args));
                    }
                    i += 1;
                    continue;
                }
                let mut path = vec![ident.to_string()];
                let mut at = i + 1;
                while punct(at, ':', Some(Spacing::Joint))
                    && punct(at + 1, ':', None)
                    && matches!(tokens.get(at + 2), Some(TokenTree::Ident(_)))
                {
                    if let Some(TokenTree::Ident(next)) = tokens.get(at + 2) {
                        path.push(next.to_string());
                    }
                    at += 3;
                }
                out.paths.push(path);
                i = at;
            }
            TokenTree::Group(group) => {
                walk_tokens(group.stream(), out);
                i += 1;
            }
            TokenTree::Literal(literal) => {
                out.strings.push(literal.to_string());
                i += 1;
            }
            TokenTree::Punct(_) => i += 1,
        }
    }
}

/// The grammar of `record_type!` (`log.rs`): attributes, the name, an optional
/// lifetime, `= "event", Severity { attributes name: Type, .. }`.
struct RecordType {
    name: syn::Ident,
    fields: Vec<(String, Type)>,
}

impl Parse for RecordType {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        input.call(Attribute::parse_outer)?;
        let name: syn::Ident = input.parse()?;
        if input.peek(Token![<]) {
            input.parse::<Token![<]>()?;
            input.parse::<syn::Lifetime>()?;
            input.parse::<Token![>]>()?;
        }
        input.parse::<Token![=]>()?;
        input.parse::<syn::LitStr>()?;
        input.parse::<Token![,]>()?;
        input.parse::<syn::Ident>()?;
        let body;
        syn::braced!(body in input);
        let mut fields = Vec::new();
        while !body.is_empty() {
            body.call(Attribute::parse_outer)?;
            let field: syn::Ident = body.parse()?;
            body.parse::<Token![:]>()?;
            let ty: Type = body.parse()?;
            fields.push((field.to_string(), ty));
            if body.peek(Token![,]) {
                body.parse::<Token![,]>()?;
            }
        }
        Ok(Self { name, fields })
    }
}

/// A macro's arguments, when they are comma-separated expressions
/// (`format!`, `write!`, `println!`, `assert*!`, `vec![a, b]`, `dbg!`).
fn macro_exprs(mac: &Macro) -> Option<Vec<Expr>> {
    Punctuated::<Expr, Token![,]>::parse_terminated
        .parse2(mac.tokens.clone())
        .ok()
        .map(|list| list.into_iter().collect())
}

fn join(path: &[String]) -> String {
    path.join("::")
}

struct Scan {
    facts: Facts,
    /// A name to every path it was imported or aliased as (per file).
    aliases: BTreeMap<String, Vec<Vec<String>>>,
    tainted: HashSet<String>,
    /// How many `loop`, `while` and `for` bodies the visit is inside of.
    loops: usize,
    /// Names bound in the function being read to a `sleep(..)` or
    /// `sleep_until(..)` future (`let s = sleep(d);`), for `s.await`.
    sleepers: HashSet<String>,
}

impl Scan {
    /// `sleep(..)` or `sleep_until(..)`, by any import or alias.
    fn is_sleep_call(&self, expr: &Expr) -> bool {
        if let Expr::Call(call) = expr
            && let Expr::Path(p) = &*call.func
        {
            return self.resolve(&p.path).iter().any(|full| {
                full.last()
                    .is_some_and(|last| last == "sleep" || last == "sleep_until")
                    && !full.ends_with(&["thread".to_owned(), "sleep".to_owned()])
            });
        }
        false
    }

    /// What an `.await` waits on is a sleep: a call, or a name bound to one.
    fn is_sleep(&self, base: &Expr) -> bool {
        match base {
            Expr::Path(p) => p
                .path
                .get_ident()
                .is_some_and(|ident| self.sleepers.contains(&ident.to_string())),
            other => self.is_sleep_call(other),
        }
    }

    /// A path with its first segment replaced by what it was imported or
    /// aliased as: every way it can be read (a name imported two ways is
    /// both), up to four steps of aliases.
    fn resolve(&self, path: &Path) -> Vec<Vec<String>> {
        let segs: Vec<String> = path.segments.iter().map(|s| s.ident.to_string()).collect();
        self.resolve_segments(segs)
    }

    fn resolve_segments(&self, segs: Vec<String>) -> Vec<Vec<String>> {
        let mut pending = vec![segs];
        let mut done: Vec<Vec<String>> = Vec::new();
        for _ in 0..4 {
            let mut next = Vec::new();
            for path in pending {
                match path.first().and_then(|first| self.aliases.get(first)) {
                    Some(fulls) => {
                        for full in fulls {
                            let joined: Vec<String> = full
                                .iter()
                                .cloned()
                                .chain(path.iter().skip(1).cloned())
                                .collect();
                            if joined != path {
                                next.push(joined);
                            } else if !done.contains(&path) {
                                done.push(path.clone());
                            }
                        }
                    }
                    None => {
                        if !done.contains(&path) {
                            done.push(path);
                        }
                    }
                }
            }
            if next.is_empty() {
                return done;
            }
            pending = next;
        }
        for path in pending {
            if !done.contains(&path) {
                done.push(path);
            }
        }
        done
    }

    /// Counts what a full path (a use leaf or a path in code) is.
    fn count_path(&mut self, full: &[String]) {
        let text = join(full);
        let has = |word: &str| full.iter().any(|s| s == word);
        let last = full.last().map_or("", String::as_str);
        let prev = full
            .len()
            .checked_sub(2)
            .and_then(|i| full.get(i))
            .map_or("", String::as_str);

        // Locks.
        for lock in [
            "Mutex",
            "RwLock",
            "Condvar",
            "MutexGuard",
            "RwLockReadGuard",
            "RwLockWriteGuard",
        ] {
            let name = format!("std::sync::{lock}");
            if text == name || text.starts_with(&format!("{name}::")) {
                self.facts.std_locks += 1;
            }
        }
        if has("PoisonError") && text.starts_with("std::sync::") {
            self.facts.std_locks += 1;
        }
        // Renames, modes.
        if ["std::fs::rename", "tokio::fs::rename", "fs::rename"].contains(&text.as_str()) {
            self.facts.renames += 1;
        }
        if last == "set_permissions"
            && (text.starts_with("std::fs")
                || text.starts_with("tokio::fs")
                || text.starts_with("fs::"))
        {
            self.facts.modes += 1;
        }
        if last == "from_mode" || last == "set_mode" {
            self.facts.modes += 1;
        }
        // The client.
        // A type of a TLS crate (by the path's first segment once resolved, so
        // not a local one of the same name), or `http2` as a module of the HTTP crates (not a module of
        // ours named so).
        let first = full.first().map_or("", String::as_str);
        if full.len() >= 2
            && (((has("TlsConnector") || has("ClientConnection"))
                && [
                    "rustls",
                    "tokio_rustls",
                    "native_tls",
                    "tokio_native_tls",
                    "hyper_rustls",
                    "openssl",
                    "tokio_openssl",
                ]
                .contains(&first))
                || (has("http2") && ["hyper", "hyper_util", "h2"].contains(&first)))
        {
            self.facts.client_words += 1;
        }
        if text.starts_with("hyper_util::client::legacy") {
            self.facts.client_words += 1;
        }
        if text.contains("client::conn::http1") && (has("handshake") || has("Builder")) {
            self.facts.client_words += 1;
        }
        if prev == "ClientConfig" && last.starts_with("builder") {
            self.facts.trust_builders += 1;
        }
        // Randomness.
        // The crates by the path's first segment once resolved (a variable
        // named `rand` is one segment and is none), the types and functions
        // that are only ever those crates' by their name.
        if (full.len() >= 2 && ["getrandom", "rand", "rand_core"].contains(&first))
            || has("OsRng")
            || has("SystemRandom")
            || has("SecureRandom")
            || has("thread_rng")
        {
            self.facts.randomness += 1;
        } else if prev == "Uuid"
            && ["new_v4", "new_v7", "now_v7", "new_v6", "now_v6"].contains(&last)
        {
            self.facts.randomness += 1;
        }
        // Hidden.
        if full.ends_with(&["hidden".to_owned(), "store".to_owned()]) {
            self.facts.sealed_callers += 1;
        }
        if last == "expose" && full.len() >= 2 {
            self.facts.expose_calls += 1;
        }
    }

    fn mentions_time(&self, expr: &Expr) -> bool {
        struct Mentions<'a> {
            tainted: &'a HashSet<String>,
            hit: bool,
        }
        impl<'ast> Visit<'ast> for Mentions<'_> {
            fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
                let name = call.method.to_string();
                if [
                    "elapsed",
                    "duration_since",
                    "saturating_duration_since",
                    "checked_duration_since",
                ]
                .contains(&name.as_str())
                {
                    self.hit = true;
                }
                visit::visit_expr_method_call(self, call);
            }
            fn visit_expr_call(&mut self, call: &'ast ExprCall) {
                if let Expr::Path(p) = &*call.func {
                    let segs: Vec<String> = p
                        .path
                        .segments
                        .iter()
                        .map(|s| s.ident.to_string())
                        .collect();
                    if let [.., kind, now] = segs.as_slice() {
                        if (kind == "Instant" || kind == "SystemTime") && now == "now" {
                            self.hit = true;
                        }
                    }
                }
                visit::visit_expr_call(self, call);
            }
            fn visit_path(&mut self, path: &'ast Path) {
                if let Some(ident) = path.get_ident() {
                    if self.tainted.contains(&ident.to_string()) {
                        self.hit = true;
                    }
                }
            }
            fn visit_macro(&mut self, mac: &'ast Macro) {
                if let Some(exprs) = macro_exprs(mac) {
                    for expr in &exprs {
                        self.visit_expr(expr);
                    }
                    return;
                }
                let mut tokens = Tokens::default();
                walk_tokens(mac.tokens.clone(), &mut tokens);
                for (name, _) in &tokens.methods {
                    if [
                        "elapsed",
                        "duration_since",
                        "saturating_duration_since",
                        "checked_duration_since",
                    ]
                    .contains(&name.as_str())
                    {
                        self.hit = true;
                    }
                }
                for path in &tokens.paths {
                    if let [.., kind, now] = path.as_slice() {
                        if (kind == "Instant" || kind == "SystemTime") && now == "now" {
                            self.hit = true;
                        }
                    }
                    if let [only] = path.as_slice() {
                        if self.tainted.contains(only) {
                            self.hit = true;
                        }
                    }
                }
            }
        }
        let mut m = Mentions {
            tainted: &self.tainted,
            hit: false,
        };
        m.visit_expr(expr);
        m.hit
    }
}

fn is_zero(expr: &Expr) -> bool {
    match expr {
        Expr::Lit(ExprLit {
            lit: Lit::Int(i), ..
        }) => i.base10_parse::<u64>().is_ok_and(|v| v == 0),
        Expr::Lit(ExprLit {
            lit: Lit::Byte(b), ..
        }) => b.value() == 0,
        _ => false,
    }
}

fn has_zero_repeat(expr: &Expr) -> bool {
    match expr {
        Expr::Repeat(r) => is_zero(&r.expr),
        Expr::Reference(r) => has_zero_repeat(&r.expr),
        Expr::Paren(p) => has_zero_repeat(&p.expr),
        _ => false,
    }
}

impl<'ast> Visit<'ast> for Scan {
    fn visit_item(&mut self, item: &'ast Item) {
        if is_test(item_attrs(item)) {
            return;
        }
        visit::visit_item(self, item);
    }
    fn visit_impl_item(&mut self, item: &'ast ImplItem) {
        if let ImplItem::Fn(f) = item {
            if is_test(&f.attrs) {
                return;
            }
        }
        visit::visit_impl_item(self, item);
    }
    fn visit_trait_item(&mut self, item: &'ast TraitItem) {
        if let TraitItem::Fn(f) = item {
            if is_test(&f.attrs) {
                return;
            }
        }
        visit::visit_trait_item(self, item);
    }

    fn visit_macro(&mut self, mac: &'ast Macro) {
        self.visit_path(&mac.path);
        match mac
            .path
            .segments
            .last()
            .map(|s| s.ident.to_string())
            .as_deref()
        {
            Some("include") => self.facts.includes += 1,
            Some("record_type") => {
                match mac.parse_body::<RecordType>() {
                    Ok(record) => {
                        for (field, _) in &record.fields {
                            if says_secret(field) {
                                self.facts
                                    .record_secret_fields
                                    .push(format!("{}.{field}", record.name));
                            }
                        }
                    }
                    Err(_) => self
                        .facts
                        .unread_macros
                        .push("record_type! (unparsed)".into()),
                }
                return;
            }
            _ => {}
        }
        if let Some(exprs) = macro_exprs(mac) {
            for expr in &exprs {
                self.visit_expr(expr);
            }
            return;
        }
        let mut tokens = Tokens::default();
        walk_tokens(mac.tokens.clone(), &mut tokens);
        for path in tokens.paths {
            for full in self.resolve_segments(path) {
                self.count_path(&full);
            }
        }
        for (name, args) in tokens.methods {
            match name.as_str() {
                "expose" => self.facts.expose_calls += 1,
                "write_volatile" | "write_bytes" => self.facts.wipes += 1,
                "set_permissions" => self.facts.modes += 1,
                "mode" | "set_mode" if args == 1 => self.facts.modes += 1,
                "sealed_form" => self.facts.sealed_callers += 1,
                _ => {}
            }
        }
        for text in tokens.strings {
            if text.contains("/dev/urandom") || text.contains("/dev/random") {
                self.facts.randomness += 1;
            }
        }
    }

    fn visit_item_use(&mut self, item: &'ast ItemUse) {
        let (mut names, mut globs) = (Vec::new(), Vec::new());
        flatten(&item.tree, &mut Vec::new(), &mut names, &mut globs);
        for (_, full) in &names {
            let full = full.clone();
            self.count_path(&full);
        }
        for glob in globs {
            let text = join(&glob);
            if text == "std::sync" {
                self.facts.std_locks += 1;
            }
            if text == "std::fs" || text == "tokio::fs" {
                self.facts.renames += 1;
            }
            if text == "std::os::unix::fs" {
                self.facts.modes += 1;
            }
            if ["rand", "getrandom", "rand_core"].contains(&text.as_str()) {
                self.facts.randomness += 1;
            }
        }
    }

    fn visit_expr_loop(&mut self, l: &'ast syn::ExprLoop) {
        self.loops += 1;
        visit::visit_expr_loop(self, l);
        self.loops -= 1;
    }
    fn visit_expr_while(&mut self, l: &'ast syn::ExprWhile) {
        self.loops += 1;
        visit::visit_expr_while(self, l);
        self.loops -= 1;
    }
    fn visit_expr_for_loop(&mut self, l: &'ast syn::ExprForLoop) {
        self.loops += 1;
        visit::visit_expr_for_loop(self, l);
        self.loops -= 1;
    }
    fn visit_expr_await(&mut self, a: &'ast syn::ExprAwait) {
        if self.loops > 0 && self.is_sleep(&a.base) {
            self.facts.sleep_loops += 1;
        }
        visit::visit_expr_await(self, a);
    }

    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        // `std::thread::sleep(..)` in a loop blocks a thread: the same
        // look, pause, look again.
        if self.loops > 0
            && let Expr::Path(p) = &*call.func
            && self
                .resolve(&p.path)
                .iter()
                .any(|full| full.ends_with(&["thread".to_owned(), "sleep".to_owned()]))
        {
            self.facts.sleep_loops += 1;
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_item_fn(&mut self, f: &'ast ItemFn) {
        let saved = std::mem::take(&mut self.tainted);
        let sleepers = std::mem::take(&mut self.sleepers);
        let loops = std::mem::take(&mut self.loops);
        visit::visit_item_fn(self, f);
        self.loops = loops;
        self.sleepers = sleepers;
        self.tainted = saved;
    }
    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        let saved = std::mem::take(&mut self.tainted);
        let sleepers = std::mem::take(&mut self.sleepers);
        let loops = std::mem::take(&mut self.loops);
        visit::visit_impl_item_fn(self, f);
        self.loops = loops;
        self.sleepers = sleepers;
        self.tainted = saved;
    }

    fn visit_path(&mut self, path: &'ast Path) {
        for full in self.resolve(path) {
            self.count_path(&full);
        }
        visit::visit_path(self, path);
    }

    fn visit_expr_path(&mut self, expr: &'ast syn::ExprPath) {
        // `<Uuid>::new_v4()` and `<Uuid as Tr>::f()`: the self type's path
        // and what follows the trait's.
        if let Some(q) = &expr.qself {
            if let Type::Path(ty) = &*q.ty {
                let segs: Vec<String> = ty
                    .path
                    .segments
                    .iter()
                    .map(|s| s.ident.to_string())
                    .chain(
                        expr.path
                            .segments
                            .iter()
                            .skip(q.position)
                            .map(|s| s.ident.to_string()),
                    )
                    .collect();
                for full in self.resolve_segments(segs) {
                    self.count_path(&full);
                }
            }
        }
        visit::visit_expr_path(self, expr);
    }

    fn visit_attribute(&mut self, attr: &'ast Attribute) {
        if attr.path().is_ident("serde") {
            if let Meta::List(list) = &attr.meta {
                let tokens: Vec<TokenTree> = list.tokens.clone().into_iter().collect();
                for (i, token) in tokens.iter().enumerate() {
                    if let TokenTree::Ident(ident) = token {
                        let named = ident == "serialize_with" || ident == "with";
                        let sets = matches!(tokens.get(i + 1), Some(TokenTree::Punct(p)) if p.as_char() == '=');
                        if named && sets {
                            self.facts.serde_with += 1;
                        }
                    }
                }
            }
        }
        visit::visit_attribute(self, attr);
    }

    fn visit_item_macro(&mut self, item: &'ast ItemMacro) {
        // A definition that makes a `struct` from its arguments makes fields
        // this scanner has to know how to read.
        if item.mac.path.is_ident("macro_rules") {
            let mut tokens = Tokens::default();
            walk_tokens(item.mac.tokens.clone(), &mut tokens);
            let makes_struct = tokens.paths.iter().any(|p| p.as_slice() == ["struct"]);
            let name = item
                .ident
                .as_ref()
                .map(ToString::to_string)
                .unwrap_or_default();
            if makes_struct && !FIELD_MACROS_READ.contains(&name.as_str()) {
                self.facts.unread_macros.push(name);
            }
        }
        visit::visit_item_macro(self, item);
    }

    fn visit_local(&mut self, local: &'ast Local) {
        if let Some(init) = &local.init {
            if self.is_sleep_call(&init.expr)
                && let Pat::Ident(i) = &local.pat
            {
                self.sleepers.insert(i.ident.to_string());
            }
            if self.mentions_time(&init.expr) {
                let mut pat = &local.pat;
                if let Pat::Type(t) = pat {
                    pat = &t.pat;
                }
                if let Pat::Ident(i) = pat {
                    self.tainted.insert(i.ident.to_string());
                }
            }
        }
        visit::visit_local(self, local);
    }

    fn visit_expr_binary(&mut self, b: &'ast ExprBinary) {
        if matches!(
            b.op,
            BinOp::Lt(_) | BinOp::Le(_) | BinOp::Gt(_) | BinOp::Ge(_)
        ) && (self.mentions_time(&b.left) || self.mentions_time(&b.right))
        {
            self.facts.age_compares += 1;
        }
        visit::visit_expr_binary(self, b);
    }

    fn visit_expr_assign(&mut self, a: &'ast ExprAssign) {
        if matches!(&*a.left, Expr::Unary(u) if matches!(u.op, syn::UnOp::Deref(_)))
            && is_zero(&a.right)
        {
            self.facts.wipes += 1;
        }
        visit::visit_expr_assign(self, a);
    }

    fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
        let name = call.method.to_string();
        let first_literal = call.args.iter().any(|arg| match arg {
            Expr::Lit(ExprLit {
                lit: Lit::Char(c), ..
            }) => c.value() == ':',
            Expr::Lit(ExprLit {
                lit: Lit::Str(s), ..
            }) => s.value() == ":",
            _ => false,
        });
        if first_literal
            && [
                "split",
                "rsplit",
                "splitn",
                "rsplitn",
                "split_once",
                "rsplit_once",
                "find",
                "rfind",
                "split_terminator",
            ]
            .contains(&name.as_str())
        {
            self.facts.colon_splits += 1;
        }
        match name.as_str() {
            "fill" if call.args.first().is_some_and(is_zero) => self.facts.wipes += 1,
            "write_volatile" | "write_bytes" => self.facts.wipes += 1,
            "copy_from_slice" if call.args.first().is_some_and(has_zero_repeat) => {
                self.facts.wipes += 1;
            }
            "set_permissions" => self.facts.modes += 1,
            "mode" | "set_mode" if call.args.len() == 1 => self.facts.modes += 1,
            "sealed_form" => self.facts.sealed_callers += 1,
            "expose" => self.facts.expose_calls += 1,
            _ => {}
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_lit(&mut self, lit: &'ast ExprLit) {
        if let Lit::Str(s) = &lit.lit {
            if s.value().contains("/dev/urandom") || s.value().contains("/dev/random") {
                self.facts.randomness += 1;
            }
        }
    }

    fn visit_item_impl(&mut self, imp: &'ast ItemImpl) {
        let trait_name = imp
            .trait_
            .as_ref()
            .and_then(|(_, path, _)| path.segments.last())
            .map(|s| s.ident.to_string());
        let type_name = match &*imp.self_ty {
            Type::Path(p) => p
                .path
                .segments
                .last()
                .map(|s| s.ident.to_string())
                .unwrap_or_default(),
            _ => String::new(),
        };
        match trait_name.as_deref() {
            Some("Drop") => {
                struct Writes(bool);
                impl<'ast> Visit<'ast> for Writes {
                    fn visit_expr_assign(&mut self, _: &'ast ExprAssign) {
                        self.0 = true;
                    }
                    fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
                        let name = call.method.to_string();
                        if [
                            "fill",
                            "fill_with",
                            "copy_from_slice",
                            "write_volatile",
                            "write_bytes",
                            "clear",
                        ]
                        .contains(&name.as_str())
                        {
                            self.0 = true;
                        }
                        visit::visit_expr_method_call(self, call);
                    }
                    fn visit_macro(&mut self, mac: &'ast Macro) {
                        if let Some(exprs) = macro_exprs(mac) {
                            for expr in &exprs {
                                self.visit_expr(expr);
                            }
                            return;
                        }
                        let mut tokens = Tokens::default();
                        walk_tokens(mac.tokens.clone(), &mut tokens);
                        if tokens.methods.iter().any(|(name, _)| {
                            [
                                "fill",
                                "fill_with",
                                "copy_from_slice",
                                "write_volatile",
                                "write_bytes",
                                "clear",
                            ]
                            .contains(&name.as_str())
                        }) {
                            self.0 = true;
                        }
                    }
                }
                let mut writes = Writes(false);
                writes.visit_item_impl(imp);
                if writes.0 {
                    self.facts.drop_writes.push(type_name);
                }
            }
            Some("Serialize") => {
                struct Exposes(bool);
                impl<'ast> Visit<'ast> for Exposes {
                    fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
                        if call.method == "expose" {
                            self.0 = true;
                        }
                        visit::visit_expr_method_call(self, call);
                    }
                    fn visit_macro(&mut self, mac: &'ast Macro) {
                        if let Some(exprs) = macro_exprs(mac) {
                            for expr in &exprs {
                                self.visit_expr(expr);
                            }
                            return;
                        }
                        let mut tokens = Tokens::default();
                        walk_tokens(mac.tokens.clone(), &mut tokens);
                        if tokens.methods.iter().any(|(name, _)| name == "expose") {
                            self.0 = true;
                        }
                    }
                }
                let mut exposes = Exposes(false);
                exposes.visit_item_impl(imp);
                if exposes.0 {
                    self.facts.serialize_exposers.push(type_name);
                }
            }
            _ => {}
        }
        visit::visit_item_impl(self, imp);
    }

    fn visit_item_struct(&mut self, s: &'ast syn::ItemStruct) {
        let name = s.ident.to_string();
        self.fields(&name, &s.fields);
        visit::visit_item_struct(self, s);
    }

    fn visit_item_enum(&mut self, e: &'ast syn::ItemEnum) {
        for variant in &e.variants {
            let name = format!("{}::{}", e.ident, variant.ident);
            self.fields(&name, &variant.fields);
        }
        visit::visit_item_enum(self, e);
    }
}

impl Scan {
    fn fields(&mut self, name: &str, fields: &Fields) {
        match fields {
            Fields::Named(named) => {
                for field in &named.named {
                    if let Some(ident) = &field.ident {
                        if says_secret(&ident.to_string()) && bare(&field.ty, false) {
                            self.facts.bare_fields.push(format!("{name}.{ident}"));
                        }
                    }
                }
            }
            Fields::Unnamed(unnamed) => {
                // A tuple's fields have no name: the type's says.
                let last = name.rsplit("::").next().unwrap_or(name);
                if says_secret(last) {
                    for (i, field) in unnamed.unnamed.iter().enumerate() {
                        if bare(&field.ty, false) {
                            self.facts.bare_fields.push(format!("{name}.{i}"));
                        }
                    }
                }
            }
            Fields::Unit => {}
        }
    }
}

/// What `source` (the text of one file) holds of each concern.
pub fn facts_of(source: &str) -> Facts {
    let file = syn::parse_file(source).expect("a file of the program parses");
    let mut uses = Uses::default();
    uses.visit_file(&file);
    let mut aliases: BTreeMap<String, Vec<Vec<String>>> = BTreeMap::new();
    for (alias, full) in uses.names {
        let ways = aliases.entry(alias).or_default();
        if !ways.contains(&full) {
            ways.push(full);
        }
    }
    let mut scan = Scan {
        facts: Facts::default(),
        aliases,
        tainted: HashSet::new(),
        loops: 0,
        sleepers: HashSet::new(),
    };
    // Globs of the module imported are counted by `visit_item_use` as it
    // meets them; the aliases are known from the first pass.
    scan.visit_file(&file);
    scan.facts
}
