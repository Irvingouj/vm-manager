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

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use syn::visit::{self, Visit};
use syn::{
    Attribute, FnArg, ImplItem, Item, Meta, Signature, Token, TraitItem, Type,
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

/// The names `type X = bool;` (also of another such name) gives to `bool`, in
/// the whole program: a `bool` by another name is a `bool`.
type Aliases = BTreeSet<String>;

fn is_bool(ty: &Type, aliases: &Aliases) -> bool {
    match ty {
        Type::Path(p) => {
            p.qself.is_none()
                && p.path
                    .get_ident()
                    .is_some_and(|i| i == "bool" || aliases.contains(&i.to_string()))
        }
        Type::Reference(r) => is_bool(&r.elem, aliases),
        Type::Paren(p) => is_bool(&p.elem, aliases),
        Type::Group(g) => is_bool(&g.elem, aliases),
        _ => false,
    }
}

/// What `ty` holds of `bool`, anywhere in it: a `bool` itself, in a tuple, a
/// generic argument, a slice, an array, a pointer to a function, a bound
/// (`impl Fn(bool)`, `impl Into<bool>`, `Box<dyn Fn(bool)>`).
#[derive(Default)]
struct Held {
    /// A `bool` anywhere.
    any: bool,
    /// `Option<bool>`.
    option: bool,
    /// A tuple of two or more `bool`.
    tuple: bool,
}

fn held_by(ty: &Type, aliases: &Aliases) -> Held {
    struct Find<'a>(Held, &'a Aliases);
    impl<'ast> Visit<'ast> for Find<'_> {
        fn visit_type(&mut self, t: &'ast Type) {
            if is_bool(t, self.1) {
                self.0.any = true;
            }
            visit::visit_type(self, t);
        }
        fn visit_type_path(&mut self, p: &'ast syn::TypePath) {
            if let Some(last) = p.path.segments.last() {
                if last.ident == "Option" {
                    if let syn::PathArguments::AngleBracketed(a) = &last.arguments {
                        for arg in &a.args {
                            if let syn::GenericArgument::Type(t) = arg {
                                if is_bool(t, self.1) {
                                    self.0.option = true;
                                }
                            }
                        }
                    }
                }
            }
            visit::visit_type_path(self, p);
        }
        fn visit_type_tuple(&mut self, t: &'ast syn::TypeTuple) {
            if t.elems.iter().filter(|e| is_bool(e, self.1)).count() >= 2 {
                self.0.tuple = true;
            }
            visit::visit_type_tuple(self, t);
        }
    }
    let mut find = Find(Held::default(), aliases);
    find.visit_type(ty);
    find.0
}

/// A `#[serde(skip..)]` on a field: it is not on the wire, so the wire's
/// contract does not hold it.
fn serde_skipped(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("serde")
            && a.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
                .is_ok_and(|metas| {
                    metas.iter().any(|m| {
                        m.path().is_ident("skip")
                            || m.path().is_ident("skip_serializing")
                            || m.path().is_ident("skip_deserializing")
                    })
                })
    })
}

/// Finds the type aliases of `bool` in `file`, with those already known.
fn alias_names(file: &syn::File, known: &mut Aliases) {
    struct Find<'a>(&'a mut Aliases);
    impl<'ast> Visit<'ast> for Find<'_> {
        fn visit_item_type(&mut self, t: &'ast syn::ItemType) {
            if is_bool(&t.ty, self.0) {
                self.0.insert(t.ident.to_string());
            }
        }
    }
    Find(known).visit_file(file);
}

struct Scan<'a> {
    hits: Hits,
    aliases: &'a Aliases,
}

impl Scan<'_> {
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
                let held = held_by(&t.ty, self.aliases);
                if (held.any && !held.option) || held.tuple {
                    self.hits.params.push(format!("{name}({param})"));
                }
                option |= held.option;
            }
        }
        // A `const X: bool` generic, and a bound that holds a `bool`
        // (`T: Into<bool>`, also in a `where`).
        for generic in &sig.generics.params {
            match generic {
                syn::GenericParam::Const(c) if is_bool(&c.ty, self.aliases) => {
                    self.hits.params.push(format!("{name}(<{}>)", c.ident));
                }
                syn::GenericParam::Type(t) => {
                    for bound in &t.bounds {
                        if bound_has_bool(bound, self.aliases) {
                            self.hits.params.push(format!("{name}(<{}>)", t.ident));
                        }
                    }
                }
                _ => {}
            }
        }
        if let Some(clause) = &sig.generics.where_clause {
            for predicate in &clause.predicates {
                if let syn::WherePredicate::Type(p) = predicate {
                    if p.bounds.iter().any(|b| bound_has_bool(b, self.aliases)) {
                        self.hits.params.push(format!("{name}(where)"));
                    }
                }
            }
        }
        if let syn::ReturnType::Type(_, ty) = &sig.output {
            let held = held_by(ty, self.aliases);
            if held.tuple {
                self.hits.params.push(format!("{name}(-> tuple)"));
            }
            option |= held.option;
        }
        if option {
            self.hits.options.push(name);
        }
    }

    /// A `const X: bool` generic of a type: a state said by a bool.
    fn const_bools(&mut self, owner: &str, generics: &syn::Generics) {
        for generic in &generics.params {
            if let syn::GenericParam::Const(c) = generic {
                if is_bool(&c.ty, self.aliases) {
                    self.hits.structs.push(format!("{owner}<{}>", c.ident));
                }
            }
        }
    }

    /// The members of a struct or of one variant: `owner` is its name.
    /// A serde type's members are the wire's, but a `#[serde(skip)]` one is
    /// not on it.
    fn members(&mut self, owner: &str, attrs: &[Attribute], fields: &syn::Fields) {
        let serde = is_serde(attrs);
        let mut bools = 0;
        for (i, field) in fields.iter().enumerate() {
            if serde && !serde_skipped(&field.attrs) {
                continue;
            }
            let held = held_by(&field.ty, self.aliases);
            if is_bool(&field.ty, self.aliases) {
                bools += 1;
            }
            let at = field
                .ident
                .as_ref()
                .map_or_else(|| i.to_string(), ToString::to_string);
            if held.option {
                self.hits.options.push(format!("{owner}.{at}"));
            }
            if held.tuple {
                self.hits.structs.push(format!("{owner}.{at}"));
            }
        }
        if bools >= 2 {
            self.hits.structs.push(owner.to_owned());
        }
    }
}

fn bound_has_bool(bound: &syn::TypeParamBound, aliases: &Aliases) -> bool {
    struct Find<'a>(bool, &'a Aliases);
    impl<'ast> Visit<'ast> for Find<'_> {
        fn visit_type(&mut self, t: &'ast Type) {
            if is_bool(t, self.1) {
                self.0 = true;
            }
            visit::visit_type(self, t);
        }
    }
    let mut find = Find(false, aliases);
    find.visit_type_param_bound(bound);
    find.0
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
            Item::Struct(s) => {
                self.const_bools(&s.ident.to_string(), &s.generics);
                self.members(&s.ident.to_string(), &s.attrs, &s.fields);
            }
            Item::Enum(e) => {
                self.const_bools(&e.ident.to_string(), &e.generics);
                for variant in &e.variants {
                    let owner = format!("{}::{}", e.ident, variant.ident);
                    self.members(&owner, &e.attrs, &variant.fields);
                }
            }
            _ => {}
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
    fn visit_expr_closure(&mut self, c: &'ast syn::ExprClosure) {
        for input in &c.inputs {
            if let syn::Pat::Type(t) = input {
                let held = held_by(&t.ty, self.aliases);
                if (held.any && !held.option) || held.tuple {
                    self.hits.params.push("closure(..)".to_owned());
                }
                if held.option {
                    self.hits.options.push("closure".to_owned());
                }
            }
        }
        visit::visit_expr_closure(self, c);
    }
}

fn hits_of(source: &str, aliases: &Aliases) -> Hits {
    let file = syn::parse_file(source).expect("a file of the program parses");
    let mut scan = Scan {
        hits: Hits::default(),
        aliases,
    };
    scan.visit_file(&file);
    scan.hits
}

/// The aliases of `bool` in `source` and in what is known.
fn aliases_of(sources: &[&str]) -> Aliases {
    let files: Vec<syn::File> = sources
        .iter()
        .map(|s| syn::parse_file(s).expect("a file of the program parses"))
        .collect();
    let mut known = Aliases::new();
    // An alias of an alias: a few rounds.
    for _ in 0..4 {
        for file in &files {
            alias_names(file, &mut known);
        }
    }
    known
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
    let aliases = aliases_of(&texts.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>());
    let mut out = BTreeMap::new();
    for (shown, text) in &texts {
        out.insert(shown.clone(), hits_of(text, &aliases));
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
    let listing = std::env::var_os("VIBE_STATES_LIST").is_some();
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

/// A file, how many, and why. Each row is one thing left, and is removed
/// (the number lowered) with the thing it waits for.
const RUNNER: &str = "called by a file after #100 (the work on a process per Application owns it): the bool crosses that boundary; convert with it";
const STOP: &str = "a `watch` channel of `bool` for the stop signal, made by runner/mod.rs (after #100, the work on a process per Application owns it): the type crosses that boundary; replace it with a channel of an enum with it";

const PARAMS: &[(&str, usize, &str)] = &[
    (
        "crates/vibe/src/app_logs.rs",
        1,
        "`Collected::printed(.., loading)` is called by runner/mod.rs, which is after #100; converted to `Phase` on entry",
    ),
    ("crates/vibe/src/engine/host.rs", 2, RUNNER),
    ("crates/vibe/src/engine/mod.rs", 1, STOP),
    (
        "crates/vibe/src/gateway/mod.rs",
        5,
        "the `Gateway` trait (`operate`, `fetch`: the declaration and `PlatformGateway`'s impl, four) is called by runner/host.rs with a `bool` (after #100), and `Activity::of` is the one conversion; both go when the runner passes an `Activity`",
    ),
    ("crates/vibe/src/ingress.rs", 2, STOP),
    ("crates/vibe/src/runner/host.rs", 3, RUNNER),
    ("crates/vibe/src/runner/mod.rs", 1, STOP),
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
        "`Itself { bare, local }` is built as a struct literal by main.rs (after #100); callers inside the program read `Itself::list_of`",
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
    (
        "crates/vibe/src/tool/admin.rs",
        1,
        "`LoginsArgs { no_write, no_structure }`: clap flags that are the command line's contract, each removing a different login, so independent (not one choice)",
    ),
    (
        "crates/vibe/src/tool/sharing.rs",
        1,
        "`ChangeArgs<const EVERYONE: bool>`: named as `ChangeArgs<true>` by main.rs, after #100; it is the clap surface only and `changed()` and `Entries` carry the state inside the tool",
    ),
    (
        "crates/vibe/src/tool/generate.rs",
        1,
        "`GenerateArgs { allow_data_loss, empty }`: clap flags that are the command line's contract, answering two different questions (may data be lost; write an empty migration); converted to enums (`Loss`) after parsing",
    ),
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

fn sample(source: &str) -> Hits {
    hits_of(source, &aliases_of(&[source]))
}

#[test]
fn the_reader_sees_what_it_should() {
    let h = sample(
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

#[test]
fn the_reader_sees_a_bool_by_another_name_and_inside_another_type() {
    let h = sample(
        "type Flag = bool;\n\
         type Again = Flag;\n\
         fn a(x: Flag) {}\n\
         fn b(x: Again) {}\n\
         fn c(f: impl Fn(bool)) {}\n\
         fn d(f: fn(bool) -> u8) {}\n\
         fn e(f: Box<dyn Fn(bool)>) {}\n\
         fn f(x: Vec<bool>) {}\n\
         fn g(x: &[bool]) {}\n\
         fn h(x: [bool; 3]) {}\n\
         fn i(x: impl Into<bool>) {}\n\
         fn j<T: Into<bool>>(x: T) {}\n\
         fn k<T>(x: T) where T: Into<bool> {}\n\
         fn l<const ON: bool>() {}\n\
         fn m(x: u8) { let _ = |y: bool| y; let _ = |y| y; }\n\
         fn n(x: (bool, u8)) {}\n\
         fn ok(x: u8, y: String) {}\n",
    );
    assert_eq!(
        h.params,
        [
            "a(x)",
            "b(x)",
            "c(f)",
            "d(f)",
            "e(f)",
            "f(x)",
            "g(x)",
            "h(x)",
            "i(x)",
            "j(<T>)",
            "k(where)",
            "l(<ON>)",
            "closure(..)",
            "n(x)"
        ]
    );
}

#[test]
fn the_reader_sees_variants_and_fields_of_a_bool_state() {
    let h = sample(
        "enum E { A { x: bool, y: bool }, B(bool, bool), C(bool), D { x: Option<bool> } }\n\
         struct S { pair: (bool, bool), maybe: Option<bool>, many: Vec<bool>, n: u8 }\n\
         #[derive(Serialize, Deserialize)]\n\
         struct W { a: bool, b: bool, c: Option<bool>, \
             #[serde(skip)] d: Option<bool>, #[serde(skip)] e: (bool, bool) }\n\
         #[derive(Deserialize)]\n\
         enum Wire { A { x: bool, y: bool } }\n\
         struct G<const ON: bool>;\n",
    );
    assert_eq!(h.structs, ["E::A", "E::B", "S.pair", "W.e", "G<ON>"]);
    assert_eq!(h.options, ["E::D.x", "S.maybe", "W.d"]);
}

#[test]
fn a_test_module_and_a_serde_visitor_are_not_read() {
    let h = sample(
        "#[cfg(test)] mod t { fn z(x: bool) {} struct S { a: bool, b: bool } }\n\
         struct V;\n\
         impl V { fn visit_bool<E>(self, v: bool) {} }\n",
    );
    assert!(h.params.is_empty() && h.structs.is_empty() && h.options.is_empty());
}
