//! Clippy resolves the callee, even through a re-export. Independently
//! account for direct submissions, including those hidden by a broad
//! lint exception. A JoinSet owns handles but is not itself a limit.
//! Review still has to verify the stated owner, capacity and release.

mod support;

use proc_macro2::{TokenStream, TokenTree};
use syn::ext::IdentExt;
use syn::visit::{self, Visit};
use syn::{Attribute, Ident, LitStr};

const METHODS: &[&str] = &[
    "tokio::task::spawn_blocking",
    "tokio::runtime::Handle::spawn_blocking",
    "tokio::runtime::Runtime::spawn_blocking",
    "tokio::task::JoinSet::spawn_blocking",
    "tokio::task::JoinSet::spawn_blocking_on",
];

fn missing_bans(config: &str) -> Vec<&'static str> {
    let parsed: toml::Table = toml::from_str(config).unwrap();
    let methods = parsed
        .get("disallowed-methods")
        .and_then(toml::Value::as_array);
    METHODS
        .iter()
        .copied()
        .filter(|name| {
            !methods.into_iter().flatten().any(|entry| {
                entry
                    .as_str()
                    .or_else(|| entry.get("path").and_then(toml::Value::as_str))
                    == Some(*name)
            })
        })
        .collect()
}

#[test]
fn clippy_requires_an_exception_at_every_tokio_blocking_submission() {
    let missing = missing_bans(&support::read("clippy.toml"));
    assert!(
        missing.is_empty(),
        "missing disallowed-methods: {missing:?}"
    );
}

#[test]
fn a_reason_or_a_type_ban_is_not_a_method_ban() {
    let mut config = String::from("disallowed-methods = [\n");
    for path in METHODS {
        config.push_str(&format!("{{ path = '{path}', reason = 'owned work' }},\n"));
    }
    config.push_str("]\n");
    assert!(missing_bans(&config).is_empty());
    for path in METHODS {
        let wrong = config.replace(
            &format!("path = '{path}', reason = 'owned work'"),
            &format!("path = 'other', reason = '{path}'"),
        );
        assert_eq!(missing_bans(&wrong), vec![*path]);
    }
    assert_eq!(
        missing_bans(&config.replace("disallowed-methods", "disallowed-types")),
        METHODS
    );
}

fn accounted(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if !attr.path().is_ident("expect") {
            return false;
        }
        let mut ban = false;
        let mut owner = false;
        let mut bound = false;
        let parsed = attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("reason") {
                let reason = meta.value()?.parse::<LitStr>()?.value();
                for part in reason.split(';').map(str::trim) {
                    owner |= part
                        .strip_prefix("owner:")
                        .is_some_and(|s| !s.trim().is_empty());
                    bound |= part
                        .strip_prefix("bound:")
                        .is_some_and(|s| !s.trim().is_empty());
                }
            } else {
                ban |= meta.path.segments.len() == 2
                    && meta.path.segments.first().unwrap().ident == "clippy"
                    && meta.path.segments.last().unwrap().ident == "disallowed_methods";
            }
            Ok(())
        });
        parsed.is_ok() && owner && bound && ban
    })
}

#[derive(Default)]
struct Submissions {
    sites: usize,
    reviewed: usize,
}

impl Submissions {
    fn name(&mut self, ident: &Ident) {
        if matches!(
            ident.unraw().to_string().as_str(),
            "spawn_blocking" | "spawn_blocking_on"
        ) {
            self.sites += 1;
        }
    }

    fn tokens(&mut self, tokens: TokenStream) {
        for token in tokens {
            match token {
                TokenTree::Group(group) => self.tokens(group.stream()),
                TokenTree::Ident(ident) => self.name(&ident),
                _ => {}
            }
        }
    }

    fn scope(&mut self, attrs: &[Attribute], scan: impl FnOnce(&mut Self)) {
        let before = self.sites;
        let reviewed = self.reviewed;
        scan(self);
        // One narrow exception can cover one submission only. An outer
        // exception cannot count an already reviewed nested site again.
        if self.sites == before + 1 && self.reviewed == reviewed && accounted(attrs) {
            self.reviewed += 1;
        }
    }
}

impl<'ast> Visit<'ast> for Submissions {
    fn visit_item_fn(&mut self, item: &'ast syn::ItemFn) {
        self.scope(&item.attrs, |s| visit::visit_item_fn(s, item));
    }

    fn visit_impl_item_fn(&mut self, item: &'ast syn::ImplItemFn) {
        self.scope(&item.attrs, |s| visit::visit_impl_item_fn(s, item));
    }

    fn visit_trait_item_fn(&mut self, item: &'ast syn::TraitItemFn) {
        self.scope(&item.attrs, |s| visit::visit_trait_item_fn(s, item));
    }

    fn visit_local(&mut self, local: &'ast syn::Local) {
        self.scope(&local.attrs, |s| visit::visit_local(s, local));
    }

    fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
        self.name(&call.method);
        visit::visit_expr_method_call(self, call);
    }

    // Include a function taken as a value, not just call expressions.
    fn visit_expr_path(&mut self, path: &'ast syn::ExprPath) {
        if let Some(last) = path.path.segments.last() {
            self.name(&last.ident);
        }
        visit::visit_expr_path(self, path);
    }

    // Reject hiding the name even when the alias is used in another file.
    fn visit_use_rename(&mut self, alias: &'ast syn::UseRename) {
        self.name(&alias.ident);
    }

    fn visit_macro(&mut self, mac: &'ast syn::Macro) {
        self.tokens(mac.tokens.clone());
    }
}

fn unaccounted(source: &str) -> usize {
    let mut scan = Submissions::default();
    scan.visit_file(&syn::parse_file(source).unwrap());
    scan.sites - scan.reviewed
}

#[test]
fn every_first_party_blocking_submission_names_its_owner_and_bound() {
    let root = support::root();
    let mut files = Vec::new();
    support::rust_files(&root.join("crates"), &mut files);
    assert!(!files.is_empty());
    let mut found = Vec::new();
    for path in files {
        let count = unaccounted(&std::fs::read_to_string(&path).unwrap());
        if count != 0 {
            found.push(format!(
                "{}: {count}",
                path.strip_prefix(&root).unwrap().display()
            ));
        }
    }
    found.sort();
    assert!(
        found.is_empty(),
        "use a bounded owner; at its single submission put #[expect(clippy::disallowed_methods, reason = \"owner: ...; bound: ...\")] on the function or let binding:\n{}",
        found.join("\n")
    );
}

const REVIEWED: &str = r#"#[expect(clippy::disallowed_methods, reason = "owner: Resolver; bound: one permit per lookup")]"#;

#[test]
fn free_functions_handles_sets_aliases_and_macros_all_count() {
    for body in [
        "tokio::task::spawn_blocking(work);",
        "use tokio::task::*; (spawn_blocking)(work);",
        "use tokio::task as t; let submit = t::spawn_blocking; submit(work);",
        "use tokio::task::{spawn_blocking as submit}; submit(work);",
        "runtime.spawn_blocking(work);",
        "tokio::runtime::Handle::spawn_blocking(&handle, work);",
        "set.spawn_blocking(work);",
        "set.r#spawn_blocking_on(work, handle);",
        "JoinSet::spawn_blocking(&mut set, work);",
        "use tokio::task::JoinSet as Jobs; Jobs::spawn_blocking_on(&mut set, work, h);",
        "tokio::select! { x = wrap(set.spawn_blocking(work)) => {} }",
        "macro_rules! start { () => { tokio::task::spawn_blocking(work) } }",
    ] {
        assert_eq!(unaccounted(&format!("fn f() {{ {body} }}")), 1, "{body}");
    }
    assert_eq!(
        unaccounted(r#"fn f() { /* spawn_blocking */ log!("spawn_blocking"); set.spawn(work); }"#),
        0
    );
}

#[test]
fn a_blanket_exception_or_an_unrelated_reason_cannot_cover_a_new_submission() {
    let call = "let task = set.spawn_blocking(work);";
    let function = format!("fn f() {{ {call} }}");
    assert_eq!(
        unaccounted(&format!("impl Jobs {{ {REVIEWED} {function} }}")),
        0
    );
    assert_eq!(
        unaccounted(&format!("fn f() {{ {REVIEWED} {call} {call} }}")),
        1
    );
    assert_eq!(
        unaccounted(&format!("{REVIEWED} fn f() {{ {call} {call} }}")),
        2
    );
    assert_eq!(
        unaccounted(&format!("{REVIEWED} mod jobs {{ {function} }}")),
        1
    );
    for invalid in ["owner:", "bound:", "disallowed_methods", "expect"] {
        assert_eq!(
            unaccounted(&format!(
                "{} {function}",
                REVIEWED.replace(invalid, "other")
            )),
            1
        );
    }
}
