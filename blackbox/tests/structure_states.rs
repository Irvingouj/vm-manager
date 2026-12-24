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
#![expect(
    clippy::collapsible_if,
    reason = "nested `if`s that read as the rule they check"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;

use syn::visit::{self, Visit};
use syn::{
    Attribute, FnArg, ImplItem, Item, Meta, Signature, Token, TraitItem, Type,
    punctuated::Punctuated,
};

mod support;
use support::{aliases_of, is_test, is_test_module, root, rust_files};

#[test]
fn only_a_consumed_ready_installation_activates_execution() {
    struct Activations(usize);
    impl<'ast> Visit<'ast> for Activations {
        fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
            let loaded = match &*call.receiver {
                syn::Expr::Path(p) => p.path.is_ident("loaded"),
                syn::Expr::Field(f) => matches!(&f.member, syn::Member::Named(n) if n == "loaded"),
                _ => false,
            };
            if loaded && call.method == "activate" {
                self.0 += 1;
            }
            visit::visit_expr_method_call(self, call);
        }
    }

    let platform = root().join("crates/vibe/src/platform");
    let parent = fs::read_to_string(platform.join("installation.rs")).unwrap();
    let mut direct = Activations(0);
    direct.visit_file(&syn::parse_file(&parent).unwrap());
    assert_eq!(
        direct.0, 0,
        "installation.rs must leave activation to startup"
    );

    let source = fs::read_to_string(platform.join("installation/startup.rs")).unwrap();
    let file = syn::parse_file(&source).unwrap();
    let mut all = Activations(0);
    all.visit_file(&file);
    let mut ready = Activations(0);
    for item in &file.items {
        let Item::Impl(owner) = item else { continue };
        // Ready can borrow the workers for the duration of startup.
        if owner.trait_.is_some()
            || !matches!(&*owner.self_ty, Type::Path(p)
                if p.path.segments.last().is_some_and(|s| s.ident == "Ready"))
        {
            continue;
        }
        for member in &owner.items {
            if let ImplItem::Fn(method) = member
                && method.sig.ident == "activate"
                && method.sig.inputs.len() == 1
                && let Some(receiver) = method.sig.receiver()
                && receiver.reference.is_none()
                && receiver.colon_token.is_none()
            {
                ready.visit_block(&method.block);
            }
        }
    }
    assert_eq!(all.0, 1, "expected one loaded.activate(...) call");
    assert_eq!(
        ready.0, 1,
        "loaded.activate(...) requires Ready::activate(self)"
    );
}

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

/// Every non-test file of the program with what it holds.
fn all() -> BTreeMap<String, Hits> {
    let mut files = Vec::new();
    for folder in [
        "crates/vibe/src",
        "crates/protocol/src",
        "crates/engine/src",
        "crates/authz/src",
    ] {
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
    let aliases = aliases_of(
        &texts.iter().map(|(_, t)| t.as_str()).collect::<Vec<_>>(),
        alias_names,
    );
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
/// The vendored runtime's signal that a body was asked for: its
/// `StreamManager::watch_asked` takes a `watch::Sender<bool>` and
/// `watch_host_fed_read` answers a `watch::Receiver<bool>` (the vendored
/// code under `vendor/` is left as written, AGENTS.md). Since the last pass (2026-11-30) the program holds it as
/// `boundary::BodyAsked` and `AskedSignal` and waits on `BodyAsked::wait`
/// (an `Asked` enum); the `bool` is named only where the vendor's channel is
/// taken in (`BodyAsked::of_runtime`, this row) and given out
/// (`AskedSignal::into_runtime`, a return type, not a parameter). Ingress
/// 2, the runner 1 and the engine's host 1 are gone.
const ASKED: &str = "`BodyAsked::of_runtime(watch::Receiver<bool>)`: the one function that takes the vendored runtime's channel of `bool` (`StreamManager::watch_host_fed_read`) into the program's `BodyAsked`; the type is the vendor's";

const PARAMS: &[(&str, usize, &str)] = &[("crates/protocol/src/boundary.rs", 1, ASKED)];

const OPTIONS: &[(&str, usize, &str)] = &[];

const STRUCTS: &[(&str, usize, &str)] = &[
    (
        "crates/authz/src/lib.rs",
        1,
        "`Question`: the facts the Authorization decision is asked, each independent (a request in flight, the own database, the Resource registered) and read by a pure function whose table is tested over all combinations",
    ),
    (
        "crates/vibe/src/hosts.rs",
        1,
        "`Live`: what is connected (OIDC) and what is served (the Dashboard), two independent facts of the start",
    ),
    (
        "crates/vibe/src/own_db/known.rs",
        1,
        "`Facts`: the columns of one row the platform database answers (a role is the platform's, owns the database, can log in), each independent",
    ),
    (
        "crates/vibe/src/resources/check.rs",
        1,
        "`Probed`: the probe's answer, one independent boolean a warning each",
    ),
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
    hits_of(source, &aliases_of(&[source], alias_names))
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
