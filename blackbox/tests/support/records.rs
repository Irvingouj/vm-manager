//! A reader of the program's log records and of the ways round the log, by
//! syntax tree and with imports resolved (`use` aliases, groups, globs), not
//! by text. Used by `structure_log.rs`, which includes it with `#[path]`.
//!
//! What is read, in every file given (code that is `cfg(test)` or `#[test]`
//! is skipped by its attribute):
//!
//! - every `record_type!` invocation, its tokens parsed by the macro's own
//!   grammar, and every `impl Record for T`: event, level and the names of
//!   the members the record writes (serde renames, skips and flattening
//!   honoured). **What cannot be read is a problem and fails the test; it
//!   is never skipped.**
//! - every call of the by-name function `log::record(..)` and every other
//!   way to reach it (an import, a path used as a value, a glob);
//! - every way to print (`std::io::stdout`/`stderr` however named, the
//!   print macros), every use of `tracing`, `tracing_subscriber` and the
//!   `log` crate's macros;
//! - what is inside the arguments of a macro: parsed as expressions when
//!   they are, otherwise scanned as tokens.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice,
    dead_code,
    reason = "test code: a failed expectation is a failing test"
)]

use std::collections::{BTreeMap, HashMap};

use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{
    Attribute, Expr, ExprCall, Field, Generics, Ident, ImplItem, Item, ItemImpl, ItemUse, Lit,
    LitStr, Macro, Pat, Path, Token, Type, UseTree, braced,
};

/// The four levels a record is written at, as the words of `log::Severity`.
pub const LEVEL_WORDS: [&str; 4] = ["Error", "Warn", "Info", "Debug"];

/// The event names are kebab-case words.
pub fn is_event_name(text: &str) -> bool {
    !text.is_empty()
        && !text.starts_with('-')
        && !text.ends_with('-')
        && !text.contains("--")
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// One kind of record, as the source declares it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordType {
    pub path: String,
    pub type_name: String,
    pub event: String,
    pub level: String,
}

/// What the files hold, all together.
#[derive(Debug, Default)]
pub struct Program {
    pub types: Vec<RecordType>,
    /// Calls of the by-name function: file and the event's literal name
    /// (`None` when it is no literal).
    pub by_name: Vec<(String, Option<String>)>,
    /// Any other reach of the by-name function: file and how.
    pub reaches: Vec<(String, String)>,
    /// A way to print: file and what (the macro with its tokens, or the
    /// path it resolves to).
    pub prints: Vec<(String, String)>,
    /// A use of `tracing`, `tracing_subscriber` or the `log` crate.
    pub tracing: Vec<(String, String)>,
    /// What could not be read, or a record that must not be: each fails.
    pub problems: Vec<String>,
    /// The level of each event `level_of` names, and the level of the rest.
    pub level_of: Option<(BTreeMap<String, String>, String)>,
}

// ---- Serde: the members a type writes ----

#[derive(Default)]
struct Serde {
    skip: bool,
    flatten: bool,
    untagged: bool,
    rename: Option<String>,
    tag: Option<String>,
    unreadable: bool,
}

fn serde_of(attrs: &[Attribute]) -> Serde {
    let mut found = Serde::default();
    for attr in attrs.iter().filter(|a| a.path().is_ident("serde")) {
        let read = attr.parse_nested_meta(|meta| {
            let name = meta.path.get_ident().map(ToString::to_string);
            if meta.input.peek(Token![=]) {
                let value: Expr = meta.value()?.parse()?;
                let text = match &value {
                    Expr::Lit(l) => match &l.lit {
                        Lit::Str(s) => Some(s.value()),
                        _ => None,
                    },
                    _ => None,
                };
                match name.as_deref() {
                    Some("rename") => found.rename = text,
                    Some("tag") => found.tag = text,
                    _ => {}
                }
            } else if meta.input.peek(syn::token::Paren) {
                let rename = name.as_deref() == Some("rename");
                meta.parse_nested_meta(|inner| {
                    if inner.input.peek(Token![=]) {
                        let value: Expr = inner.value()?.parse()?;
                        if rename
                            && inner.path.is_ident("serialize")
                            && let Expr::Lit(l) = &value
                            && let Lit::Str(s) = &l.lit
                        {
                            found.rename = Some(s.value());
                        }
                    }
                    Ok(())
                })?;
            } else {
                match name.as_deref() {
                    Some("skip" | "skip_serializing") => found.skip = true,
                    Some("flatten") => found.flatten = true,
                    Some("untagged") => found.untagged = true,
                    _ => {}
                }
            }
            Ok(())
        });
        found.unreadable |= read.is_err();
    }
    found
}

/// The structs and enums of the program by name, to follow a `flatten`.
#[derive(Default)]
struct Registry {
    items: HashMap<String, Vec<Item>>,
}

/// The type a path names, after references, `Option`, `Box`, `Cow`.
fn type_head(ty: &Type) -> Option<String> {
    match ty {
        Type::Reference(r) => type_head(&r.elem),
        Type::Paren(p) => type_head(&p.elem),
        Type::Group(g) => type_head(&g.elem),
        Type::Path(p) => {
            let last = p.path.segments.last()?;
            let name = last.ident.to_string();
            if matches!(name.as_str(), "Option" | "Box" | "Cow" | "Arc")
                && let syn::PathArguments::AngleBracketed(args) = &last.arguments
            {
                for arg in &args.args {
                    if let syn::GenericArgument::Type(inner) = arg {
                        return type_head(inner);
                    }
                }
            }
            Some(name)
        }
        _ => None,
    }
}

fn names_of_fields(
    fields: &[&Field],
    registry: &Registry,
    seen: &mut Vec<String>,
) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for (position, field) in fields.iter().enumerate() {
        let serde = serde_of(&field.attrs);
        if serde.unreadable {
            return Err("a `serde` attribute that does not read".into());
        }
        if serde.skip {
            continue;
        }
        if serde.flatten {
            let Some(head) = type_head(&field.ty) else {
                return Err("a flattened member whose type is not a named type".into());
            };
            names.extend(names_of_type(&head, registry, seen)?);
            continue;
        }
        match (&serde.rename, &field.ident) {
            (Some(rename), _) => names.push(rename.clone()),
            (None, Some(ident)) => names.push(ident.to_string().trim_start_matches("r#").into()),
            (None, None) => names.push(position.to_string()),
        }
    }
    Ok(names)
}

fn names_of_type(
    name: &str,
    registry: &Registry,
    seen: &mut Vec<String>,
) -> Result<Vec<String>, String> {
    if seen.iter().any(|s| s == name) {
        return Ok(Vec::new());
    }
    let Some(items) = registry.items.get(name) else {
        return Err(format!(
            "the type `{name}` is flattened into a record and is not a struct or enum of the program"
        ));
    };
    seen.push(name.to_owned());
    let mut names = Vec::new();
    for item in items {
        match item {
            Item::Struct(s) => names.extend(names_of_fields(
                &s.fields.iter().collect::<Vec<_>>(),
                registry,
                seen,
            )?),
            Item::Enum(e) => {
                let container = serde_of(&e.attrs);
                if let Some(tag) = container.tag {
                    names.push(tag);
                }
                for variant in &e.variants {
                    let serde = serde_of(&variant.attrs);
                    if serde.skip {
                        continue;
                    }
                    if !container.untagged {
                        names.push(serde.rename.unwrap_or_else(|| variant.ident.to_string()));
                    }
                    names.extend(names_of_fields(
                        &variant.fields.iter().collect::<Vec<_>>(),
                        registry,
                        seen,
                    )?);
                }
            }
            _ => {}
        }
    }
    Ok(names)
}

// ---- Skipping what is a test ----

fn is_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if attr.path().is_ident("test") {
            return true;
        }
        if !attr.path().is_ident("cfg") {
            return false;
        }
        let text = match &attr.meta {
            syn::Meta::List(list) => list.tokens.to_string(),
            _ => String::new(),
        };
        let words: Vec<&str> = text
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .collect();
        words.contains(&"test") && !words.contains(&"not")
    })
}

fn item_attrs(item: &Item) -> &[Attribute] {
    match item {
        Item::Const(i) => &i.attrs,
        Item::Enum(i) => &i.attrs,
        Item::ExternCrate(i) => &i.attrs,
        Item::Fn(i) => &i.attrs,
        Item::ForeignMod(i) => &i.attrs,
        Item::Impl(i) => &i.attrs,
        Item::Macro(i) => &i.attrs,
        Item::Mod(i) => &i.attrs,
        Item::Static(i) => &i.attrs,
        Item::Struct(i) => &i.attrs,
        Item::Trait(i) => &i.attrs,
        Item::TraitAlias(i) => &i.attrs,
        Item::Type(i) => &i.attrs,
        Item::Union(i) => &i.attrs,
        Item::Use(i) => &i.attrs,
        _ => &[],
    }
}

// ---- Imports ----

#[derive(Default, Clone)]
struct Imports {
    names: HashMap<String, Vec<String>>,
    globs: Vec<Vec<String>>,
}

fn flatten_use(
    tree: &UseTree,
    prefix: &mut Vec<String>,
    out: &mut Vec<(String, Vec<String>)>,
    globs: &mut Vec<Vec<String>>,
) {
    match tree {
        UseTree::Path(p) => {
            prefix.push(p.ident.to_string());
            flatten_use(&p.tree, prefix, out, globs);
            prefix.pop();
        }
        UseTree::Name(n) => {
            let ident = n.ident.to_string();
            if ident == "self" {
                if let Some(last) = prefix.last() {
                    out.push((last.clone(), prefix.clone()));
                }
            } else {
                let mut full = prefix.clone();
                full.push(ident.clone());
                out.push((ident, full));
            }
        }
        UseTree::Rename(r) => {
            let ident = r.ident.to_string();
            let mut full = prefix.clone();
            if ident != "self" {
                full.push(ident);
            }
            out.push((r.rename.to_string(), full));
        }
        UseTree::Glob(_) => globs.push(prefix.clone()),
        UseTree::Group(g) => {
            for item in &g.items {
                flatten_use(item, prefix, out, globs);
            }
        }
    }
}

struct UseCollector {
    imports: Imports,
    paths: Vec<Vec<String>>,
}

impl<'ast> Visit<'ast> for UseCollector {
    fn visit_item(&mut self, item: &'ast Item) {
        if is_test(item_attrs(item)) {
            return;
        }
        if let Item::Use(u) = item {
            let mut out = Vec::new();
            let mut globs = Vec::new();
            flatten_use(&u.tree, &mut Vec::new(), &mut out, &mut globs);
            for (alias, path) in out {
                self.paths.push(path.clone());
                self.imports.names.insert(alias, path);
            }
            for glob in globs {
                self.paths.push(glob.clone());
                self.imports.globs.push(glob);
            }
        }
        visit::visit_item(self, item);
    }
}

struct RegistryCollector<'r>(&'r mut Registry);

impl<'ast> Visit<'ast> for RegistryCollector<'_> {
    fn visit_item(&mut self, item: &'ast Item) {
        if is_test(item_attrs(item)) {
            return;
        }
        match item {
            Item::Struct(s) => self
                .0
                .items
                .entry(s.ident.to_string())
                .or_default()
                .push(item.clone()),
            Item::Enum(e) => self
                .0
                .items
                .entry(e.ident.to_string())
                .or_default()
                .push(item.clone()),
            _ => {}
        }
        visit::visit_item(self, item);
    }
}

// ---- The macro's grammar ----

struct MacroRecord {
    attrs: Vec<Attribute>,
    name: Ident,
    event: LitStr,
    level: Ident,
    fields: Punctuated<Field, Token![,]>,
}

impl Parse for MacroRecord {
    fn parse(input: ParseStream) -> syn::Result<Self> {
        let attrs = input.call(Attribute::parse_outer)?;
        let name: Ident = input.parse()?;
        if input.peek(Token![<]) {
            let _: Generics = input.parse()?;
        }
        input.parse::<Token![=]>()?;
        let event: LitStr = input.parse()?;
        input.parse::<Token![,]>()?;
        let level: Ident = input.parse()?;
        let content;
        braced!(content in input);
        let fields = content.parse_terminated(Field::parse_named, Token![,])?;
        if !input.is_empty() {
            return Err(input.error("tokens after the record's fields"));
        }
        Ok(Self {
            attrs,
            name,
            event,
            level,
            fields,
        })
    }
}

// ---- The visitor ----

const PRINT_MACROS: [&str; 5] = ["print", "println", "eprint", "eprintln", "dbg"];
const LOG_CRATE_MACROS: [&str; 7] = [
    "error",
    "warn",
    "info",
    "debug",
    "trace",
    "log",
    "log_enabled",
];
const STREAMS: [&str; 2] = ["stdout", "stderr"];
const STREAM_TYPES: [&str; 4] = ["Stdout", "Stderr", "StdoutLock", "StderrLock"];

struct Finder<'r> {
    path: String,
    imports: Imports,
    registry: &'r Registry,
    found: &'r mut Program,
    /// The functions the visit is inside, innermost last.
    functions: Vec<String>,
}

impl Finder<'_> {
    fn resolve(&self, path: &Path) -> Vec<String> {
        let mut segments: Vec<String> = path.segments.iter().map(|s| s.ident.to_string()).collect();
        if let Some(first) = segments.first()
            && let Some(full) = self.imports.names.get(first)
        {
            let mut resolved = full.clone();
            resolved.extend(segments.drain(1..));
            return resolved;
        }
        segments
    }

    /// Whether `resolved` is the by-name function: `..::log::record`, or a
    /// bare `record` with a glob of a `log` module in scope.
    fn is_by_name(&self, resolved: &[String]) -> bool {
        match resolved {
            [.., a, b] if a == "log" && b == "record" => true,
            [only] if only == "record" => self
                .imports
                .globs
                .iter()
                .any(|g| g.last().map(String::as_str) == Some("log")),
            _ => false,
        }
    }

    fn classify(&mut self, resolved: &[String], what: &str) {
        let at = self.path.clone();
        let text = resolved.join("::");
        let first = resolved.first().map(String::as_str).unwrap_or("");
        if matches!(
            first,
            "tracing" | "tracing_subscriber" | "tracing_core" | "tracing_log"
        ) {
            self.found
                .tracing
                .push((at.clone(), format!("{what} {text}")));
        }
        if first == "log" && resolved.len() == 2 && LOG_CRATE_MACROS.contains(&resolved[1].as_str())
        {
            self.found
                .tracing
                .push((at.clone(), format!("{what} the `log` crate's {text}")));
        }
        let stream = resolved.len() >= 2
            && resolved[resolved.len() - 2] == "io"
            && (STREAMS.contains(&resolved[resolved.len() - 1].as_str())
                || STREAM_TYPES.contains(&resolved[resolved.len() - 1].as_str()));
        let bare_with_glob = resolved.len() == 1
            && (STREAMS.contains(&resolved[0].as_str())
                || STREAM_TYPES.contains(&resolved[0].as_str()))
            && self
                .imports
                .globs
                .iter()
                .any(|g| g.len() >= 2 && g[g.len() - 1] == "io");
        if stream || bare_with_glob {
            let inside = self.functions.last().cloned().unwrap_or_default();
            self.found
                .prints
                .push((at.clone(), format!("{text} in fn {inside}")));
        }
        if self.is_by_name(resolved) {
            self.found.reaches.push((at, format!("{what} {text}")));
        }
    }

    /// The tokens of a macro that does not read as expressions, as text:
    /// the words that matter are found in it all the same.
    fn scan_tokens(&mut self, text: &str, owner: &str) {
        let squeezed: String = text.chars().filter(|c| !c.is_whitespace()).collect();
        let here = self.path.clone();
        let words: Vec<&str> = text
            .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
            .filter(|w| !w.is_empty())
            .collect();
        for word in &words {
            if matches!(
                *word,
                "tracing" | "tracing_subscriber" | "tracing_core" | "tracing_log"
            ) {
                self.found
                    .tracing
                    .push((here.clone(), format!("`{word}` in the tokens of {owner}")));
            }
            if STREAMS.contains(word) || STREAM_TYPES.contains(word) {
                self.found
                    .prints
                    .push((here.clone(), format!("`{word}` in the tokens of {owner}")));
            }
            if PRINT_MACROS.contains(word) && squeezed.contains(&format!("{word}!")) {
                self.found
                    .prints
                    .push((here.clone(), format!("`{word}!` in the tokens of {owner}")));
            }
        }
        if squeezed.contains("log::record") && !squeezed.contains("log::record_type") {
            self.found
                .reaches
                .push((here, format!("`log::record` in the tokens of {owner}")));
        }
    }

    fn record_from_macro(&mut self, mac: &Macro) {
        let parsed: syn::Result<MacroRecord> = mac.parse_body();
        let at = self.path.clone();
        match parsed {
            Err(error) => self.found.problems.push(format!(
                "{at}: a `record_type!` that does not read as the macro's grammar (`Name<'a> = \"event\", Level {{ field: Type, .. }}`): {error}"
            )),
            Ok(record) => {
                let name = record.name.to_string();
                let event = record.event.value();
                let level = record.level.to_string();
                if !is_event_name(&event) {
                    self.found.problems.push(format!("{at}: {name}: the event name {event:?} is not kebab-case words"));
                }
                if !LEVEL_WORDS.contains(&level.as_str()) {
                    self.found.problems.push(format!("{at}: {name}: the level `{level}` is none of {LEVEL_WORDS:?}"));
                }
                self.check_members(&name, &record.attrs, &record.fields);
                self.found.types.push(RecordType {
                    path: at,
                    type_name: name,
                    event,
                    level,
                });
            }
        }
    }

    /// The members a record writes must not be `event` or `time_ms`: the
    /// line puts the log's own in those places and drops the record's.
    fn check_members(
        &mut self,
        name: &str,
        _attrs: &[Attribute],
        fields: &Punctuated<Field, Token![,]>,
    ) {
        let at = self.path.clone();
        let list: Vec<&Field> = fields.iter().collect();
        self.check_names(name, &list, &at);
    }

    fn check_names(&mut self, name: &str, fields: &[&Field], at: &str) {
        match names_of_fields(fields, self.registry, &mut Vec::new()) {
            Err(why) => self
                .found
                .problems
                .push(format!("{at}: {name}: the members cannot be read: {why}")),
            Ok(names) => {
                for member in names {
                    if member == "event" || member == "time_ms" {
                        self.found.problems.push(format!(
                            "{at}: {name} writes a member named `{member}`: the log's line has its own `event` and `time_ms` and would drop it"
                        ));
                    }
                }
            }
        }
    }
}

impl<'ast> Visit<'ast> for Finder<'_> {
    fn visit_item(&mut self, item: &'ast Item) {
        if is_test(item_attrs(item)) {
            return;
        }
        if let Item::Use(ItemUse { tree, .. }) = item {
            let mut out = Vec::new();
            let mut globs = Vec::new();
            flatten_use(tree, &mut Vec::new(), &mut out, &mut globs);
            for (_, path) in out {
                self.classify(&path, "imports");
            }
            for mut glob in globs {
                let first = glob.first().cloned().unwrap_or_default();
                if matches!(
                    first.as_str(),
                    "tracing" | "tracing_subscriber" | "tracing_core"
                ) {
                    self.found
                        .tracing
                        .push((self.path.clone(), format!("imports everything of {first}")));
                }
                if glob.last().map(String::as_str) == Some("log") {
                    glob.push("*".into());
                    self.found
                        .reaches
                        .push((self.path.clone(), format!("imports {}", glob.join("::"))));
                }
            }
            return;
        }
        visit::visit_item(self, item);
    }

    fn visit_impl_item(&mut self, item: &'ast ImplItem) {
        let attrs = match item {
            ImplItem::Const(i) => &i.attrs,
            ImplItem::Fn(i) => &i.attrs,
            ImplItem::Type(i) => &i.attrs,
            ImplItem::Macro(i) => &i.attrs,
            _ => &[][..],
        };
        if is_test(attrs) {
            return;
        }
        visit::visit_impl_item(self, item);
    }

    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        self.functions.push(node.sig.ident.to_string());
        visit::visit_item_fn(self, node);
        self.functions.pop();
    }

    fn visit_impl_item_fn(&mut self, node: &'ast syn::ImplItemFn) {
        self.functions.push(node.sig.ident.to_string());
        visit::visit_impl_item_fn(self, node);
        self.functions.pop();
    }

    fn visit_item_impl(&mut self, node: &'ast ItemImpl) {
        if let Some((_, trait_path, _)) = &node.trait_ {
            let resolved = self.resolve(trait_path);
            if resolved.last().map(String::as_str) == Some("Record") {
                self.hand_record(node);
            }
        }
        visit::visit_item_impl(self, node);
    }

    fn visit_path(&mut self, path: &'ast Path) {
        let resolved = self.resolve(path);
        self.classify(&resolved, "uses");
        visit::visit_path(self, path);
    }

    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        if let Expr::Path(p) = &*call.func {
            let resolved = self.resolve(&p.path);
            if self.is_by_name(&resolved) {
                let name = call.args.first().and_then(|arg| match arg {
                    Expr::Lit(l) => match &l.lit {
                        Lit::Str(s) => Some(s.value()),
                        _ => None,
                    },
                    _ => None,
                });
                self.found.by_name.push((self.path.clone(), name));
                for arg in &call.args {
                    self.visit_expr(arg);
                }
                return;
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_macro(&mut self, mac: &'ast Macro) {
        self.visit_path(&mac.path);
        let resolved = self.resolve(&mac.path);
        let last = resolved.last().cloned().unwrap_or_default();
        if last == "record_type" {
            self.record_from_macro(mac);
            return;
        }
        let owner = format!("{last}!");
        if last == "macro_rules" {
            self.scan_tokens(&mac.tokens.to_string(), &owner);
            return;
        }
        if PRINT_MACROS.contains(&last.as_str())
            && (resolved.len() == 1 || matches!(resolved[0].as_str(), "std" | "core"))
        {
            self.found
                .prints
                .push((self.path.clone(), format!("{last}!({})", mac.tokens)));
        }
        let parsed: syn::Result<Punctuated<Expr, Token![,]>> =
            mac.parse_body_with(Punctuated::<Expr, Token![,]>::parse_terminated);
        match parsed {
            Ok(args) => {
                for arg in &args {
                    self.visit_expr(arg);
                }
            }
            Err(_) => self.scan_tokens(&mac.tokens.to_string(), &owner),
        }
    }
}

impl Finder<'_> {
    fn hand_record(&mut self, node: &ItemImpl) {
        let at = self.path.clone();
        let type_name = type_head(&node.self_ty).unwrap_or_else(|| "?".into());
        let mut event: Option<String> = None;
        let mut level: Option<String> = None;
        for item in &node.items {
            let ImplItem::Const(c) = item else { continue };
            let which = c.ident.to_string();
            if which == "EVENT" {
                match &c.expr {
                    Expr::Lit(l) => match &l.lit {
                        Lit::Str(s) if is_event_name(&s.value()) => event = Some(s.value()),
                        _ => self.found.problems.push(format!("{at}: {type_name}: EVENT is not a kebab-case string literal")),
                    },
                    _ => self.found.problems.push(format!("{at}: {type_name}: EVENT is not a string literal (a concat!, an alias const and a path are not read)")),
                }
            } else if which == "LEVEL" {
                match &c.expr {
                    Expr::Path(p)
                        if p.path.segments.len() >= 2
                            && LEVEL_WORDS.contains(
                                &p.path
                                    .segments
                                    .last()
                                    .map(|s| s.ident.to_string())
                                    .unwrap_or_default()
                                    .as_str(),
                            ) =>
                    {
                        level = p.path.segments.last().map(|s| s.ident.to_string());
                    }
                    _ => self.found.problems.push(format!(
                        "{at}: {type_name}: LEVEL is not a `Severity::Word` path"
                    )),
                }
            }
        }
        match (event, level) {
            (Some(event), Some(level)) => {
                self.found.types.push(RecordType {
                    path: at.clone(),
                    type_name: type_name.clone(),
                    event,
                    level,
                });
                match self.registry.items.get(&type_name) {
                    Some(items) => {
                        for item in items {
                            if let Item::Struct(s) = item {
                                self.check_names(&type_name, &s.fields.iter().collect::<Vec<_>>(), &at);
                            }
                        }
                    }
                    None => self.found.problems.push(format!("{at}: {type_name}: the type of a hand `impl Record` is no struct of the program, its members cannot be read")),
                }
            }
            _ => {
                if !self
                    .found
                    .problems
                    .iter()
                    .any(|p| p.starts_with(&format!("{at}: {type_name}:")))
                {
                    self.found.problems.push(format!(
                        "{at}: {type_name}: an `impl Record` without both EVENT and LEVEL"
                    ));
                }
            }
        }
    }
}

// ---- level_of ----

fn level_word(expr: &Expr) -> Option<String> {
    match expr {
        Expr::Path(p) => p.path.segments.last().map(|s| {
            let word = s.ident.to_string().to_ascii_lowercase();
            let mut chars = word.chars();
            chars.next().map_or(String::new(), |c| {
                c.to_ascii_uppercase().to_string() + chars.as_str()
            })
        }),
        Expr::Block(b) if b.block.stmts.len() == 1 => match &b.block.stmts[0] {
            syn::Stmt::Expr(e, None) => level_word(e),
            _ => None,
        },
        _ => None,
    }
}

fn patterns(pat: &Pat, out: &mut Vec<Option<String>>) {
    match pat {
        Pat::Lit(l) => match &l.lit {
            Lit::Str(s) => out.push(Some(s.value())),
            _ => out.push(None),
        },
        Pat::Or(or) => {
            for case in &or.cases {
                patterns(case, out);
            }
        }
        Pat::Wild(_) => out.push(None),
        _ => out.push(None),
    }
}

struct LevelOf(Option<(BTreeMap<String, String>, String)>);

impl<'ast> Visit<'ast> for LevelOf {
    fn visit_item_fn(&mut self, node: &'ast syn::ItemFn) {
        if node.sig.ident != "level_of" {
            return visit::visit_item_fn(self, node);
        }
        let mut table = BTreeMap::new();
        let mut default = String::from("?");
        for stmt in &node.block.stmts {
            if let syn::Stmt::Expr(Expr::Match(m), _) = stmt {
                for arm in &m.arms {
                    let word = level_word(&arm.body).unwrap_or_else(|| "?".into());
                    let mut names = Vec::new();
                    patterns(&arm.pat, &mut names);
                    for name in names {
                        match name {
                            Some(name) => {
                                table.insert(name, word.clone());
                            }
                            None => default = word.clone(),
                        }
                    }
                }
            }
        }
        self.0 = Some((table, default));
    }
}

// ---- The entry ----

/// Reads `files` (path from the repository's root, source text).
pub fn read(files: &[(String, String)]) -> Program {
    let mut program = Program::default();
    let mut parsed: Vec<(String, syn::File)> = Vec::new();
    for (path, source) in files {
        match syn::parse_file(source) {
            Ok(file) => parsed.push((path.clone(), file)),
            Err(error) => program
                .problems
                .push(format!("{path}: does not parse: {error}")),
        }
    }
    let mut registry = Registry::default();
    for (_, file) in &parsed {
        RegistryCollector(&mut registry).visit_file(file);
    }
    for (path, file) in &parsed {
        let mut uses = UseCollector {
            imports: Imports::default(),
            paths: Vec::new(),
        };
        uses.visit_file(file);
        let mut finder = Finder {
            path: path.clone(),
            imports: uses.imports,
            registry: &registry,
            found: &mut program,
            functions: Vec::new(),
        };
        finder.visit_file(file);
        if path.ends_with("src/log.rs") {
            let mut level = LevelOf(None);
            level.visit_file(file);
            if level.0.is_some() {
                program.level_of = level.0;
            }
        }
    }
    program
}

/// The members a type declared in `source` writes (for the self-test).
pub fn members_of(source: &str, type_name: &str) -> Result<Vec<String>, String> {
    let file = syn::parse_file(source).map_err(|e| e.to_string())?;
    let mut registry = Registry::default();
    RegistryCollector(&mut registry).visit_file(&file);
    names_of_type(type_name, &registry, &mut Vec::new())
}

// ---- Manifests ----

/// The logging crates other than `tracing` a manifest must not depend on.
pub const FORBIDDEN_CRATES: [&str; 8] = [
    "log",
    "slog",
    "env-logger",
    "fern",
    "simplelog",
    "flexi-logger",
    "log4rs",
    "tracing-log",
];

fn unquote(text: &str) -> String {
    text.trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .to_owned()
}

fn split_dotted(text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    for c in text.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => current.push(c),
            (None, '"' | '\'') => quote = Some(c),
            (None, '.') => parts.push(std::mem::take(&mut current)),
            (None, c) => current.push(c),
        }
    }
    parts.push(current);
    parts.into_iter().map(|p| p.trim().to_owned()).collect()
}

fn strip_comment(line: &str) -> &str {
    let mut quote: Option<char> = None;
    for (at, c) in line.char_indices() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (None, '"' | '\'') => quote = Some(c),
            (None, '#') => return &line[..at],
            _ => {}
        }
    }
    line
}

/// The package a `{ .., package = "x", .. }` or a `package = "x"` renames to.
fn package_in(text: &str) -> Option<String> {
    let at = text.find("package")?;
    let rest = text[at + "package".len()..]
        .trim_start()
        .strip_prefix('=')?;
    let rest = rest.trim_start();
    let quote = rest.chars().next().filter(|c| *c == '"' || *c == '\'')?;
    let body = &rest[1..];
    let end = body.find(quote)?;
    Some(body[..end].to_owned())
}

/// The dependencies of a `Cargo.toml` by their real package name, however
/// declared: `name = ".."`, `name = { package = ".." }`, `name.workspace`,
/// `[dependencies.name]` with `package = ".."`, in any of the
/// dependency tables (target-specific and workspace ones too).
pub fn dependencies(manifest: &str) -> Vec<String> {
    // Logical lines: a value that opens a bracket runs to its close.
    let mut logical: Vec<String> = Vec::new();
    let mut open = 0_i32;
    for raw in manifest.lines() {
        let line = strip_comment(raw);
        if open > 0 {
            if let Some(last) = logical.last_mut() {
                last.push(' ');
                last.push_str(line.trim());
            }
        } else {
            logical.push(line.trim().to_owned());
        }
        let trimmed = line.trim();
        if !trimmed.starts_with('[') || open > 0 {
            for c in line.chars() {
                match c {
                    '{' | '[' => open += 1,
                    '}' | ']' => open -= 1,
                    _ => {}
                }
            }
        }
        open = open.max(0);
    }
    let mut found = Vec::new();
    let mut section: Vec<String> = Vec::new();
    for line in logical {
        if line.is_empty() {
            continue;
        }
        if line.starts_with('[') {
            let inner = line.trim_start_matches('[').trim_end_matches(']');
            section = split_dotted(inner);
            continue;
        }
        let Some(kind) = section.iter().position(|s| s.ends_with("dependencies")) else {
            continue;
        };
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let key_parts = split_dotted(key);
        match section.len() - kind {
            1 => {
                let name = key_parts.first().cloned().unwrap_or_default();
                let real = if key_parts.len() == 1 {
                    package_in(value)
                } else if key_parts[1] == "package" {
                    Some(unquote(value))
                } else {
                    None
                };
                found.push(real.unwrap_or(name));
            }
            2 => {
                if key_parts == ["package"] {
                    found.push(unquote(value));
                } else {
                    found.push(section[kind + 1].clone());
                }
            }
            _ => {}
        }
    }
    found.sort();
    found.dedup();
    found.into_iter().map(|n| n.replace('_', "-")).collect()
}
