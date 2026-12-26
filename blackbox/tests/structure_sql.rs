//! SQL text is not built by hand (AGENTS.md, Rust rule 30; ADR 0038). Read as
//! a tree (`syn`, test code skipped), the program's source fails on:
//!
//! - a call of a sender of SQL (`query`, `query_one`, `query_opt`,
//!   `query_raw`, `query_typed`, `query_typed_one`, `query_typed_raw`,
//!   `execute`, `execute_raw`, `batch_execute`, `simple_query`, `prepare`,
//!   `prepare_typed`, `copy_in`, `copy_out`, the executor's `simple` and a
//!   Held's `run` (by its four arguments), as a method or as a path call
//!   `Client::query(&c, ..)`, also inside a macro) whose statement is not one
//!   of: a string literal; a `concat!` of literals and the crate's SQL macros
//!   (`SQL_MACROS`, named one by one); a path that resolves to a `const` or
//!   `static` the scan saw declared with such a value; a name bound to one of
//!   those (a `let`, a `for` over an array of them, a `&'static str`
//!   parameter), scoped as Rust scopes it, and dropped by a shadowing `let`
//!   or an assignment of anything else; `.sql()` of a `sql!` call, of a
//!   `Statement::..` or `Verbatim::..` constructor, of a function that returns
//!   a `Statement`, of a field typed so, or of a name bound to one;
//! - a macro whose tokens cannot be read as expressions (`tokio::select!`)
//!   is read for its senders by tokens; a sender whose arguments cannot be
//!   read there either is a row;
//! - a `format!`, `write!`, `push_str`, `+`, `+=`, `.concat()` or `.join(..)`
//!   with a literal that reads as a statement (its first word, or the first
//!   after a `;`, a comment or a `(`, is an SQL verb in any case, or a hole
//!   followed by `ROLE`, `TABLE`, `FROM` and the like), outside
//!   `platform_db/sql.rs`;
//! - `.replace` of a `"` or a `'`, quoting by hand, outside
//!   `platform_db/sql.rs`;
//! - a call of `Verbatim::as_written` or `Verbatim::quoted_by_postgres`
//!   outside the rows of `VERBATIM_ALLOWED`: SQL a person wrote and the
//!   program only passes on is its own type, and every place that makes one
//!   is counted.
//!
//! The exceptions that remain are named below, each with its reason and its
//! exact number: one that goes makes this fail until the number is lowered,
//! so the lists only shrink. Not read: test code and vendored code. Files
//! only: nothing is built.
#![expect(
    clippy::collapsible_if,
    reason = "nested `if`s that read as the rule they check"
)]

use std::collections::{BTreeMap, HashMap};
use std::fs;

use proc_macro2::{Delimiter, TokenStream, TokenTree};
use syn::parse::Parser;
use syn::punctuated::Punctuated;
use syn::visit::{self, Visit};
use syn::{
    Attribute, BinOp, Expr, ExprCall, ExprMacro, ExprMethodCall, Lit, Meta, Pat, Token, Type,
};

mod support;
use support::{root, rust_files};

/// The one home of the quoting and of the typed statement.
const HOME: &str = "crates/vibe/src/platform_db/sql.rs";

/// The number of arguments a sender takes (`None`: not one).
fn arity(name: &str) -> Option<usize> {
    match name {
        "query" | "query_one" | "query_opt" | "query_raw" | "query_typed" | "query_typed_one"
        | "query_typed_raw" | "execute" | "execute_raw" | "prepare_typed" => Some(2),
        "batch_execute" | "simple_query" | "simple" | "prepare" | "copy_in" | "copy_out" => Some(1),
        // A Held's `run(sql, &params, values, deadline)`: by its four arguments.
        "run" => Some(4),
        _ => None,
    }
}

/// The crate's SQL macros that expand to a literal, one by one.
const SQL_MACROS: [&str; 10] = [
    "rfc3339",
    "application_where",
    "changes_query",
    "is_contributor",
    "can_open",
    "names_person",
    "ENTRY_COLUMNS",
    "COLUMNS",
    "RESOURCE_COLUMNS",
    "TABLE",
];

/// The types of a typed statement (`SqlText` is `Statement` as `tool/local/standins.rs`
/// imports it, its own `Statement` being another thing).
const TYPES: [&str; 3] = ["Statement", "Verbatim", "SqlText"];

/// The verbs a statement begins with, upper-case.
const VERBS: [&str; 38] = [
    "SELECT",
    "INSERT",
    "UPDATE",
    "DELETE",
    "ALTER",
    "CREATE",
    "DROP",
    "GRANT",
    "REVOKE",
    "SET",
    "LOCK",
    "COPY",
    "TRUNCATE",
    "RESET",
    "SHOW",
    "EXPLAIN",
    "CALL",
    "VACUUM",
    "REINDEX",
    "REFRESH",
    "DISCARD",
    "LISTEN",
    "NOTIFY",
    "REASSIGN",
    "PREPARE",
    "COMMENT",
    "DO",
    "WITH",
    "BEGIN",
    "COMMIT",
    "ROLLBACK",
    "SAVEPOINT",
    "RELEASE",
    "EXECUTE",
    "MERGE",
    "VALUES",
    "UNLISTEN",
    "CHECKPOINT",
];

/// What a hole at the start of a format string may be followed by to make it
/// a statement (`{verb} ROLE {role}`).
const AFTER_HOLE: [&str; 15] = [
    "ROLE",
    "TABLE",
    "DATABASE",
    "SCHEMA",
    "INDEX",
    "FROM",
    "INTO",
    "SEQUENCE",
    "VIEW",
    "FUNCTION",
    "TYPE",
    "USER",
    "EXTENSION",
    "OWNED",
    "ON",
];

/// A statement that is not a literal, a constant or a typed statement, by
/// file, function and number of calls (exact), with why.
const TEXT_ALLOWED: [(&str, &str, usize, &str); 8] = [
    (
        "crates/vibe/src/executor/wire.rs",
        "encode_host",
        1,
        "the executor's wire writer: the statement it frames is the caller's `&str`, which the gateway, the migrations and the history read took from a `Verbatim` or a `Statement`",
    ),
    (
        "crates/vibe/src/executor/wire.rs",
        "encode_statement",
        1,
        "the executor's wire writer: the Application's statement, as the gateway took it from a `Verbatim`",
    ),
    (
        "crates/vibe/src/executor/wire.rs",
        "end_transaction",
        1,
        "the executor's wire writer: `COMMIT`, `ROLLBACK` and the session reset, chosen among literals by a match",
    ),
    (
        "crates/vibe/src/executor/wire.rs",
        "simple",
        1,
        "the executor's wire writer: the text of `Connection::simple`, whose callers pass literals or a `Statement`'s text (the terminate of `executor/mod.rs`)",
    ),
    (
        "crates/vibe/src/platform_db/steps.rs",
        "next_step",
        1,
        "the numbered steps of the platform database: `Step.sql` is a `&'static str` field (a field of that name elsewhere is another type, so the name is not trusted)",
    ),
    (
        "crates/vibe/src/platform_db/prepared.rs",
        "batch_execute",
        2,
        "`Client` and `Transaction` forward the simple protocol: the text is their caller's, judged there as a sender of its own",
    ),
    (
        "crates/vibe/src/platform_db/prepared.rs",
        "simple_query",
        1,
        "`Client` forwards the simple protocol: the text is its caller's, judged there",
    ),
    (
        "crates/vibe/src/platform_db/prepared.rs",
        "send",
        4,
        "the four `Operation`s send the statement prepared from the `&'static str` the four methods take: a `Statement` of `tokio_postgres`, not a text",
    ),
];

/// A `format!` and the like with a statement in its literal outside the
/// home, by file, function and number (exact), with why.
const FORMAT_ALLOWED: [(&str, &str, usize, &str); 6] = [
    (
        "crates/vibe/src/dashboard/admin_pages.rs",
        "confirm_revoke",
        3,
        "not SQL: the title of a page that begins with the word Revoke",
    ),
    (
        "crates/vibe/src/open_files.rs",
        "raise_and_log",
        1,
        "not SQL: a message for a person with a clause that begins with a word that is also a verb",
    ),
    (
        "crates/vibe/src/structure/standin.rs",
        "statements",
        4,
        "the text of the stand-in file, written for a person to read and run by `run_text` as the Builder's text: a column's default is the catalog's own SQL text; names go through Ident::printable and Literal::printable",
    ),
    (
        "crates/vibe/src/structure/standin.rs",
        "table",
        2,
        "the same file's CREATE TABLE text, with the catalog's generated-column expressions",
    ),
    (
        "crates/vibe/src/tool/admin.rs",
        "connect_oidc",
        1,
        "not SQL: a message for a person that begins with `with`",
    ),
    (
        "crates/vibe/src/tool/data_loss.rs",
        "ty_of_text",
        1,
        "pg_query parses it and nothing is sent to Postgres: the Builder's column type inside a stub",
    ),
];

/// A `.replace` of a quote outside the home, by file, function and number
/// (exact), with why.
const REPLACE_ALLOWED: [(&str, &str, usize, &str); 1] = [(
    "crates/vibe/src/tool/mod.rs",
    "shell_word",
    1,
    "shell quoting of a word for a command line, not SQL",
)];

/// A call of `Verbatim::as_written` or `Verbatim::quoted_by_postgres`, by
/// file, function and number (exact), with why: SQL a person wrote, passed on
/// as it is.
const VERBATIM_ALLOWED: [(&str, &str, usize, &str); 7] = [
    (
        "crates/vibe/src/gateway/database.rs",
        "run_in_transaction",
        1,
        "by design: an Application's statement, checked by `check` and sent as it was written",
    ),
    (
        "crates/vibe/src/own_db/migrate.rs",
        "run",
        1,
        "by design: a statement of the Builder's migration, as it was written (or the literal `SET CONSTRAINTS ALL IMMEDIATE`)",
    ),
    (
        "crates/vibe/src/own_db/provision.rs",
        "set_up",
        1,
        "the statements `TAKE_OVER_VM` has Postgres itself compose with format(%I): quoted by the server",
    ),
    (
        "crates/vibe/src/tool/local/rows.rs",
        "load_own",
        1,
        "by design: the Builder's own test rows file, run on the own database through the executor",
    ),
    (
        "crates/vibe/src/tool/local/rows.rs",
        "load_standin",
        1,
        "by design: the Builder's test rows file, run statement by statement on the stand-in",
    ),
    (
        "crates/vibe/src/tool/local/standins.rs",
        "make",
        1,
        "by design: the Builder's `standin.sql` statements, run or refused by the local Postgres",
    ),
    (
        "crates/vibe/src/tool/local/standins.rs",
        "run",
        1,
        "the stand-in's own statements, built as a `Statement` and handed to the one sender `run_text`",
    ),
];

fn test_attr(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if attr
            .path()
            .segments
            .last()
            .is_some_and(|s| s.ident == "test")
        {
            return true;
        }
        attr.path().is_ident("cfg")
            && attr.parse_args::<Meta>().is_ok_and(|meta| match meta {
                Meta::Path(p) => p.is_ident("test"),
                Meta::List(list) if list.path.is_ident("all") => list
                    .tokens
                    .to_string()
                    .split(',')
                    .any(|p| p.trim() == "test"),
                _ => false,
            })
    })
}

fn strip(mut expr: &Expr) -> &Expr {
    loop {
        match expr {
            Expr::Reference(r) => expr = &r.expr,
            Expr::Paren(p) => expr = &p.expr,
            Expr::Group(g) => expr = &g.expr,
            _ => return expr,
        }
    }
}

fn macro_name(mac: &syn::Macro) -> String {
    mac.path
        .segments
        .last()
        .map(|s| s.ident.to_string())
        .unwrap_or_default()
}

fn macro_args(tokens: &TokenStream) -> Option<Vec<Expr>> {
    Punctuated::<Expr, Token![,]>::parse_terminated
        .parse2(tokens.clone())
        .ok()
        .map(|p| p.into_iter().collect())
}

/// Whether `ty` is `&'static str`.
fn is_static_str(ty: &Type) -> bool {
    match ty {
        Type::Reference(r) => {
            r.lifetime.as_ref().is_some_and(|l| l.ident == "static")
                && matches!(&*r.elem, Type::Path(p) if p.path.is_ident("str"))
        }
        Type::Paren(p) => is_static_str(&p.elem),
        _ => false,
    }
}

/// Whether `ty` is a `&'static str` or a tuple that holds one.
fn holds_static_str(ty: &Type) -> bool {
    match ty {
        Type::Tuple(t) => t.elems.iter().any(holds_static_str),
        other => is_static_str(other),
    }
}

/// Whether `ty` is `Statement`, `Verbatim<..>` or a reference to one.
fn is_typed_statement(ty: &Type) -> bool {
    match ty {
        Type::Reference(r) => is_typed_statement(&r.elem),
        Type::Paren(p) => is_typed_statement(&p.elem),
        Type::Path(p) => p
            .path
            .segments
            .last()
            .is_some_and(|s| TYPES.contains(&s.ident.to_string().as_str())),
        _ => false,
    }
}

fn bound_names(pat: &Pat, into: &mut Vec<String>) {
    match pat {
        Pat::Ident(i) => {
            into.push(i.ident.to_string());
            if let Some((_, sub)) = &i.subpat {
                bound_names(sub, into);
            }
        }
        Pat::Type(t) => bound_names(&t.pat, into),
        Pat::Tuple(t) => t.elems.iter().for_each(|p| bound_names(p, into)),
        Pat::TupleStruct(t) => t.elems.iter().for_each(|p| bound_names(p, into)),
        Pat::Struct(s) => s.fields.iter().for_each(|f| bound_names(&f.pat, into)),
        Pat::Slice(s) => s.elems.iter().for_each(|p| bound_names(p, into)),
        Pat::Or(o) => o.cases.iter().for_each(|p| bound_names(p, into)),
        Pat::Reference(r) => bound_names(&r.pat, into),
        Pat::Paren(p) => bound_names(&p.pat, into),
        _ => {}
    }
}

/// Whether `expr` is a literal text: a literal, a `concat!` of such, or a
/// macro of `SQL_MACROS`.
fn literal_value(expr: &Expr) -> bool {
    match strip(expr) {
        Expr::Lit(l) => matches!(l.lit, Lit::Str(_)),
        Expr::Macro(ExprMacro { mac, .. }) => {
            let name = macro_name(mac);
            // A file of the repository read at build time is as fixed as a literal.
            if name == "include_str" {
                true
            } else if name == "concat" {
                macro_args(&mac.tokens).is_some_and(|args| args.iter().all(literal_value))
            } else {
                SQL_MACROS.contains(&name.as_str())
            }
        }
        _ => false,
    }
}

/// The text of a literal, or of a `concat!` of literals (a macro's piece is
/// read as a hole).
fn literal_text(expr: &Expr) -> Option<String> {
    match strip(expr) {
        Expr::Lit(l) => match &l.lit {
            Lit::Str(s) => Some(s.value()),
            _ => None,
        },
        Expr::Macro(ExprMacro { mac, .. }) if mac.path.is_ident("concat") => {
            let args = macro_args(&mac.tokens)?;
            Some(
                args.iter()
                    .map(|a| literal_text(a).unwrap_or_else(|| "{}".to_owned()))
                    .collect::<String>(),
            )
        }
        _ => None,
    }
}

/// Whether one piece of text (between `;`s) begins as a statement does.
fn begins_statement(piece: &str) -> bool {
    let mut rest = piece;
    loop {
        rest = rest.trim_start();
        if let Some(r) = rest.strip_prefix('(') {
            rest = r;
        } else if let Some(r) = rest.strip_prefix("/*") {
            rest = r.split_once("*/").map_or("", |(_, after)| after);
        } else if let Some(r) = rest.strip_prefix("--") {
            rest = r.split_once('\n').map_or("", |(_, after)| after);
        } else {
            break;
        }
    }
    let mut hole = false;
    if rest.starts_with('{') && !rest.starts_with("{{") {
        hole = true;
        rest = rest.split_once('}').map_or("", |(_, after)| after);
        rest = rest.trim_start();
    }
    let word: String = rest
        .chars()
        .take_while(char::is_ascii_alphabetic)
        .collect::<String>()
        .to_ascii_uppercase();
    if hole {
        AFTER_HOLE.contains(&word.as_str())
    } else {
        VERBS.contains(&word.as_str())
    }
}

/// Whether `text` reads as a statement: any of its `;`-separated pieces
/// begins as one (a verb in any case, after whitespace, `(` and comments; or
/// a hole and then `ROLE`, `TABLE`, `FROM` and the like). A message that
/// names the verbs in a sentence is not one.
fn statement_like(text: &str) -> bool {
    text.split(';').any(begins_statement)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// A literal text.
    Fixed,
    /// A typed statement (`Statement`, `Verbatim`): `.sql()` of it is fixed.
    Typed,
    Other,
}

/// What the scan learns of the whole crate before it reads a call: by name,
/// whether every declaration of that name has the property (a name declared
/// twice, once otherwise, has not).
#[derive(Default)]
struct Index {
    /// `const` and `static` items whose value is a literal text.
    consts: HashMap<String, bool>,
    /// Functions and methods that return a typed statement.
    functions: HashMap<String, bool>,
    /// Struct fields typed `Statement` or `Verbatim`.
    typed_fields: HashMap<String, bool>,
    /// Struct fields typed `&'static str`.
    static_fields: HashMap<String, bool>,
}

fn note(map: &mut HashMap<String, bool>, name: String, ok: bool) {
    map.entry(name).and_modify(|v| *v &= ok).or_insert(ok);
}

struct Indexer<'a>(&'a mut Index);

impl Indexer<'_> {
    fn function(&mut self, sig: &syn::Signature) {
        let typed = matches!(&sig.output, syn::ReturnType::Type(_, ty) if is_typed_statement(ty));
        note(&mut self.0.functions, sig.ident.to_string(), typed);
    }
}

impl<'ast> Visit<'ast> for Indexer<'_> {
    fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
        if !test_attr(&m.attrs) {
            visit::visit_item_mod(self, m);
        }
    }
    fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
        if !test_attr(&i.attrs) {
            visit::visit_item_impl(self, i);
        }
    }
    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        if !test_attr(&f.attrs) {
            self.function(&f.sig);
            visit::visit_item_fn(self, f);
        }
    }
    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        if !test_attr(&f.attrs) {
            self.function(&f.sig);
            visit::visit_impl_item_fn(self, f);
        }
    }
    fn visit_item_const(&mut self, c: &'ast syn::ItemConst) {
        note(
            &mut self.0.consts,
            c.ident.to_string(),
            literal_value(&c.expr),
        );
        visit::visit_item_const(self, c);
    }
    fn visit_item_static(&mut self, c: &'ast syn::ItemStatic) {
        note(
            &mut self.0.consts,
            c.ident.to_string(),
            literal_value(&c.expr),
        );
        visit::visit_item_static(self, c);
    }
    fn visit_impl_item_const(&mut self, c: &'ast syn::ImplItemConst) {
        note(
            &mut self.0.consts,
            c.ident.to_string(),
            literal_value(&c.expr),
        );
        visit::visit_impl_item_const(self, c);
    }
    fn visit_item_struct(&mut self, s: &'ast syn::ItemStruct) {
        if let syn::Fields::Named(fields) = &s.fields {
            for field in &fields.named {
                if let Some(name) = &field.ident {
                    note(
                        &mut self.0.typed_fields,
                        name.to_string(),
                        is_typed_statement(&field.ty),
                    );
                    note(
                        &mut self.0.static_fields,
                        name.to_string(),
                        is_static_str(&field.ty),
                    );
                }
            }
        }
        visit::visit_item_struct(self, s);
    }
}

#[derive(Default)]
struct Found {
    /// (function, what the statement looked like)
    texts: Vec<(String, String)>,
    formats: Vec<(String, String)>,
    replaces: Vec<(String, String)>,
    verbatims: Vec<(String, String)>,
    /// A statement prepared by hand (`prepare`, `prepare_typed`, `prepare_cached`).
    prepares: Vec<(String, String)>,
}

struct Scan<'a> {
    index: &'a Index,
    found: Found,
    function: Vec<String>,
    scopes: Vec<Vec<(String, Kind)>>,
}

impl Scan<'_> {
    fn here(&self) -> String {
        self.function.last().cloned().unwrap_or_default()
    }

    fn lookup(&self, name: &str) -> Option<Kind> {
        self.scopes
            .iter()
            .rev()
            .find_map(|scope| scope.iter().rev().find(|(n, _)| n == name).map(|(_, k)| *k))
    }

    fn bind(&mut self, name: String, kind: Kind) {
        if self.scopes.is_empty() {
            self.scopes.push(Vec::new());
        }
        if let Some(scope) = self.scopes.last_mut() {
            scope.push((name, kind));
        }
    }

    /// An assignment: the innermost binding of `name` takes `kind`.
    fn reassign(&mut self, name: &str, kind: Kind) {
        for scope in self.scopes.iter_mut().rev() {
            if let Some(entry) = scope.iter_mut().rev().find(|(n, _)| n == name) {
                entry.1 = kind;
                return;
            }
        }
    }

    fn bind_type(&mut self, pat: &Pat, ty: &Type) {
        let kind = if holds_static_str(ty) {
            Kind::Fixed
        } else if is_typed_statement(ty) {
            Kind::Typed
        } else {
            Kind::Other
        };
        let mut names = Vec::new();
        bound_names(pat, &mut names);
        for name in names {
            self.bind(name, kind);
        }
    }

    fn bind_all(&mut self, pat: &Pat, kind: Kind) {
        let mut names = Vec::new();
        bound_names(pat, &mut names);
        for name in names {
            self.bind(name, kind);
        }
    }

    /// What `expr` is as the text of a statement.
    fn kind_of(&self, expr: &Expr) -> Kind {
        let expr = strip(expr);
        match expr {
            Expr::Lit(l) if matches!(l.lit, Lit::Str(_)) => Kind::Fixed,
            Expr::Macro(ExprMacro { mac, .. }) => {
                if macro_name(mac) == "sql" {
                    Kind::Typed
                } else if literal_value(expr) {
                    Kind::Fixed
                } else {
                    Kind::Other
                }
            }
            Expr::Path(p) => {
                let last = p.path.segments.last().map(|s| s.ident.to_string());
                if let (Some(ident), true) = (p.path.get_ident(), true) {
                    if let Some(kind) = self.lookup(&ident.to_string()) {
                        return kind;
                    }
                }
                match last {
                    Some(name) if self.index.consts.get(&name) == Some(&true) => Kind::Fixed,
                    _ => Kind::Other,
                }
            }
            Expr::Call(call) => match strip(&call.func) {
                Expr::Path(p) => {
                    let names: Vec<String> = p
                        .path
                        .segments
                        .iter()
                        .map(|s| s.ident.to_string())
                        .collect();
                    let by_constructor =
                        names.len() >= 2 && names.iter().any(|n| TYPES.contains(&n.as_str()));
                    let by_function = names
                        .last()
                        .is_some_and(|n| self.index.functions.get(n) == Some(&true));
                    if by_constructor || by_function {
                        Kind::Typed
                    } else {
                        Kind::Other
                    }
                }
                _ => Kind::Other,
            },
            Expr::MethodCall(call) => {
                if call.method == "sql" && call.args.is_empty() {
                    if self.kind_of(&call.receiver) == Kind::Typed {
                        Kind::Fixed
                    } else {
                        Kind::Other
                    }
                } else if self.index.functions.get(&call.method.to_string()) == Some(&true) {
                    Kind::Typed
                } else {
                    Kind::Other
                }
            }
            Expr::Field(f) => {
                let name = match &f.member {
                    syn::Member::Named(n) => n.to_string(),
                    syn::Member::Unnamed(_) => return Kind::Other,
                };
                if self.index.typed_fields.get(&name) == Some(&true) {
                    Kind::Typed
                } else if self.index.static_fields.get(&name) == Some(&true) {
                    Kind::Fixed
                } else {
                    Kind::Other
                }
            }
            _ => Kind::Other,
        }
    }

    fn shown(&self, expr: &Expr) -> String {
        match strip(expr) {
            Expr::Path(p) => p
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect::<Vec<_>>()
                .join("::"),
            Expr::MethodCall(c) => format!(".{}()", c.method),
            Expr::Macro(m) => format!("{}!", macro_name(&m.mac)),
            Expr::Call(c) => match strip(&c.func) {
                Expr::Path(p) => format!(
                    "{}(..)",
                    p.path
                        .segments
                        .last()
                        .map(|s| s.ident.to_string())
                        .unwrap_or_default()
                ),
                _ => "call".to_owned(),
            },
            Expr::Field(f) => match &f.member {
                syn::Member::Named(n) => format!(".{n}"),
                syn::Member::Unnamed(_) => "field".to_owned(),
            },
            _ => "expression".to_owned(),
        }
    }

    /// A call of the method `name` with `args`; `receiver` where it is known.
    fn examine_method(&mut self, name: &str, receiver: Option<&Expr>, args: &[&Expr]) {
        if arity(name) == Some(args.len()) {
            if let Some(first) = args.first() {
                if !matches!(strip(first), Expr::Closure(_) | Expr::Async(_))
                    && self.kind_of(first) != Kind::Fixed
                {
                    let shown = self.shown(first);
                    self.found.texts.push((self.here(), shown));
                }
            }
        }
        let prepares = match name {
            "prepare" | "prepare_cached" => args.len() == 1,
            "prepare_typed" => args.len() == 2,
            _ => false,
        };
        if prepares {
            self.found.prepares.push((self.here(), name.to_owned()));
        }
        match name {
            "replace" => {
                if let Some(first) = args.first() {
                    if let Expr::Lit(l) = strip(first) {
                        let quote = match &l.lit {
                            Lit::Char(c) => c.value() == '"' || c.value() == '\'',
                            Lit::Str(s) => matches!(s.value().as_str(), "\"" | "'"),
                            _ => false,
                        };
                        if quote {
                            self.found.replaces.push((self.here(), "quote".to_owned()));
                        }
                    }
                }
            }
            "push_str" => {
                if let Some(text) = args.first().and_then(|a| literal_text(a)) {
                    if statement_like(&text) {
                        self.found.formats.push((self.here(), text));
                    }
                }
            }
            "concat" | "join" => {
                if let Some(Expr::Array(array)) = receiver.map(strip) {
                    for element in &array.elems {
                        if let Some(text) = literal_text(element) {
                            if statement_like(&text) {
                                self.found.formats.push((self.here(), text));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    fn check_format(&mut self, args: &[Expr]) {
        for arg in args {
            if let Some(text) = literal_text(arg) {
                if statement_like(&text) {
                    self.found.formats.push((self.here(), text));
                }
            }
        }
    }

    /// The senders, formats and quotes in tokens that are not an expression
    /// list (`tokio::select!` arms): a call is read where its arguments read
    /// as expressions, and one that does not is a row.
    fn scan_tokens(&mut self, stream: TokenStream) {
        let tokens: Vec<TokenTree> = stream.into_iter().collect();
        for (i, tree) in tokens.iter().enumerate() {
            let TokenTree::Group(group) = tree else {
                continue;
            };
            if group.delimiter() == Delimiter::Parenthesis && i >= 4 {
                // `Verbatim::as_written(..)` among tokens.
                if let (TokenTree::Ident(owner), TokenTree::Ident(made)) =
                    (&tokens[i - 4], &tokens[i - 1])
                {
                    let made = made.to_string();
                    if owner == "Verbatim" && (made == "as_written" || made == "quoted_by_postgres")
                    {
                        self.found.verbatims.push((self.here(), made));
                    }
                }
            }
            if group.delimiter() == Delimiter::Parenthesis && i >= 2 {
                if let (TokenTree::Punct(dot), TokenTree::Ident(name)) =
                    (&tokens[i - 2], &tokens[i - 1])
                {
                    if dot.as_char() == '.' {
                        let name = name.to_string();
                        match macro_args(&group.stream()) {
                            Some(args) => {
                                let refs: Vec<&Expr> = args.iter().collect();
                                self.examine_method(&name, None, &refs);
                            }
                            None => {
                                if arity(&name).is_some() {
                                    self.found
                                        .texts
                                        .push((self.here(), format!("unread `{name}(..)`")));
                                }
                            }
                        }
                    }
                }
            }
            if i >= 2 {
                if let (TokenTree::Ident(name), TokenTree::Punct(bang)) =
                    (&tokens[i - 2], &tokens[i - 1])
                {
                    if bang.as_char() == '!'
                        && ["format", "write", "writeln", "format_args"]
                            .contains(&name.to_string().as_str())
                    {
                        if let Some(args) = macro_args(&group.stream()) {
                            self.check_format(&args);
                        }
                    }
                }
            }
            self.scan_tokens(group.stream());
        }
    }
}

impl<'ast> Visit<'ast> for Scan<'_> {
    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        if test_attr(&f.attrs) {
            return;
        }
        self.enter_function(&f.sig, |scan| visit::visit_item_fn(scan, f));
    }

    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        if test_attr(&f.attrs) {
            return;
        }
        self.enter_function(&f.sig, |scan| visit::visit_impl_item_fn(scan, f));
    }

    fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
        if !test_attr(&m.attrs) {
            visit::visit_item_mod(self, m);
        }
    }

    fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
        if !test_attr(&i.attrs) {
            visit::visit_item_impl(self, i);
        }
    }

    fn visit_block(&mut self, b: &'ast syn::Block) {
        self.scopes.push(Vec::new());
        visit::visit_block(self, b);
        self.scopes.pop();
    }

    fn visit_expr_closure(&mut self, c: &'ast syn::ExprClosure) {
        self.scopes.push(Vec::new());
        for input in &c.inputs {
            match input {
                Pat::Type(t) => self.bind_type(&t.pat, &t.ty),
                other => self.bind_all(other, Kind::Other),
            }
        }
        visit::visit_expr_closure(self, c);
        self.scopes.pop();
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        if let Some(init) = &local.init {
            self.visit_expr(&init.expr);
            if let Some((_, diverge)) = &init.diverge {
                self.visit_expr(diverge);
            }
        }
        match &local.pat {
            Pat::Type(t) => self.bind_type(&t.pat, &t.ty),
            Pat::Ident(i) if i.subpat.is_none() => {
                let kind = local
                    .init
                    .as_ref()
                    .map_or(Kind::Other, |init| self.kind_of(&init.expr));
                self.bind(i.ident.to_string(), kind);
            }
            other => self.bind_all(other, Kind::Other),
        }
    }

    fn visit_expr_assign(&mut self, a: &'ast syn::ExprAssign) {
        visit::visit_expr_assign(self, a);
        if let Expr::Path(p) = strip(&a.left) {
            if let Some(ident) = p.path.get_ident() {
                let kind = self.kind_of(&a.right);
                self.reassign(&ident.to_string(), kind);
            }
        }
    }

    fn visit_expr_binary(&mut self, b: &'ast syn::ExprBinary) {
        if matches!(b.op, BinOp::Add(_) | BinOp::AddAssign(_)) {
            for side in [&b.left, &b.right] {
                if let Some(text) = literal_text(side) {
                    if statement_like(&text) {
                        self.found.formats.push((self.here(), text));
                    }
                }
            }
        }
        if matches!(b.op, BinOp::AddAssign(_)) {
            if let Expr::Path(p) = strip(&b.left) {
                if let Some(ident) = p.path.get_ident() {
                    self.reassign(&ident.to_string(), Kind::Other);
                }
            }
        }
        visit::visit_expr_binary(self, b);
    }

    fn visit_expr_reference(&mut self, r: &'ast syn::ExprReference) {
        if r.mutability.is_some() {
            if let Expr::Path(p) = strip(&r.expr) {
                if let Some(ident) = p.path.get_ident() {
                    self.reassign(&ident.to_string(), Kind::Other);
                }
            }
        }
        visit::visit_expr_reference(self, r);
    }

    fn visit_expr_for_loop(&mut self, l: &'ast syn::ExprForLoop) {
        self.visit_expr(&l.expr);
        let kinds: Option<Vec<Kind>> = match strip(&l.expr) {
            Expr::Array(a) if !a.elems.is_empty() => {
                Some(a.elems.iter().map(|e| self.kind_of(e)).collect())
            }
            _ => None,
        };
        let kind = match kinds {
            Some(k) if k.iter().all(|k| *k == Kind::Fixed) => Kind::Fixed,
            Some(k) if k.iter().all(|k| *k == Kind::Typed) => Kind::Typed,
            _ => Kind::Other,
        };
        self.scopes.push(Vec::new());
        self.bind_all(&l.pat, kind);
        self.visit_block(&l.body);
        self.scopes.pop();
    }

    fn visit_arm(&mut self, arm: &'ast syn::Arm) {
        self.scopes.push(Vec::new());
        self.bind_all(&arm.pat, Kind::Other);
        visit::visit_arm(self, arm);
        self.scopes.pop();
    }

    fn visit_expr_let(&mut self, l: &'ast syn::ExprLet) {
        self.visit_expr(&l.expr);
        self.bind_all(&l.pat, Kind::Other);
    }

    fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
        let args: Vec<&Expr> = call.args.iter().collect();
        self.examine_method(&call.method.to_string(), Some(&call.receiver), &args);
        visit::visit_expr_method_call(self, call);
    }

    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        if let Expr::Path(p) = strip(&call.func) {
            let names: Vec<String> = p
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect();
            if let Some(last) = names.last() {
                // `Client::query(&c, text, ..)`: the receiver comes first;
                // the wire writer's `frontend::query(text, buf)` and
                // `frontend::parse(name, text, ..)` take the text themselves.
                let wire = names.first().is_some_and(|n| n == "frontend");
                let place = if wire {
                    match last.as_str() {
                        "query" => Some(0),
                        "parse" => Some(1),
                        _ => None,
                    }
                } else if names.len() >= 2 && arity(last).is_some_and(|n| n + 1 == call.args.len())
                {
                    Some(1)
                } else {
                    None
                };
                if let Some(place) = place {
                    if let Some(text) = call.args.iter().nth(place) {
                        if !matches!(strip(text), Expr::Closure(_) | Expr::Async(_))
                            && self.kind_of(text) != Kind::Fixed
                        {
                            let shown = self.shown(text);
                            self.found.texts.push((self.here(), shown));
                        }
                    }
                }
                let path_prepares = match last.as_str() {
                    "prepare" | "prepare_cached" => call.args.len() == 2,
                    "prepare_typed" => call.args.len() == 3,
                    _ => false,
                };
                if names.len() >= 2 && path_prepares {
                    self.found.prepares.push((self.here(), last.clone()));
                }
                if names.iter().any(|n| n == "Verbatim")
                    && (last == "as_written" || last == "quoted_by_postgres")
                {
                    self.found.verbatims.push((self.here(), last.clone()));
                }
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        let name = macro_name(mac);
        if name == "macro_rules" {
            return;
        }
        match macro_args(&mac.tokens) {
            Some(args) => {
                if ["format", "write", "writeln", "format_args"].contains(&name.as_str()) {
                    self.check_format(&args);
                }
                for arg in &args {
                    match arg {
                        // `sql!("..", name = piece)`: a name of the format
                        // string, not an assignment.
                        Expr::Assign(a) if name == "sql" => self.visit_expr(&a.right),
                        other => self.visit_expr(other),
                    }
                }
            }
            None => self.scan_tokens(mac.tokens.clone()),
        }
    }
}

impl Scan<'_> {
    fn enter_function(&mut self, sig: &syn::Signature, walk: impl FnOnce(&mut Self)) {
        let saved = std::mem::take(&mut self.scopes);
        self.scopes.push(Vec::new());
        for input in &sig.inputs {
            if let syn::FnArg::Typed(t) = input {
                self.bind_type(&t.pat, &t.ty);
            }
        }
        self.function.push(sig.ident.to_string());
        walk(self);
        self.function.pop();
        self.scopes = saved;
    }
}

/// Where the source is read from: the repository, or the folder `SQL_SCAN_ROOT`
/// names (to measure another checkout; the tables below are for this one).
fn scan_root() -> std::path::PathBuf {
    std::env::var_os("SQL_SCAN_ROOT").map_or_else(root, std::path::PathBuf::from)
}

fn scan_all(files: &[(String, syn::File)]) -> BTreeMap<String, Found> {
    let mut index = Index::default();
    for (_, tree) in files {
        Indexer(&mut index).visit_file(tree);
    }
    let mut out = BTreeMap::new();
    for (shown, tree) in files {
        let mut scan = Scan {
            index: &index,
            found: Found::default(),
            function: Vec::new(),
            scopes: Vec::new(),
        };
        scan.visit_file(tree);
        out.insert(shown.clone(), scan.found);
    }
    out
}

fn scanned() -> BTreeMap<String, Found> {
    let mut paths = Vec::new();
    for folder in [
        "crates/vibe/src",
        "crates/protocol/src",
        "crates/engine/src",
    ] {
        rust_files(&scan_root().join(folder), &mut paths);
    }
    paths.sort();
    let mut files = Vec::new();
    for path in paths {
        let shown = path
            .strip_prefix(scan_root())
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/");
        let tree = syn::parse_file(&fs::read_to_string(&path).unwrap())
            .unwrap_or_else(|e| panic!("{shown}: {e}"));
        if tree
            .attrs
            .iter()
            .any(|a| test_attr(std::slice::from_ref(a)))
        {
            continue;
        }
        files.push((shown, tree));
    }
    assert!(
        files.len() > 80,
        "the source was not found: {}",
        files.len()
    );
    scan_all(&files)
}

fn tally<'a>(
    kind: &str,
    found: &BTreeMap<String, Found>,
    pick: impl Fn(&Found) -> &Vec<(String, String)>,
    allowed: &[(&'a str, &'a str, usize, &'a str)],
    exempt: &[&str],
) {
    let mut counts: BTreeMap<(String, String), usize> = BTreeMap::new();
    for (file, f) in found {
        if exempt.contains(&file.as_str()) {
            continue;
        }
        for (function, _) in pick(f) {
            *counts.entry((file.clone(), function.clone())).or_default() += 1;
        }
    }
    if std::env::var_os("SQL_LIST").is_some() {
        for ((file, function), n) in &counts {
            let what: Vec<_> = pick(&found[file])
                .iter()
                .filter(|(f, _)| f == function)
                .map(|(_, s)| s.chars().take(60).collect::<String>())
                .collect();
            eprintln!("{kind}: {file} {function} {n} {what:?}");
        }
    }
    let mut problems = Vec::new();
    for ((file, function), n) in &counts {
        let row = allowed
            .iter()
            .find(|(f, func, _, _)| f == file && func == function);
        match row {
            Some((_, _, expected, _)) if expected == n => {}
            Some((_, _, expected, _)) => problems.push(format!(
                "{kind}: {file} `{function}` has {n}, the list says {expected}"
            )),
            None => problems.push(format!("{kind}: {file} `{function}` has {n}, not allowed")),
        }
    }
    for (file, function, _, reason) in allowed {
        if !counts.contains_key(&((*file).to_owned(), (*function).to_owned())) {
            problems.push(format!(
                "{kind}: {file} `{function}` is listed ({reason}) and has none: remove the row"
            ));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn a_statement_is_a_literal_a_constant_or_a_typed_statement() {
    tally("text", &scanned(), |f| &f.texts, &TEXT_ALLOWED, &[]);
}

#[test]
fn no_format_builds_a_statement_outside_the_home() {
    tally(
        "format",
        &scanned(),
        |f| &f.formats,
        &FORMAT_ALLOWED,
        &[HOME],
    );
}

#[test]
fn no_quoting_by_hand_outside_the_home() {
    tally(
        "replace",
        &scanned(),
        |f| &f.replaces,
        &REPLACE_ALLOWED,
        &[HOME],
    );
}

#[test]
fn sql_a_person_wrote_is_made_verbatim_in_counted_places() {
    tally(
        "verbatim",
        &scanned(),
        |f| &f.verbatims,
        &VERBATIM_ALLOWED,
        &[HOME],
    );
}

/// The one home of the prepared statements: a connection's client keeps one
/// per fixed text (ADR 0038, "Prepared statements"); nothing else prepares.
const PREPARED_HOME: &str = "crates/vibe/src/platform_db/prepared.rs";

/// Where a statement is prepared outside `PREPARED_HOME`: (file, function,
/// count, reason). None: the executor's wire client for Applications'
/// databases speaks the protocol itself and does not call `prepare`.
const PREPARE_ALLOWED: [(&str, &str, usize, &str); 0] = [];

#[test]
fn nothing_prepares_a_statement_outside_the_clients_own_cache() {
    tally(
        "prepare",
        &scanned(),
        |f| &f.prepares,
        &PREPARE_ALLOWED,
        &[PREPARED_HOME],
    );
}

/// `code` with the white space around `::` gone and every other run of it one
/// space, so that `tokio_postgres` and a line break before `::Client` read as
/// one path.
fn joined(code: &str) -> String {
    let mut spaced = String::new();
    let mut gap = false;
    for c in code.chars() {
        if c.is_whitespace() {
            gap = true;
        } else {
            if gap && !spaced.is_empty() {
                spaced.push(' ');
            }
            gap = false;
            spaced.push(c);
        }
    }
    spaced.replace(" ::", "::").replace(":: ", "::")
}

/// The words of every `tokio_postgres` path in `code` (the whole path, and
/// the whole `{..}` group of an import), and, as words of their own, `*` for a
/// glob, `as` for a rename (`use tokio_postgres as pg`, `extern crate`) and
/// `self` for `{self}`: a way to name a sender that no word of the path shows.
fn tokio_postgres_words(code: &str) -> Vec<String> {
    let chars: Vec<char> = joined(code).chars().collect();
    let name: Vec<char> = "tokio_postgres".chars().collect();
    let mut words = Vec::new();
    let mut at = 0;
    while at + name.len() <= chars.len() {
        if chars[at..at + name.len()] != name[..] {
            at += 1;
            continue;
        }
        let before_is_word = at > 0 && (chars[at - 1].is_alphanumeric() || chars[at - 1] == '_');
        let mut end = at + name.len();
        if before_is_word {
            at = end;
            continue;
        }
        let mut taken = String::new();
        if chars[end..].starts_with(&[' ', 'a', 's', ' ']) {
            words.push("as".to_owned());
        }
        loop {
            if chars[end..].starts_with(&[':', ':']) {
                end += 2;
                taken.push(' ');
                if chars.get(end) == Some(&'{') {
                    let mut depth = 0;
                    while let Some(c) = chars.get(end) {
                        match c {
                            '{' => depth += 1,
                            '}' => depth -= 1,
                            _ => {}
                        }
                        taken.push(*c);
                        end += 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    break;
                }
                if chars.get(end) == Some(&'*') {
                    words.push("*".to_owned());
                }
                while chars
                    .get(end)
                    .is_some_and(|c| c.is_alphanumeric() || *c == '_')
                {
                    taken.push(chars[end]);
                    end += 1;
                }
            } else {
                break;
            }
        }
        if taken.contains('*') {
            words.push("*".to_owned());
        }
        words.extend(
            taken
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .filter(|w| !w.is_empty())
                .map(str::to_owned),
        );
        at = end.max(at + 1);
    }
    // A rename of the crate: `use tokio_postgres as pg` and `extern crate`.
    let text = joined(code);
    if text.contains("extern crate tokio_postgres") {
        words.push("as".to_owned());
    }
    words
}

/// What only `prepared.rs` may name of `tokio_postgres`: the types that send
/// a statement. A function elsewhere that takes one of them would send a
/// fixed text unprepared (a `&Client` of the wrapper coerces to it).
const SENDERS: [&str; 7] = [
    "Client",
    "Transaction",
    "TransactionBuilder",
    "GenericClient",
    "*",
    "as",
    "self",
];

#[test]
fn nothing_outside_the_clients_home_names_a_tokio_postgres_sender() {
    let mut files = Vec::new();
    for folder in [
        "crates/vibe/src",
        "crates/protocol/src",
        "crates/engine/src",
    ] {
        rust_files(&scan_root().join(folder), &mut files);
    }
    let mut problems = Vec::new();
    for file in files {
        let shown = file
            .strip_prefix(scan_root())
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/");
        if shown == PREPARED_HOME {
            continue;
        }
        let code = support::code_of(&fs::read_to_string(&file).unwrap());
        for word in tokio_postgres_words(&code) {
            if SENDERS.contains(&word.as_str()) {
                problems.push(format!(
                    "{shown} names `tokio_postgres` as `{word}` (a sender, or a way to name one)"
                ));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

#[test]
fn a_tokio_postgres_sender_is_found_by_any_spelling() {
    let found = |code: &str| {
        tokio_postgres_words(code)
            .into_iter()
            .filter(|w| SENDERS.contains(&w.as_str()))
            .count()
    };
    assert_eq!(found("use tokio_postgres::Client;"), 1);
    assert_eq!(
        // The sender and its rename are two findings.
        found("use tokio_postgres::{Config, Row, Transaction as T};"),
        2
    );
    assert_eq!(found("fn a(c: &tokio_postgres::Client) {}"), 1);
    assert_eq!(found("use tokio_postgres::{GenericClient, Client};"), 2);
    assert_eq!(
        found("use tokio_postgres::{Config, NoTls}; use tokio_postgres::Row;"),
        0
    );
    assert_eq!(found("use tokio_postgres::types::{Json, Type};"), 0);
    // The four ways round the names.
    assert_eq!(
        found("use tokio_postgres as pg; fn a(c: &pg::Client) {}"),
        1
    );
    assert_eq!(found("use tokio_postgres::*;"), 1);
    assert_eq!(found("use tokio_postgres::{*, Row};"), 1);
    assert_eq!(found("use tokio_postgres::{self as pg};"), 2);
    assert_eq!(found("extern crate tokio_postgres as pg;"), 2); // the rename, twice found
    assert_eq!(found("fn a(c: &tokio_postgres\n    ::Client) {}"), 1);
    assert_eq!(
        found("fn a(c: &tokio_postgres::\n    Transaction<'_>) {}"),
        1
    );
}

/// A leaked allocation is an unbounded pool of its own (rule 3): nothing in
/// the program leaks (a test that needs a `&'static str` may, in its test
/// module, which this does not read).
#[test]
fn the_program_leaks_nothing() {
    let mut files = Vec::new();
    for folder in [
        "crates/vibe/src",
        "crates/protocol/src",
        "crates/engine/src",
    ] {
        rust_files(&scan_root().join(folder), &mut files);
    }
    let mut problems = Vec::new();
    for file in files {
        let shown = file
            .strip_prefix(scan_root())
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/");
        let code = support::code_of(&fs::read_to_string(&file).unwrap());
        if leaks(&code) {
            problems.push(format!("{shown} leaks an allocation"));
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

fn leaks(code: &str) -> bool {
    code.contains(".leak()") || code.contains("::leak(")
}

#[test]
fn a_leak_is_found_by_any_spelling() {
    assert!(leaks("let t: &'static str = Box::leak(s.into());"));
    assert!(leaks("let t = String::leak(s);"));
    assert!(leaks("let t = s.into_boxed_str().leak();"));
    assert!(!leaks("let t = leaked_total();"));
}

#[test]
fn a_prepare_of_any_spelling_is_found() {
    let found = scan_sample(
        r#"
        async fn a(c: &C) {
            c.prepare("SELECT 1").await;
            c.prepare_typed("SELECT 1", &[]).await;
            c.prepare_cached("SELECT 1").await;
            Client::prepare(&c, "SELECT 1").await;
            c.prepare(1, 2, 3, 4);
            c.prepare();
        }
        "#,
    );
    assert_eq!(found.prepares.len(), 4, "{:?}", found.prepares);
}

/// What only `sql.rs` may name: the crate's own quoting, and the functions
/// `sql!` expands to (a `Statement` made from a `String` by hand would be a
/// way round the macro).
#[test]
fn only_the_home_names_the_quoting_and_the_macros_inside() {
    let mut files = Vec::new();
    for folder in [
        "crates/vibe/src",
        "crates/protocol/src",
        "crates/engine/src",
    ] {
        rust_files(&scan_root().join(folder), &mut files);
    }
    let mut problems = Vec::new();
    for file in files {
        let shown = file
            .strip_prefix(scan_root())
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/");
        if shown == HOME {
            continue;
        }
        let code = support::code_of(&fs::read_to_string(&file).unwrap());
        for word in ["escape_identifier", "escape_literal", "__made", "__shown"] {
            // `platform_db/mod.rs` re-exports what the macro reaches by path.
            let reexport = shown == "crates/vibe/src/platform_db/mod.rs" && word == "__shown";
            if code.contains(word) && !reexport {
                problems.push(format!("{shown} names `{word}`"));
            }
        }
    }
    assert!(problems.is_empty(), "{}", problems.join("\n"));
}

fn scan_sample(source: &str) -> Found {
    let tree = syn::parse_file(source).unwrap();
    let files = [("sample.rs".to_owned(), tree)];
    scan_all(&files).remove("sample.rs").unwrap()
}

#[test]
fn a_statement_is_read_as_rust_scopes_it() {
    let found = scan_sample(
        r#"
        const GOOD: &str = concat!("SELECT ", rfc3339!("x"));
        const BAD: &str = other();
        fn typed() -> Statement { todo() }
        struct Held { fixed: &'static str, built: String, made: Statement }
        fn a(c: &C, t: &str, fixed: &'static str, st: &Statement, h: &Held) {
            c.query("SELECT 1", &[]);
            c.query(concat!("SELECT ", rfc3339!("x"), ENTRY_COLUMNS!()), &[]);
            c.query(GOOD, &[]);
            c.query(fixed, &[]);
            let own = "SELECT 2";
            c.query(own, &[]);
            for each in ["SELECT 3", "SELECT 4"] { c.execute(each, &[]); }
            c.batch_execute(st.sql());
            c.batch_execute(sql!("X").sql());
            c.batch_execute(Statement::of(&x).sql());
            c.batch_execute(typed().sql());
            c.batch_execute(h.made.sql());
            c.batch_execute(h.fixed);
            let kept = sql!("Y");
            c.batch_execute(kept.sql());
            tokio::select! { r = held.run(Verbatim::as_written(t).sql(), &p, v, d) => 2 }
            pool.run(async |client| {});
            c.query(BAD, &[]);                     // 1: a const that is not a literal
            c.query(UNKNOWN, &[]);                 // 2: never declared, upper case is not enough
            c.query(concat!("S", WHATEVER!()), &[]); // 3: a macro not named
            let own = t;
            c.query(own, &[]);                     // 4: shadowed
            let mut q = "SELECT 3";
            q = t;
            c.query(q, &[]);                       // 5: assigned
            { let inner = "SELECT 4"; }
            c.query(inner, &[]);                   // 6: out of scope
            c.batch_execute(t.sql());              // 7: `.sql()` of a text
            c.batch_execute(other().sql());        // 8: of any call
            c.batch_execute(h.built.sql());        // 9: of a field of another type
            c.simple_query(&format!("DROP TABLE {t}")); // 10 (and a format)
            c.query_typed(t, &[]);                 // 11
            c.prepare(t);                          // 12
            Client::query(&c, t, &[]);             // 13: a path call
            tokio::select! { biased; _ = x => 1, r = held.run(t, &p, v, d) => 2 } // 14
            held.run(a, b, c, d);                  // 15: four arguments
            let b = match z { Some(s) => s, None => "" };
            c.query(b, &[]);                       // 16
            if let Some(fixed) = t { c.query(fixed, &[]); } // 17: shadowed by a pattern
        }
        "#,
    );
    assert_eq!(found.texts.len(), 17, "{:?}", found.texts);
    assert_eq!(found.formats.len(), 1, "{:?}", found.formats);
    assert_eq!(found.verbatims.len(), 1, "{:?}", found.verbatims);
}

#[test]
fn a_sender_in_a_macro_that_does_not_read_is_found_or_a_row() {
    let found = scan_sample(
        r#"
        fn a(c: &C, t: &str) {
            tokio::select! { x = c.query_opt(t, &[]) => x, y = c.batch_execute(!!) => y }
        }
        "#,
    );
    // The first is read by tokens and is not a literal; the second's
    // arguments are not an expression.
    assert_eq!(found.texts.len(), 2, "{:?}", found.texts);
}

#[test]
fn what_reads_as_a_statement() {
    for text in [
        "select 1",
        "  /* c */ (SELECT 1)",
        "-- x\nDELETE FROM t",
        "{verb} ROLE {r}",
        "a;DROP x",
        "truncate t",
        "VACUUM",
        "Do $$ x",
        "begin",
        "{x} from y",
        "SHOW search_path",
        "EXPLAIN SELECT 1",
        "release s",
        "lock table x",
    ] {
        assert!(statement_like(text), "{text:?}");
    }
    for text in [
        "a statement of the kind {kind} is not allowed: SELECT, INSERT",
        "relation {} does not exist",
        "you hold no Grant on {name}",
        "{name} is fine",
        "{{ROLE}}",
        "",
    ] {
        assert!(!statement_like(text), "{text:?}");
    }
}

#[test]
fn text_built_by_operators_and_quoting_by_hand_are_found() {
    let found = scan_sample(
        r#"
        fn a(t: &str, mut s: String) {
            let _ = String::new() + "SELECT 1";
            s += "DELETE FROM t";
            let _ = ["SELECT ", t].concat();
            let _ = ["DROP ", "x"].join(" ");
            s.push_str("ALTER TABLE x");
            let _ = format!(concat!("ALTER ", "ROLE {}"), t);
            let _ = write!(s, "{verb} ROLE {}", t);
            let _ = format!("it is a SELECT, an INSERT or a DELETE: {t}");
            let _ = t.replace('"', "x");
            let _ = t.replace("'", "''");
            let _ = t.replace('a', "b");
            let _ = Verbatim::as_written(t);
            let _ = Verbatim::quoted_by_postgres(t);
            let _ = Other::as_written(t);
        }
        #[cfg(test)]
        mod tests { fn b(c: &C) { c.batch_execute(&format!("SET x")); } }
        "#,
    );
    assert_eq!(found.formats.len(), 7, "{:?}", found.formats);
    assert_eq!(found.replaces.len(), 2);
    assert_eq!(found.verbatims.len(), 2);
    assert!(found.texts.is_empty(), "{:?}", found.texts);
}

/// The migration write transaction has one exit that commits. Check its
/// owner here. The real database tests establish what was verified before
/// that owner was created.
#[derive(Default)]
struct MigrationRun {
    ready_types: usize,
    commits: usize,
    outside: usize,
    detached: usize,
    ready_impl: bool,
    owned: bool,
}

impl MigrationRun {
    fn commit(&mut self) {
        self.commits += 1;
        if !self.owned {
            self.outside += 1;
        }
    }

    fn gated(&self) -> bool {
        self.ready_types == 1 && self.commits == 1 && self.outside == 0
    }
}

impl<'ast> Visit<'ast> for MigrationRun {
    fn visit_item_struct(&mut self, item: &'ast syn::ItemStruct) {
        let local = match &item.vis {
            syn::Visibility::Inherited => true,
            syn::Visibility::Restricted(v) => v.path.is_ident("super") || v.path.is_ident("self"),
            syn::Visibility::Public(_) => false,
        };
        if item.ident == "ReadyToCommit"
            && local
            && !item.fields.is_empty()
            && item
                .fields
                .iter()
                .all(|f| matches!(f.vis, syn::Visibility::Inherited))
        {
            self.ready_types += 1;
        }
    }

    fn visit_item_mod(&mut self, item: &'ast syn::ItemMod) {
        if !test_attr(&item.attrs) {
            visit::visit_item_mod(self, item);
        }
    }

    fn visit_item_impl(&mut self, item: &'ast syn::ItemImpl) {
        let previous = self.ready_impl;
        self.ready_impl = matches!(&*item.self_ty, Type::Path(ty)
            if ty.path.segments.last().is_some_and(|s| s.ident == "ReadyToCommit"));
        visit::visit_item_impl(self, item);
        self.ready_impl = previous;
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        let previous = self.owned;
        self.owned = self.ready_impl
            && item.sig.inputs.len() == 1
            && item
                .sig
                .receiver()
                .is_some_and(|r| r.reference.is_none() && r.colon_token.is_none());
        visit::visit_impl_item_fn(self, item);
        self.owned = previous;
    }

    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        let previous = self.owned;
        self.owned = false;
        if !test_attr(&item.attrs) {
            visit::visit_item_fn(self, item);
        }
        self.owned = previous;
    }

    fn visit_expr_method_call(&mut self, call: &'ast ExprMethodCall) {
        if call.method == "commit" {
            self.commit();
        }
        visit::visit_expr_method_call(self, call);
    }

    fn visit_use_rename(&mut self, import: &'ast syn::UseRename) {
        if import.ident == "spawn_blocking" {
            self.detached += 1;
        }
    }

    fn visit_expr_call(&mut self, call: &'ast ExprCall) {
        if let Expr::Path(p) = strip(&call.func)
            && let Some(last) = p.path.segments.last()
        {
            if last.ident == "commit" {
                self.commit();
            }
            // A JoinSet owns its blocking work. A free spawn returns a
            // handle that can silently detach when the deadline expires.
            if last.ident == "spawn_blocking"
                && !p.path.segments.iter().any(|s| s.ident == "JoinSet")
            {
                self.detached += 1;
            }
        }
        visit::visit_expr_call(self, call);
    }

    fn visit_lit_str(&mut self, text: &'ast syn::LitStr) {
        if text
            .value()
            .trim()
            .trim_end_matches(';')
            .eq_ignore_ascii_case("COMMIT")
        {
            self.commit();
        }
    }
}

fn migration_run() -> MigrationRun {
    let folder = scan_root().join("crates/vibe/src/own_db/migrate");
    let mut files = vec![folder.with_extension("rs")];
    if folder.is_dir() {
        rust_files(&folder, &mut files);
    }
    let mut run = MigrationRun::default();
    for path in files {
        let tree = syn::parse_file(&fs::read_to_string(path).unwrap()).unwrap();
        run.visit_file(&tree);
    }
    run
}

#[test]
fn only_the_owned_verified_migration_can_commit() {
    let run = migration_run();
    assert!(
        run.gated(),
        "expected one private ReadyToCommit and one migration write transaction commit in a method taking only self. Found {} types, {} commits, {} outside that owner",
        run.ready_types,
        run.commits,
        run.outside
    );
}

#[test]
fn a_timed_out_migration_parser_cannot_detach() {
    assert_eq!(
        migration_run().detached,
        0,
        "give blocking migration parsing a bounded owner such as a JoinSet"
    );
}

#[test]
fn migration_gates_recognize_a_borrowed_stage_and_a_second_commit() {
    let scan = |text: &str| {
        let mut run = MigrationRun::default();
        run.visit_file(&syn::parse_file(text).unwrap());
        run
    };
    let owned = "pub(super) struct ReadyToCommit(Tx);
        impl ReadyToCommit { fn finish(self) { self.0.commit(); } }
        fn parse() { tasks.spawn_blocking(parse_plan); }";
    assert!(scan(owned).gated());
    assert_eq!(scan(owned).detached, 0);
    assert!(!scan(&owned.replace("pub(super)", "pub(crate)")).gated());
    assert!(!scan(&owned.replace("finish(self)", "finish(&self)")).gated());
    assert!(!scan(&owned.replace("finish(self)", "finish(self, other: Tx)")).gated());
    for bypass in [
        "tx.commit()",
        "Transaction::commit(tx)",
        r#"sql("COMMIT;")"#,
    ] {
        assert!(!scan(&format!("{owned} fn bypass() {{ {bypass}; }}")).gated());
    }
    assert_eq!(
        scan("fn parse() { tokio::task::spawn_blocking(parse_plan); }").detached,
        1
    );
    assert_eq!(
        scan("use tokio::task::spawn_blocking as parse;").detached,
        1
    );
}
