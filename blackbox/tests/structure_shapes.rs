//! Values that travel together have names (AGENTS.md, the rule on tuples):
//! this reads the program's Rust as a tree (`syn`, `cfg(test)` skipped by its
//! attribute, type aliases resolved) and fails on
//!
//! - a tuple of three or more members, or of two members of one type, in a
//!   function's signature (a parameter or the return, at any depth of
//!   `Option`, `Result`, `Vec`, slices, references, `Arc`, `impl Trait`), in
//!   a field of a struct or a variant, in a type alias, an associated type, a
//!   `const` or a `static` ("wide": the positions can be swapped silently);
//! - a tuple of two different types in a signature, a field or a constant
//!   that is `pub` in any form (the member roles are then a name and a value,
//!   a key and a label: a struct says which). A private signature or field
//!   may pair two things at once, and so may a function a trait forces on an
//!   `impl`. This is decided by the visibility only, not by what the two
//!   mean, so a pairing that is truly local to a caller but public has a
//!   counted row with its reason ("roles").
//!
//! - a tuple struct or a tuple variant with three or more unnamed fields, or
//!   two of one type (`struct S(A, A)`, `E::V(A, B, C)`): "wide" too. One
//!   field (a newtype) and two of different types are not flagged.
//!
//! Not read: a local binding's or a closure's type (a pairing consumed at
//! once), a tuple inside a macro's tokens, a positional bound written as a
//! function-trait (`Fn(A, A)`, `FnMut(A, B, C)`: its parameters are a
//! signature of their own, not a tuple), and a file that is a
//! `#[cfg(test)]` module of its own. An alias is looked up by its name in
//! the file that has it, else by the one type every file that has that name
//! gives it; a name two files give different types is not guessed in a third
//! file, and two of one name with different types in one file fail the test.
//! The environment variable `VIBE_SHAPES_LIST`
//! only prints the hits; `structure_config` reads `crates/vibe/src` only, so
//! a variable read in `blackbox/tests` is not counted there.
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
    Attribute, Fields, FnArg, ImplItem, Item, Meta, Signature, Token, TraitItem, Type, Visibility,
    punctuated::Punctuated,
};

mod support;
use support::{root, rust_files};

/// What one file holds: the place of each hit.
#[derive(Debug, Default, PartialEq)]
struct Hits {
    /// Three or more members, or two of one type.
    wide: Vec<String>,
    /// Two different types in a public place.
    roles: Vec<String>,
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

/// The aliases of the program by name, with the type each one stands for.
type Aliases = BTreeMap<String, Type>;

/// The text of `ty` as a type is compared: lifetimes dropped, an alias that
/// is not a tuple read as what it stands for.
fn shown(ty: &Type, aliases: &Aliases, depth: usize) -> String {
    match ty {
        Type::Reference(r) => format!("&{}{}", r.mutability.map_or("", |_| "mut "), {
            shown(&r.elem, aliases, depth)
        }),
        Type::Paren(p) => shown(&p.elem, aliases, depth),
        Type::Group(g) => shown(&g.elem, aliases, depth),
        Type::Path(p) if p.qself.is_none() && depth < 4 => {
            if let Some(name) = p.path.get_ident() {
                if let Some(target) = aliases.get(&name.to_string()) {
                    if !matches!(target, Type::Tuple(_)) {
                        return shown(target, aliases, depth + 1);
                    }
                }
            }
            without_lifetimes(ty)
        }
        _ => without_lifetimes(ty),
    }
}

/// A type written without its lifetimes, as text to compare. A kind of type
/// not listed reads as `?`, so two of them compare equal (a pair of two such
/// types is flagged as one of one type: the safe side).
fn without_lifetimes(ty: &Type) -> String {
    match ty {
        Type::Path(p) => {
            let mut out = String::new();
            for seg in &p.path.segments {
                out.push_str(&seg.ident.to_string());
                if let syn::PathArguments::AngleBracketed(a) = &seg.arguments {
                    out.push('<');
                    for arg in &a.args {
                        if let syn::GenericArgument::Type(t) = arg {
                            out.push_str(&without_lifetimes(t));
                            out.push(',');
                        }
                    }
                    out.push('>');
                }
                out.push_str("::");
            }
            out
        }
        Type::Reference(r) => format!(
            "&{}{}",
            r.mutability.map_or("", |_| "mut "),
            without_lifetimes(&r.elem)
        ),
        Type::Slice(s) => format!("[{}]", without_lifetimes(&s.elem)),
        Type::Array(s) => format!("[{};_]", without_lifetimes(&s.elem)),
        Type::Tuple(t) => format!(
            "({})",
            t.elems
                .iter()
                .map(without_lifetimes)
                .collect::<Vec<_>>()
                .join(",")
        ),
        Type::Paren(p) => without_lifetimes(&p.elem),
        Type::Group(g) => without_lifetimes(&g.elem),
        _ => "?".to_owned(),
    }
}

/// What kind of tuples `ty` holds.
#[derive(Default)]
struct Held {
    wide: usize,
    roles: usize,
}

/// Counts the tuples inside `ty`. `follow` reads an alias at its use, for
/// the public places (an alias's own definition is counted where it is).
fn held_by(ty: &Type, aliases: &Aliases, follow: bool) -> Held {
    struct Find<'a> {
        held: Held,
        aliases: &'a Aliases,
        follow: bool,
        depth: usize,
    }
    impl<'ast> Visit<'ast> for Find<'_> {
        fn visit_type_tuple(&mut self, t: &'ast syn::TypeTuple) {
            let n = t.elems.len();
            if n >= 3 {
                self.held.wide += 1;
            } else if n == 2 {
                let a = shown(&t.elems[0], self.aliases, 0);
                let b = shown(&t.elems[1], self.aliases, 0);
                if a == b {
                    self.held.wide += 1;
                } else if !is_header(&a, &b) {
                    self.held.roles += 1;
                }
            }
            visit::visit_type_tuple(self, t);
        }
        fn visit_type_path(&mut self, p: &'ast syn::TypePath) {
            if self.follow && self.depth < 4 && p.qself.is_none() {
                if let Some(name) = p.path.get_ident() {
                    if let Some(target) = self.aliases.get(&name.to_string()) {
                        // A tuple behind a name, used in a public place.
                        self.depth += 1;
                        self.visit_type(target);
                        self.depth -= 1;
                    }
                }
            }
            visit::visit_type_path(self, p);
        }
    }
    let mut find = Find {
        held: Held::default(),
        aliases,
        follow,
        depth: 0,
    };
    find.visit_type(ty);
    find.held
}

/// `(HeaderName, HeaderValue)`: the de facto pair of the `http` crate (what
/// `HeaderMap` iterates and takes), which is not made again as a struct.
fn is_header(first: &str, second: &str) -> bool {
    let last = |text: &str| {
        text.trim_end_matches("::")
            .rsplit("::")
            .next()
            .unwrap_or("")
            .to_owned()
    };
    last(first) == "HeaderName" && last(second) == "HeaderValue"
}

/// The aliases of one file (`name`, the type it stands for): two of one name
/// in a file are told apart by nothing a name can say, so they fail.
fn aliases_in(file: &syn::File) -> Aliases {
    struct Find<'a>(&'a mut Aliases);
    impl<'ast> Visit<'ast> for Find<'_> {
        fn visit_item(&mut self, item: &'ast Item) {
            if let Item::Mod(m) = item {
                if is_test(&m.attrs) {
                    return;
                }
            }
            if let Item::Type(t) = item {
                if !is_test(&t.attrs) {
                    let name = t.ident.to_string();
                    if let Some(before) = self.0.insert(name.clone(), (*t.ty).clone()) {
                        assert!(
                            without_lifetimes(&before) == without_lifetimes(&t.ty),
                            "two type aliases of one file are named `{name}` with different \
                             types: rename one, aliases are read by name"
                        );
                    }
                }
            }
            visit::visit_item(self, item);
        }
    }
    let mut out = Aliases::new();
    Find(&mut out).visit_file(file);
    out
}

/// What each file reads an alias as: its own aliases first, then one that
/// every file that has it agrees on. A name that two files give different
/// types to is read as written in a file that has no alias of its own by
/// that name (it is not guessed).
fn aliases_for(files: &[syn::File]) -> Vec<Aliases> {
    let own: Vec<Aliases> = files.iter().map(aliases_in).collect();
    let mut agreed: BTreeMap<String, Option<Type>> = BTreeMap::new();
    for aliases in &own {
        for (name, ty) in aliases {
            match agreed.get(name) {
                None => {
                    agreed.insert(name.clone(), Some(ty.clone()));
                }
                Some(Some(before)) if without_lifetimes(before) != without_lifetimes(ty) => {
                    agreed.insert(name.clone(), None);
                }
                Some(_) => {}
            }
        }
    }
    own.into_iter()
        .map(|mut mine| {
            for (name, ty) in &agreed {
                if let Some(ty) = ty {
                    mine.entry(name.clone()).or_insert_with(|| ty.clone());
                }
            }
            mine
        })
        .collect()
}

fn public(vis: &Visibility) -> bool {
    !matches!(vis, Visibility::Inherited)
}

struct Scan<'a> {
    hits: Hits,
    aliases: &'a Aliases,
    /// Inside an `impl Trait for X`, whose signatures the trait forces.
    forced: bool,
    /// The type or trait that owns what is read.
    owner_public: bool,
}

impl Scan<'_> {
    fn add(&mut self, place: &str, ty: &Type, public: bool) {
        let wide = held_by(ty, self.aliases, false);
        for _ in 0..wide.wide {
            self.hits.wide.push(place.to_owned());
        }
        if public && !self.forced {
            let roles = held_by(ty, self.aliases, true);
            // The followed read counts the same-type pairs too; only the
            // different-type tuples are the roles of this place.
            for _ in 0..roles.roles {
                self.hits.roles.push(place.to_owned());
            }
        }
    }

    fn signature(&mut self, sig: &Signature, public: bool) {
        let name = sig.ident.to_string();
        for input in &sig.inputs {
            if let FnArg::Typed(t) = input {
                let param = match &*t.pat {
                    syn::Pat::Ident(i) => i.ident.to_string(),
                    _ => "_".to_owned(),
                };
                self.add(&format!("{name}({param})"), &t.ty, public);
            }
        }
        if let syn::ReturnType::Type(_, ty) = &sig.output {
            self.add(&format!("{name}(->)"), ty, public);
        }
        // A bound written in the generics: `F: Fn((A, B))`, `I: Iterator<Item = (A, B)>`.
        for generic in &sig.generics.params {
            if let syn::GenericParam::Type(t) = generic {
                for bound in &t.bounds {
                    self.bound(&format!("{name}(<{}>)", t.ident), bound, public);
                }
            }
        }
        if let Some(clause) = &sig.generics.where_clause {
            for predicate in &clause.predicates {
                if let syn::WherePredicate::Type(p) = predicate {
                    for bound in &p.bounds {
                        self.bound(&format!("{name}(where)"), bound, public);
                    }
                }
            }
        }
    }

    fn bound(&mut self, place: &str, bound: &syn::TypeParamBound, public: bool) {
        struct Types(Vec<Type>);
        impl<'ast> Visit<'ast> for Types {
            fn visit_type(&mut self, t: &'ast Type) {
                if matches!(t, Type::Tuple(_)) {
                    self.0.push(t.clone());
                } else {
                    visit::visit_type(self, t);
                }
            }
        }
        let mut found = Types(Vec::new());
        found.visit_type_param_bound(bound);
        for ty in found.0 {
            self.add(place, &ty, public);
        }
    }

    fn fields(&mut self, owner: &str, public_owner: bool, fields: &Fields, inherits: bool) {
        if let Fields::Unnamed(unnamed) = fields {
            let n = unnamed.unnamed.len();
            let same = n == 2 && {
                let mut types = unnamed
                    .unnamed
                    .iter()
                    .map(|f| shown(&f.ty, self.aliases, 0));
                types.next() == types.next()
            };
            if n >= 3 || same {
                self.hits.wide.push(format!("{owner}(..)"));
            }
        }
        for (i, field) in fields.iter().enumerate() {
            let at = field
                .ident
                .as_ref()
                .map_or_else(|| i.to_string(), ToString::to_string);
            let public = if inherits {
                public_owner
            } else {
                public(&field.vis)
            };
            self.add(&format!("{owner}.{at}"), &field.ty, public);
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
            Item::Type(i) => &i.attrs,
            Item::Use(i) => &i.attrs,
            _ => &[],
        };
        if is_test(attrs) {
            return;
        }
        match item {
            Item::Struct(s) => {
                self.fields(&s.ident.to_string(), public(&s.vis), &s.fields, false);
            }
            Item::Enum(e) => {
                for variant in &e.variants {
                    let owner = format!("{}::{}", e.ident, variant.ident);
                    self.fields(&owner, public(&e.vis), &variant.fields, true);
                }
            }
            Item::Type(t) => {
                self.add(&format!("type {}", t.ident), &t.ty, public(&t.vis));
            }
            Item::Const(c) => {
                self.add(&format!("const {}", c.ident), &c.ty, public(&c.vis));
            }
            Item::Static(c) => {
                self.add(&format!("static {}", c.ident), &c.ty, public(&c.vis));
            }
            Item::Impl(i) => {
                let before = (self.forced, self.owner_public);
                self.forced = i.trait_.is_some();
                visit::visit_item_impl(self, i);
                (self.forced, self.owner_public) = before;
                return;
            }
            Item::Trait(t) => {
                let before = self.forced;
                self.forced = false;
                self.owner_public = public(&t.vis);
                visit::visit_item_trait(self, t);
                self.forced = before;
                return;
            }
            _ => {}
        }
        visit::visit_item(self, item);
    }
    fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
        self.signature(&f.sig, public(&f.vis));
        visit::visit_item_fn(self, f);
    }
    fn visit_impl_item(&mut self, item: &'ast ImplItem) {
        match item {
            ImplItem::Fn(f) => {
                if is_test(&f.attrs) {
                    return;
                }
                self.signature(&f.sig, public(&f.vis));
            }
            ImplItem::Type(t) => {
                self.add(&format!("type {}", t.ident), &t.ty, public(&t.vis));
            }
            ImplItem::Const(c) => {
                self.add(&format!("const {}", c.ident), &c.ty, public(&c.vis));
            }
            _ => {}
        }
        visit::visit_impl_item(self, item);
    }
    fn visit_trait_item(&mut self, item: &'ast TraitItem) {
        match item {
            TraitItem::Fn(f) => {
                if is_test(&f.attrs) {
                    return;
                }
                self.signature(&f.sig, self.owner_public);
            }
            TraitItem::Type(t) => {
                if let Some((_, ty)) = &t.default {
                    self.add(&format!("type {}", t.ident), ty, self.owner_public);
                }
            }
            _ => {}
        }
        visit::visit_trait_item(self, item);
    }
}

fn hits_of(source: &str, aliases: &Aliases) -> Hits {
    let file = syn::parse_file(source).expect("a file of the program parses");
    let mut scan = Scan {
        hits: Hits::default(),
        aliases,
        forced: false,
        owner_public: false,
    };
    scan.visit_file(&file);
    scan.hits
}

fn aliases_of(sources: &[&str]) -> Vec<Aliases> {
    let files: Vec<syn::File> = sources
        .iter()
        .map(|s| syn::parse_file(s).expect("a file of the program parses"))
        .collect();
    aliases_for(&files)
}

/// Whether `shown` (a path from the repository's root) is a file of tests
/// (`<name>_tests.rs`) that its parent declares with `#[cfg(test)]`.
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
    for ((shown, text), aliases) in texts.iter().zip(&aliases) {
        out.insert(shown.clone(), hits_of(text, aliases));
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
                "{file} has {} of {what}, {may} allowed: {}. Give the members names: a struct \
                 with named fields.",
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
    let unique: BTreeSet<&str> = allowed.iter().map(|(f, _, _)| *f).collect();
    assert_eq!(unique.len(), allowed.len(), "a file is in a table twice");
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

fn pick<F: Fn(&Hits) -> &Vec<String>>(label: &str, pick: F) -> BTreeMap<String, Vec<String>> {
    let listing = std::env::var_os("VIBE_SHAPES_LIST").is_some();
    all()
        .into_iter()
        .filter(|(_, h)| !pick(h).is_empty())
        .map(|(f, h)| {
            let v = pick(&h).clone();
            if listing {
                println!("HIT {label} {f}: {}", v.join(", "));
            }
            (f, v)
        })
        .collect()
}

/// A file, how many, and why. Each row is one thing left, and is removed
/// (the number lowered) with the thing it waits for.
const WIDE: &[(&str, usize, &str)] = &[
    (
        "crates/vibe/src/boundary.rs",
        2,
        "RequestHead.headers and EngineAnswer.headers are the engine's and runner's text pairs; \
         the file is not ours to edit until #100 (a process per Application) retypes the boundary",
    ),
    (
        "crates/vibe/src/ingress.rs",
        1,
        "code_headers takes the runner's text pairs (runner/mod.rs Answer.headers) and turns them \
         into (HeaderName, HeaderValue) once; goes with the runner after #100",
    ),
    (
        "crates/vibe/src/runner/mod.rs",
        2,
        "Answer.headers and SplitRequest.headers: the runner is not ours to edit until #100",
    ),
    (
        "crates/vibe/src/tool/project_tools.rs",
        1,
        "Cx.masks: the file is not ours to edit until #100 (the tool's project tools are rowed \
         there)",
    ),
];

const ROLES: &[(&str, usize, &str)] = &[
    (
        "crates/vibe/src/runner/host.rs",
        1,
        "take_stream: the runner's host is not ours to edit until #100",
    ),
    (
        "crates/vibe/src/storage/bodies.rs",
        1,
        "take_for_sending is destructured as (pump, length) by runner/mod.rs, which is not ours \
         to edit until #100; the pair becomes a struct with it",
    ),
];

#[test]
fn a_tuple_of_three_or_two_of_one_type_is_a_struct() {
    hold("wide tuples", &pick("wide", |h| &h.wide), WIDE);
}

#[test]
fn a_public_pair_with_two_roles_is_a_struct() {
    hold("public pairs", &pick("roles", |h| &h.roles), ROLES);
}

fn sample(source: &str) -> Hits {
    hits_of(source, &aliases_of(&[source])[0])
}

#[test]
fn the_reader_sees_a_wide_tuple_in_every_place() {
    let h = sample(
        "fn a(x: (u8, u8, u8)) {}\n\
         fn b() -> Option<(String, String)> { None }\n\
         fn c(x: &[(&str, &'static str)]) {}\n\
         fn d() -> Result<Vec<(u8, u16, u32)>, E> { todo!() }\n\
         struct S { a: (u8, u8), b: Arc<(u8, u8, u8)> }\n\
         enum E { A((u8, u8)), B { x: (String, String) } }\n\
         type T = (u8, u8);\n\
         const C: [(&str, &str, &str); 2] = [];\n\
         static D: &[(u8, u8)] = &[];\n\
         trait Tr { fn t(&self) -> (u8, u8); type Item = (u8, u8); }\n\
         impl Iterator for I { type Item = (u8, u8); }\n\
         impl Tr for I { fn t(&self) -> (u8, u8) { todo!() } }\n\
         fn e(f: impl Fn((u8, u8))) {}\n\
         fn f<I: Iterator<Item = (u8, u8)>>(i: I) {}\n\
         fn g<I>(i: I) where I: Iterator<Item = (u8, u8)> {}\n\
         fn h(x: (&'a str, &str)) {}\n\
         struct W1(u8, u8, u8);\n\
         struct W2(String, String);\n\
         enum V { A(u8, u16, u32), B(String, String), C(u8, u16), D(u8) }\n\
         struct Ok1(u8, u16);\n\
         struct New(u8);\n\
         fn bound(f: impl Fn(u8, u8)) {}\n",
    );
    assert_eq!(
        h.wide,
        [
            "a(x)",
            "b(->)",
            "c(x)",
            "d(->)",
            "S.a",
            "S.b",
            "E::A.0",
            "E::B.x",
            "type T",
            "const C",
            "static D",
            "t(->)",
            "type Item",
            "type Item",
            "t(->)",
            "e(f)",
            "f(<I>)",
            "g(where)",
            "h(x)",
            "W1(..)",
            "W2(..)",
            "V::A(..)",
            "V::B(..)"
        ]
    );
}

#[test]
#[should_panic(expected = "two type aliases of one file are named")]
fn two_aliases_of_one_name_in_a_file_with_different_types_fail() {
    aliases_of(&["type A = (u8, u8);\nmod m { type A = String; }"]);
}

#[test]
fn an_alias_two_files_name_differently_is_read_in_its_own_file_only() {
    let own = aliases_of(&["type A = String;", "type A = u8;", "fn x() {}"]);
    let read = |n: usize, source: &str| hits_of(source, &own[n]);
    // Each file reads its own `A`; the file without one does not guess.
    assert_eq!(read(0, "fn a(x: (A, String)) {}").wide, ["a(x)"]);
    assert!(read(1, "fn a(x: (A, String)) {}").wide.is_empty());
    assert!(read(2, "fn a(x: (A, String)) {}").wide.is_empty());
}

#[test]
fn an_alias_of_a_name_is_read_as_what_it_stands_for() {
    let h = sample(
        "type Name = String;\n\
         fn a(x: (Name, String)) {}\n\
         fn b(x: (Name, u8)) {}\n",
    );
    assert_eq!(h.wide, ["a(x)"]);
}

#[test]
fn a_pair_of_two_types_is_a_role_where_it_is_public() {
    let h = sample(
        "pub fn a(x: (String, u8)) {}\n\
         pub(crate) fn b() -> Option<(String, u8)> { None }\n\
         fn private(x: (String, u8)) {}\n\
         pub struct S { pub a: (String, u8), b: (String, u8) }\n\
         pub enum E { A((String, u8)) }\n\
         enum Hidden { A((String, u8)) }\n\
         type Pair = (String, u8);\n\
         pub fn c(x: Pair) {}\n\
         fn d(x: Pair) {}\n\
         impl Tr for I { fn t(&self) -> (String, u8) { todo!() } }\n\
         impl I { pub fn m(&self) -> (String, u8) { todo!() } fn n(&self) -> (String, u8) { todo!() } }\n\
         pub trait T2 { fn z(&self) -> (String, u8); }\n\
         trait T3 { fn z(&self) -> (String, u8); }\n\
         pub fn local() { let _p: (String, u8); let _f = |x: (String, u8)| x; }\n\
         pub fn headers(x: Vec<(HeaderName, HeaderValue)>, y: (http::header::HeaderName, HeaderValue)) {}\n",
    );
    assert_eq!(
        h.roles,
        ["a(x)", "b(->)", "S.a", "E::A.0", "c(x)", "m(->)", "z(->)"]
    );
    assert!(h.wide.is_empty());
}

#[test]
fn a_test_module_is_not_read() {
    let h = sample(
        "#[cfg(test)] mod t { fn z(x: (u8, u8, u8)) {} struct S { a: (u8, u8) } }\n\
         #[cfg(test)] fn y(x: (u8, u8)) {}\n\
         #[test] fn x(x: (u8, u8)) {}\n\
         fn ok(x: (), y: (u8,)) {}\n",
    );
    assert!(h.wide.is_empty() && h.roles.is_empty());
}
