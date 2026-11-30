//! A state a caller picks is an enum (AGENTS.md, the rule on states said by a
//! bool): this reads the program's Rust as a tree (`syn`, `cfg(test)` skipped
//! by its attribute) and fails on
//!
//! - a function (free, method or trait method) with a `bool` parameter, or a
//!   signature that holds `(bool, bool)` or more;
//! - `Option<bool>` in a signature or in a field of a struct that is not a
//!   serde type;
//! - a struct that is not a serde type with two or more `bool` fields.
//!
//! A `bool` that is returned is a predicate and is not read. Not read either:
//! `fn visit_bool` (serde's visitor, whose signature is forced), a struct that
//! derives `Serialize` or `Deserialize` (its members are the wire's), and a
//! file that is a `#[cfg(test)]` module of its own (`routes_tests.rs`).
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

use std::collections::BTreeMap;
use std::fs;

use syn::visit::{self, Visit};
use syn::{
    Attribute, FnArg, ImplItem, Item, ItemStruct, Meta, Signature, Token, TraitItem, Type,
    punctuated::Punctuated,
};

mod support;
use support::{root, rust_files};

/// The three things this holds, for one file: the name of each hit.
#[derive(Debug, Default, PartialEq)]
struct Hits {
    /// `fn name(param)`: a `bool` parameter, or `(bool, ..)` in the signature.
    params: Vec<String>,
    /// `fn name` or `Struct.field`: an `Option<bool>`.
    options: Vec<String>,
    /// `Struct`: two or more `bool` fields.
    structs: Vec<String>,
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

/// `test`, or an `all(..)` that has it.
fn test_only(meta: &Meta) -> bool {
    match meta {
        Meta::Path(p) => p.is_ident("test"),
        Meta::List(l) if l.path.is_ident("all") => l
            .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            .is_ok_and(|inner| inner.iter().any(test_only)),
        _ => false,
    }
}

/// A struct that is read or written as serde: its members are a contract.
fn is_serde(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        attr.path().is_ident("derive")
            && attr
                .parse_args_with(Punctuated::<syn::Path, Token![,]>::parse_terminated)
                .is_ok_and(|paths| {
                    paths.iter().any(|p| {
                        p.segments
                            .last()
                            .is_some_and(|s| s.ident == "Serialize" || s.ident == "Deserialize")
                    })
                })
    })
}

fn is_bool(ty: &Type) -> bool {
    match ty {
        Type::Path(p) => p.qself.is_none() && p.path.is_ident("bool"),
        Type::Reference(r) => is_bool(&r.elem),
        Type::Paren(p) => is_bool(&p.elem),
        Type::Group(g) => is_bool(&g.elem),
        _ => false,
    }
}

/// `Option<bool>`, however spelled, also inside another type.
fn has_option_bool(ty: &Type) -> bool {
    struct Find(bool);
    impl<'ast> Visit<'ast> for Find {
        fn visit_type_path(&mut self, p: &'ast syn::TypePath) {
            if let Some(last) = p.path.segments.last() {
                if last.ident == "Option" {
                    if let syn::PathArguments::AngleBracketed(a) = &last.arguments {
                        for arg in &a.args {
                            if let syn::GenericArgument::Type(t) = arg {
                                if is_bool(t) {
                                    self.0 = true;
                                }
                            }
                        }
                    }
                }
            }
            visit::visit_type_path(self, p);
        }
    }
    let mut find = Find(false);
    find.visit_type(ty);
    find.0
}

/// A tuple of two or more `bool`, anywhere in `ty`.
fn has_bool_tuple(ty: &Type) -> bool {
    struct Find(bool);
    impl<'ast> Visit<'ast> for Find {
        fn visit_type_tuple(&mut self, t: &'ast syn::TypeTuple) {
            if t.elems.iter().filter(|e| is_bool(e)).count() >= 2 {
                self.0 = true;
            }
            visit::visit_type_tuple(self, t);
        }
    }
    let mut find = Find(false);
    find.visit_type(ty);
    find.0
}

#[derive(Default)]
struct Scan {
    hits: Hits,
}

impl Scan {
    fn signature(&mut self, sig: &Signature) {
        let name = sig.ident.to_string();
        if name == "visit_bool" {
            return;
        }
        let mut option = false;
        for input in &sig.inputs {
            if let FnArg::Typed(t) = input {
                let param = match &*t.pat {
                    syn::Pat::Ident(i) => i.ident.to_string(),
                    _ => "_".to_owned(),
                };
                if is_bool(&t.ty) || has_bool_tuple(&t.ty) {
                    self.hits.params.push(format!("{name}({param})"));
                }
                option |= has_option_bool(&t.ty);
            }
        }
        if let syn::ReturnType::Type(_, ty) = &sig.output {
            if has_bool_tuple(ty) {
                self.hits.params.push(format!("{name}(-> tuple)"));
            }
            option |= has_option_bool(ty);
        }
        if option {
            self.hits.options.push(name);
        }
    }

    fn structure(&mut self, s: &ItemStruct) {
        if is_serde(&s.attrs) {
            return;
        }
        let name = s.ident.to_string();
        let mut bools = 0;
        for (i, field) in s.fields.iter().enumerate() {
            if is_bool(&field.ty) {
                bools += 1;
            }
            if has_option_bool(&field.ty) {
                let field = field
                    .ident
                    .as_ref()
                    .map_or_else(|| i.to_string(), ToString::to_string);
                self.hits.options.push(format!("{name}.{field}"));
            }
        }
        if bools >= 2 {
            self.hits.structs.push(name);
        }
    }
}

impl<'ast> Visit<'ast> for Scan {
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
        if let Item::Struct(s) = item {
            self.structure(s);
        }
        visit::visit_item(self, item);
    }
    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        self.signature(&f.sig);
        visit::visit_item_fn(self, f);
    }
    fn visit_impl_item(&mut self, item: &'ast ImplItem) {
        if let ImplItem::Fn(f) = item {
            if is_test(&f.attrs) {
                return;
            }
            self.signature(&f.sig);
        }
        visit::visit_impl_item(self, item);
    }
    fn visit_trait_item(&mut self, item: &'ast TraitItem) {
        if let TraitItem::Fn(f) = item {
            if is_test(&f.attrs) {
                return;
            }
            self.signature(&f.sig);
        }
        visit::visit_trait_item(self, item);
    }
}

fn hits_of(source: &str) -> Hits {
    let file = syn::parse_file(source).expect("a file of the program parses");
    let mut scan = Scan::default();
    scan.visit_file(&file);
    scan.hits
}

/// Whether `shown` (a path from the repository's root) is a file of tests
/// (`<name>_tests.rs`) that its parent declares with `#[cfg(test)]`; one that
/// is not so declared is read like any other file.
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

/// Every non-test file of the program with what it holds.
fn all() -> BTreeMap<String, Hits> {
    let mut files = Vec::new();
    for folder in ["crates/vibe/src", "crates/authz/src"] {
        rust_files(&root().join(folder), &mut files);
    }
    files.sort();
    let mut out = BTreeMap::new();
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
        let text = fs::read_to_string(&file).unwrap();
        out.insert(shown, hits_of(&text));
    }
    assert!(out.len() > 80, "the source was not found: {}", out.len());
    out
}

/// Checks the counts of a file against `allowed`, both ways: more than
/// allowed fails, fewer fails until the number is lowered.
fn hold(what: &str, found: &BTreeMap<String, Vec<String>>, allowed: &[(&str, usize, &str)]) {
    let mut wrong = Vec::new();
    for (file, names) in found {
        let may = allowed
            .iter()
            .find(|(f, _, _)| f == file)
            .map_or(0, |(_, n, _)| *n);
        if names.len() > may {
            wrong.push(format!(
                "{file} has {} of {what}, {may} allowed: {}. Make the state an enum whose \
                 variants say it.",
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
    all()
        .into_iter()
        .filter(|(_, h)| !pick(h).is_empty())
        .map(|(f, h)| {
            let v = pick(&h).clone();
            (f, v)
        })
        .collect()
}

/// A file, how many, and why. Each row is one thing left, and is removed
/// (the number lowered) with the thing it waits for.
const TOOL: &str =
    "tool/** is not migrated yet (another effort edits it): classify and convert then";
const RUNNER: &str = "called by a file after #100 (the work on a process per Application owns it): the bool crosses that boundary; convert with it";

const PARAMS: &[(&str, usize, &str)] = &[
    (
        "crates/vibe/src/app_logs.rs",
        1,
        "`Collected::printed(.., loading)` is called by runner/mod.rs, which is after #100; converted to `Phase` on entry",
    ),
    ("crates/vibe/src/engine/host.rs", 1, RUNNER),
    (
        "crates/vibe/src/executor/mod.rs",
        1,
        "`Held::end(commit)` is called by tool/local/rows.rs (not migrated yet); a wrapper of `Held::finish(Finish)`, removed with that caller",
    ),
    (
        "crates/vibe/src/gateway/mod.rs",
        5,
        "the `Gateway` trait (`operate`, `fetch`: the declaration and `PlatformGateway`'s impl, four) is called by runner/host.rs with a `bool` (after #100), and `Activity::of` is the one conversion; both go when the runner passes an `Activity`",
    ),
    (
        "crates/vibe/src/own_db/mod.rs",
        1,
        "`pool_or_problem(.., write)` is called by tool/local/rows.rs (not migrated yet); a wrapper of `pool_for(.., Level)`, removed with that caller",
    ),
    (
        "crates/vibe/src/percent.rs",
        1,
        "`decode(.., form)` is called by tool/local/page.rs and tool/local/dev.rs (not migrated yet); a wrapper of `decode_with(.., Plus)`, removed with them",
    ),
    ("crates/vibe/src/runner/host.rs", 3, RUNNER),
    ("crates/vibe/src/tool/admin.rs", 1, TOOL),
    ("crates/vibe/src/tool/browser.rs", 1, TOOL),
    ("crates/vibe/src/tool/data_loss.rs", 1, TOOL),
    ("crates/vibe/src/tool/deploy.rs", 4, TOOL),
    ("crates/vibe/src/tool/drizzle.rs", 1, TOOL),
    ("crates/vibe/src/tool/generate.rs", 2, TOOL),
    ("crates/vibe/src/tool/local/dev.rs", 1, TOOL),
    ("crates/vibe/src/tool/local/mod.rs", 1, TOOL),
    ("crates/vibe/src/tool/local/page.rs", 1, TOOL),
    ("crates/vibe/src/tool/local/run.rs", 4, TOOL),
    ("crates/vibe/src/tool/local/standins.rs", 2, TOOL),
    ("crates/vibe/src/tool/logs.rs", 1, TOOL),
    ("crates/vibe/src/tool/mod.rs", 1, TOOL),
    ("crates/vibe/src/tool/pull.rs", 4, TOOL),
];

const OPTIONS: &[(&str, usize, &str)] = &[];

const STRUCTS: &[(&str, usize, &str)] = &[
    (
        "crates/authz/src/lib.rs",
        1,
        "`Question`: the facts the Authorization decision is asked, each independent (a request in flight, the own database, the Resource registered) and read by a pure function whose table is tested over all combinations",
    ),
    (
        "crates/vibe/src/api/extract.rs",
        1,
        "`ApiRoute`: builder switches (`small` body bound, `refusing` its own refusal), independent and not a state",
    ),
    (
        "crates/vibe/src/hosts.rs",
        1,
        "`Live`: what is connected (OIDC) and what is served (the Dashboard), two independent facts of the start",
    ),
    (
        "crates/vibe/src/outbound/mod.rs",
        1,
        "`Itself { bare, local }` is built as a struct literal by main.rs and tool/local/run.rs (after #100, tool/**); callers inside the program read `Itself::list_of`",
    ),
    (
        "crates/vibe/src/own_db/known.rs",
        1,
        "`Facts`: the columns of one row the platform database answers (a role is the platform's, owns the database, can log in), each independent",
    ),
    (
        "crates/vibe/src/page_routes.rs",
        1,
        "`PageRoute`: which methods the builder was given (`reads`, `posts`), a set of independent members",
    ),
    (
        "crates/vibe/src/resources/check.rs",
        1,
        "`Probed`: the probe's answer, one independent boolean a warning each",
    ),
    ("crates/vibe/src/runner/host.rs", 1, RUNNER),
    (
        "crates/vibe/src/structure/definition.rs",
        1,
        "`Written { uses_sql, uses_custom }`: which imports the text written needs, two independent facts",
    ),
    ("crates/vibe/src/tool/admin.rs", 1, TOOL),
    ("crates/vibe/src/tool/generate.rs", 1, TOOL),
    ("crates/vibe/src/tool/local/rows.rs", 1, TOOL),
];

#[test]
fn a_bool_parameter_is_an_enum() {
    hold("a bool parameter", &pick(|h| &h.params), PARAMS);
}

#[test]
fn an_option_bool_is_an_enum() {
    hold("an Option<bool>", &pick(|h| &h.options), OPTIONS);
}

#[test]
fn bool_fields_that_are_one_state_are_an_enum() {
    hold(
        "structs with two bool fields",
        &pick(|h| &h.structs),
        STRUCTS,
    );
}

#[test]
fn the_reader_sees_what_it_should() {
    let h = hits_of(
        "fn a(x: bool) {}\n\
         fn b(x: &bool, y: u8) {}\n\
         fn c() -> bool { true }\n\
         fn d(x: Option<bool>) {}\n\
         fn e() -> (bool, bool) { (true, true) }\n\
         struct S { a: bool, b: bool }\n\
         struct T { a: bool, b: u8, c: Option<bool> }\n\
         #[derive(Serialize)] struct W { a: bool, b: bool, c: Option<bool> }\n\
         impl S { fn m(&self, f: bool) {} }\n\
         trait Tr { fn t(&self, f: bool); }\n\
         #[cfg(test)] mod tests { fn z(x: bool) {} }\n\
         #[test] fn y(x: bool) {}\n\
         impl V { fn visit_bool(self, v: bool) {} }\n",
    );
    assert_eq!(h.params, ["a(x)", "b(x)", "e(-> tuple)", "m(f)", "t(f)"]);
    assert_eq!(h.options, ["d", "T.c"]);
    assert_eq!(h.structs, ["S"]);
}
