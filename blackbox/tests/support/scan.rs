//! A reader of Rust that reads structure and not text: `syn` parses a file,
//! and what a concern's hand-written form looks like is found in the tree,
//! with imports resolved (an alias, a module imported, a glob) and what is
//! `cfg(test)` or `#[test]` skipped by its attribute. Used by
//! `structure_classes.rs`; every detector has a sample in its self-test.
//!
//! Read: what is code in a file, and what is inside a macro's arguments
//! (`format!`, `write!`, `assert!`, `matches!`, `tokio::select!`, `json!`,
//! `vec!`), which `syn` leaves as tokens: where they parse as comma-separated
//! expressions (`format!("{}", Uuid::new_v4())`) they are read as expressions
//! and every detector sees them; where they do not (`select!` arms, `json!`
//! objects, `vec![x; n]`, a pattern in `matches!`) the tokens are read for
//! the paths (`a::b::c`, resolved through the file's imports like any path),
//! the methods (`.name(..)`, with the number of its arguments) and the
//! string literals they hold, which every detector that looks at those sees
//! too. What the token reading cannot see is what needs the tree: a
//! comparison of times, a `fill(0)`, and the locals a macro declares.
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
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{
    Attribute, BinOp, Expr, ExprAssign, ExprBinary, ExprCall, ExprLit, ExprMethodCall, Fields,
    ImplItem, Item, ItemFn, ItemImpl, ItemUse, Lit, Local, Macro, Pat, Path, Token, TraitItem,
    Type, UseTree,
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
}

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

fn is_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if attr.path().is_ident("test") {
            return true;
        }
        if attr.path().is_ident("cfg") {
            if let Ok(list) = attr.meta.require_list() {
                let tokens = list.tokens.to_string();
                return tokens.contains("test") && !tokens.contains("not");
            }
        }
        false
    })
}

fn item_attrs(item: &Item) -> &[Attribute] {
    match item {
        Item::Const(i) => &i.attrs,
        Item::Enum(i) => &i.attrs,
        Item::Fn(i) => &i.attrs,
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
                if i > 0 && punct(i - 1, '.', None) {
                    // A method (or a field): its arguments, when it is called.
                    let args = match tokens.get(i + 1) {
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
    aliases: BTreeMap<String, Vec<String>>,
    tainted: HashSet<String>,
}

impl Scan {
    /// A path with its first segment replaced by what it was imported as.
    fn resolve(&self, path: &Path) -> Vec<String> {
        let segs: Vec<String> = path.segments.iter().map(|s| s.ident.to_string()).collect();
        self.resolve_segments(segs)
    }

    fn resolve_segments(&self, segs: Vec<String>) -> Vec<String> {
        match segs.first().and_then(|first| self.aliases.get(first)) {
            Some(full) => full
                .iter()
                .cloned()
                .chain(segs.into_iter().skip(1))
                .collect(),
            None => segs,
        }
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
        if has("PoisonError") {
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
        if has("TlsConnector") || has("ClientConnection") || has("http2") {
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
        if has("getrandom")
            || has("OsRng")
            || has("rand_core")
            || has("SystemRandom")
            || has("SecureRandom")
            || has("thread_rng")
            || has("rand")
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
        if let Some(exprs) = macro_exprs(mac) {
            for expr in &exprs {
                self.visit_expr(expr);
            }
            return;
        }
        let mut tokens = Tokens::default();
        walk_tokens(mac.tokens.clone(), &mut tokens);
        for path in tokens.paths {
            let full = self.resolve_segments(path);
            self.count_path(&full);
        }
        for (name, args) in tokens.methods {
            match name.as_str() {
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

    fn visit_item_fn(&mut self, f: &'ast ItemFn) {
        let saved = std::mem::take(&mut self.tainted);
        visit::visit_item_fn(self, f);
        self.tainted = saved;
    }
    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        let saved = std::mem::take(&mut self.tainted);
        visit::visit_impl_item_fn(self, f);
        self.tainted = saved;
    }

    fn visit_path(&mut self, path: &'ast Path) {
        let full = self.resolve(path);
        self.count_path(&full);
        visit::visit_path(self, path);
    }

    fn visit_local(&mut self, local: &'ast Local) {
        if let Some(init) = &local.init {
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
    let mut aliases = BTreeMap::new();
    for (alias, full) in uses.names {
        aliases.insert(alias, full);
    }
    let mut scan = Scan {
        facts: Facts::default(),
        aliases,
        tainted: HashSet::new(),
    };
    // Globs of the module imported are counted by `visit_item_use` as it
    // meets them; the aliases are known from the first pass.
    scan.visit_file(&file);
    scan.facts
}
