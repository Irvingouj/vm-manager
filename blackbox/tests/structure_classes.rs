//! One formal mechanism a concern (AGENTS.md, rules 18 to 24; docs/adr/0033):
//! this reads the program's source and fails on the way a concern was done
//! by hand before its one home existed:
//!
//! - a secret (rule 18): a hand `impl Debug`/`Display` for a type that holds
//!   a field named like a secret, whatever the impl writes; a field named like
//!   a secret that is a bare `String`, bytes or an array; `fill(0)` and its
//!   spellings; a constant-time comparison outside `hidden`;
//! - randomness (rule 19): `getrandom`, `ring::rand` and `Uuid::new_v4`
//!   outside `random`;
//! - the MAC of an Application's session and the sealed sign-in state
//!   (rule 20): written once each;
//! - conversions (rule 21), files (rule 22), locks (rule 23), throttles
//!   (rule 24).
//!
//! What clippy can say by type it says (`clippy.toml`: `Uuid::now_v7`,
//! `rand::*`); this holds the rest, by reading files, where a file this
//! workspace may not edit would otherwise fail the build.
//!
//! The exceptions that remain are named below with their number and a
//! reason, and the number must be exact: one that is removed makes the test
//! fail until the number is lowered, so the lists only shrink.
//!
//! Files only: nothing is built. Not read: vendored code and test modules.
#![expect(
    clippy::string_slice,
    reason = "source text is sliced at positions found in that same text"
)]

use std::collections::BTreeMap;
use std::fs;

mod support;
use support::{code_of, root, rust_files};

/// The program's source that is read: its path from the repository's root
/// and its text without comments and without its test module.
fn sources() -> Vec<(String, String)> {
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
    let mut read = Vec::new();
    for file in files {
        let shown = file
            .strip_prefix(root())
            .unwrap()
            .to_str()
            .unwrap()
            .replace('\\', "/");
        let whole = fs::read_to_string(&file).unwrap();
        read.push((shown, code_of(&whole)));
    }
    assert!(read.len() > 80, "the source was not found: {}", read.len());
    read
}

/// The sources as `(file, code)` where a file is not the one home of the
/// thing counted.
fn outside(home: &str) -> Vec<(String, String)> {
    sources().into_iter().filter(|(f, _)| f != home).collect()
}

/// Checks `found` (a count a file) against `allowed`, both ways: more than
/// allowed fails, and fewer than allowed fails until the number is lowered.
fn hold(what: &str, advice: &str, found: &BTreeMap<String, usize>, allowed: &[(&str, usize)]) {
    let allowed: BTreeMap<&str, usize> = allowed.iter().copied().collect();
    let mut wrong = Vec::new();
    for (file, has) in found {
        let may = allowed.get(file.as_str()).copied().unwrap_or(0);
        if *has > may {
            wrong.push(format!(
                "{file} has {has} of {what}; {may} allowed. {advice}"
            ));
        }
    }
    for (file, may) in allowed {
        let has = found.get(file).copied().unwrap_or(0);
        if has < may {
            wrong.push(format!(
                "{file} now has {has} of {what}, and this test allows {may}: lower the number \
                 (the list only shrinks)."
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// The words that make a value a secret.
const SECRET_WORDS: [&str; 5] = ["secret", "password", "key", "token", "credential"];

fn says_secret(identifier: &str) -> bool {
    let lower = identifier.to_ascii_lowercase();
    SECRET_WORDS.iter().any(|word| lower.contains(word))
}

/// The names of the members of `struct <name>` in `code`, and the name: what
/// a reader would call it. `None` when there is no such struct here.
fn struct_words(code: &str, name: &str) -> Option<Vec<String>> {
    let needle = format!("struct {name}");
    let mut from = 0;
    let at = loop {
        let at = from + code[from..].find(&needle)?;
        let after = code[at + needle.len()..].chars().next();
        if after.is_none_or(|c| !(c.is_alphanumeric() || c == '_')) {
            break at;
        }
        from = at + needle.len();
    };
    let rest = &code[at + needle.len()..];
    let end = rest.find(['}', ';'])?;
    let body = &rest[..end];
    let mut words = vec![name.to_owned()];
    // `ident:` that is not `ident::`.
    let chars: Vec<char> = body.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == ':' && chars.get(i + 1) != Some(&':') && (i == 0 || chars[i - 1] != ':') {
            let mut j = i;
            while j > 0 && chars[j - 1].is_whitespace() {
                j -= 1;
            }
            let end = j;
            while j > 0 && (chars[j - 1].is_alphanumeric() || chars[j - 1] == '_') {
                j -= 1;
            }
            if j < end {
                words.push(chars[j..end].iter().collect());
            }
        }
        i += 1;
    }
    Some(words)
}

/// The types that `impl Debug for` or `impl Display for` is written by hand
/// for, in `code`, that say secret by their name or a member's, whatever the
/// body of the impl writes.
fn hand_shown_secrets(code: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (at, _) in code.match_indices("impl") {
        // Only at the start of a line.
        let before = &code[..at];
        if !before.is_empty() && !before.ends_with('\n') && !before.ends_with(' ') {
            continue;
        }
        let line_end = code[at..].find('\n').map_or(code.len(), |n| at + n);
        let line = &code[at..line_end];
        let Some(for_at) = ["Debug for ", "Display for "]
            .iter()
            .find_map(|t| line.find(t).map(|at| at + t.len()))
        else {
            continue;
        };
        let name: String = line[for_at..]
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        let words = struct_words(code, &name).unwrap_or_else(|| vec![name.clone()]);
        if !words.iter().any(|w| says_secret(w)) {
            continue;
        }
        // Whatever the impl writes: a hand impl for such a type is a finding,
        // because what it shows is read by hand each time the type changes.
        found.push(name);
    }
    found
}

/// Where a hand `Debug` or `Display` of a secret is still written, by file:
/// each is a type in a folder that is being rewritten.
const HAND_SHOWN_SECRETS: [(&str, usize); 1] = [
    // `Target` shows nothing at all (`Target(<hidden>)`: least exposure, where
    // a database is is not shown either) and `Pool` shows its source and
    // levels and no key. Neither reads a secret; the impl is the point, and
    // stays one line each.
    ("crates/vibe/src/executor/mod.rs", 2),
];

#[test]
fn the_reader_of_hand_shown_secrets_reads_what_it_should() {
    let code = "pub struct Password(String);\n\
                impl fmt::Debug for Password { fn f() { f.write_str(\"Password(<hidden>)\") } }\n\
                struct Target { host: String, password: Password }\n\
                impl std::fmt::Debug for Target { fn f() { f.write_str(\"Target(<hidden>)\") } }\n\
                struct Plain { host: String, port: u16 }\n\
                impl fmt::Debug for Plain { fn f() { f.write_str(\"<hidden>\") } }\n\
                struct Holder { api_key: [u8; 32] }\n\
                impl fmt::Display for Holder { fn f() { write!(f, \"{}\", self.api_key) } }\n\
                impl fmt::Debug for Keyed { fn f() { f.write_str(\"Keyed(<hidden>)\") } }\n\
                impl<T> fmt::Debug for Wrapper<T> { }\n\
                struct Pool { target: Target, key: Option<u8> }\n\
                impl fmt::Debug for Pool { fn f() { f.debug_struct(\"Pool\").finish_non_exhaustive() } }\n\
                struct Shown { token: Hidden }\n\
                impl fmt::Debug for Shown { fn f() { f.write_str(\"anything at all\") } }";
    // A body that hides, one that shows a member and one that says anything
    // are all findings; a type with no word of a secret is not.
    assert_eq!(
        hand_shown_secrets(code),
        ["Password", "Target", "Holder", "Keyed", "Pool", "Shown"]
    );
}

#[test]
fn a_secret_is_never_shown_by_a_hand_impl() {
    let mut found = BTreeMap::new();
    for (file, code) in sources() {
        let shown = hand_shown_secrets(&code);
        if !shown.is_empty() {
            found.insert(file, shown.len());
        }
    }
    hold(
        "a hand `impl Debug`/`Display` for a type that holds a secret",
        "A secret is a `crate::hidden::Hidden` (its `Debug` shows nothing) inside a type that \
         derives `Debug` (AGENTS.md, rule 18)",
        &found,
        &HAND_SHOWN_SECRETS,
    );
}

#[path = "support/scan.rs"]
mod scan;

use std::sync::OnceLock;

/// The program's files read as Rust (not as text): path from the root and
/// what each holds of each concern (`support/scan.rs`).
fn facts() -> &'static Vec<(String, scan::Facts)> {
    static FACTS: OnceLock<Vec<(String, scan::Facts)>> = OnceLock::new();
    FACTS.get_or_init(|| {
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
        files
            .into_iter()
            .map(|file| {
                let shown = file
                    .strip_prefix(root())
                    .unwrap()
                    .to_str()
                    .unwrap()
                    .replace('\\', "/");
                let text = fs::read_to_string(&file).unwrap();
                (shown, scan::facts_of(&text))
            })
            .collect()
    })
}

/// What `pick` counts in each file but `homes`.
fn counted<F: Fn(&scan::Facts) -> usize>(homes: &[&str], pick: F) -> BTreeMap<String, usize> {
    let mut found = BTreeMap::new();
    for (file, facts) in facts() {
        if homes.contains(&file.as_str()) {
            continue;
        }
        let n = pick(facts);
        if n > 0 {
            found.insert(file.clone(), n);
        }
    }
    found
}

#[test]
fn the_scanner_reads_what_it_should() {
    use scan::facts_of;
    // Bare secret fields: generics with parentheses, enum variants, tuple
    // structs, every wrapper, the words (and not `author` or `monkey`).
    let f = facts_of(
        "struct X<T: Fn(u8)> { password: String, t: T }\n\
         enum E { V { token: String }, Token(String), Plain(String) }\n\
         struct S { a_key: Arc<str>, b_pass: Box<str>, c_cookie: Cow<'static, str>, \
           d_grant: &'static str, e_seed: Vec<String>, f_nonce: Option<Option<String>>, \
           g_salt: Option<Vec<u8>>, h_auth: [u8; 4], i_pwd: Bytes, j_bearer: &'a [u8], \
           author: String, monkey: String, ok_key: HiddenText, other_key: Hidden<String>, \
           count: u8, keys: Vec<u8> }\n\
         struct Secret(String);\n\
         struct Safe(String);",
    );
    assert_eq!(
        f.bare_fields,
        [
            "X.password",
            "E::V.token",
            "E::Token.0",
            "S.a_key",
            "S.b_pass",
            "S.c_cookie",
            "S.d_grant",
            "S.e_seed",
            "S.f_nonce",
            "S.g_salt",
            "S.h_auth",
            "S.i_pwd",
            "S.j_bearer",
            "S.keys",
            "Secret.0",
        ]
    );
    // Hand wipes, in every spelling, and a `Drop` that writes.
    let f = facts_of(
        "fn a(x: &mut [u8]) { for b in x.iter_mut() { *b = 0; } }\n\
         fn b(x: &mut [u8]) { for b in &mut *x { *b = 0u8; } }\n\
         fn c(x: &mut [u8]) { x.fill(0x00); x.fill(0_u8); x[..4].copy_from_slice(&[0; 4]); }\n\
         fn d(p: *mut u8) { unsafe_free(p); p.write_volatile(0); }\n\
         struct K([u8; 4]);\n\
         impl Drop for K { fn drop(&mut self) { self.0 = [0; 4]; } }\n\
         struct L(Vec<u8>);\n\
         impl Drop for L { fn drop(&mut self) { self.0.fill(Default::default()); } }\n\
         struct M;\n\
         impl Drop for M { fn drop(&mut self) { println!(\"bye\"); } }",
    );
    assert_eq!(f.wipes, 6, "{f:?}");
    assert_eq!(f.drop_writes, ["K", "L"]);
    // Renames, through an alias, a module imported, a glob and a path.
    for (code, n) in [
        ("use std::fs;\nfn f() { fs::rename(a, b); }", 1),
        ("use std::fs::rename as mv;\nfn f() { mv(a, b); }", 2),
        ("use std::fs::*;", 1),
        ("use tokio::fs::*;", 1),
        (
            "fn f() { tokio::fs::rename(a, b); std::fs::rename(a, b); }",
            2,
        ),
        ("use std::{fs, io};\nfn f() { fs::rename(a, b); }", 1),
        ("fn f() { let renamed = name.rename(); }", 0),
    ] {
        assert_eq!(facts_of(code).renames, n, "{code}");
    }
    // Modes, whatever the argument.
    for (code, n) in [
        (
            "use std::fs;\nfn f() { fs::set_permissions(p, Permissions::from_mode(NAME)); }",
            2,
        ),
        ("fn f() { options.mode(NAME); }", 1),
        ("fn f() { DirBuilder::new().mode(m).create(p); }", 1),
        ("fn f() { options.mode(); }", 0),
        ("fn f() { file.set_permissions(p); }", 1),
    ] {
        assert_eq!(facts_of(code).modes, n, "{code}");
    }
    // Locks of `std::sync`, through a glob, an alias, a module, a renamed import.
    for (code, n) in [
        ("use std::sync::*;", 1),
        ("use std::sync as s;\nfn f() { s::Mutex::new(0); }", 1),
        (
            "use std::sync::{Arc, Mutex as M};\nfn f() { M::new(0); }",
            2,
        ),
        ("use std::sync;\ntype A = sync::RwLock<u8>;", 1),
        ("use std::sync::Condvar;", 1),
        (
            "use std::sync::Arc;\nuse parking_lot::Mutex;\nfn f() { Mutex::new(0); }",
            0,
        ),
        (
            "use std::sync::PoisonError;\nfn f() { x.lock().unwrap_or_else(PoisonError::into_inner); }",
            2,
        ),
        // A name of ours that is not std's.
        (
            "mod mine { pub struct PoisonError; }\nfn f() { mine::PoisonError; }",
            0,
        ),
    ] {
        assert_eq!(facts_of(code).std_locks, n, "{code}");
    }
    // A time compared with a period: direct, through a binding, a clock.
    for (code, n) in [
        ("fn f(at: Instant) { if at.elapsed() < EVERY {} }", 1),
        (
            "fn f(at: Instant) { let age = at.elapsed(); if age < EVERY {} }",
            1,
        ),
        ("fn f() { let now = Instant::now(); if now >= x {} }", 1),
        ("fn f() { if Instant::now() > deadline {} }", 1),
        ("fn f() { if SystemTime::now() > t {} }", 1),
        (
            "fn f(i: u32) { if i < 3 {} let took = at.elapsed(); log(took); }",
            0,
        ),
    ] {
        assert_eq!(facts_of(code).age_compares, n, "{code}");
    }
    // `host:port` taken apart by hand.
    let f = facts_of(
        "fn f(s: &str) { s.split_once(':'); s.rsplitn(2, ':'); s.find(':'); s.split(\":\"); \
         s.split('/'); }",
    );
    assert_eq!(f.colon_splits, 4);
    // The client, by any path or alias.
    for (code, n) in [
        (
            "use tokio_rustls::TlsConnector as T;\nfn f() { T::from(c); }",
            2,
        ),
        ("fn f() { hyper::client::conn::http1::handshake(io); }", 1),
        (
            "use hyper::client::conn::http1::Builder;\nfn f() { Builder::new(); }",
            2,
        ),
        ("fn f() { hyper::server::conn::http1::Builder::new(); }", 0),
        (
            "fn f() { hyper::client::conn::http2::handshake(e, io); }",
            1,
        ),
        ("use hyper_util::client::legacy::Client;", 1),
        ("fn f() { rustls::ClientConnection::new(c, n); }", 1),
    ] {
        assert_eq!(facts_of(code).client_words, n, "{code}");
    }
    assert_eq!(
        facts_of("fn f() { ClientConfig::builder(); }").trust_builders,
        1
    );
    // Randomness, with aliases resolved.
    for (code, n) in [
        ("fn f() { getrandom::fill(&mut b); }", 1),
        // The import alone is no draw; the call through it is.
        ("use getrandom as g;\nfn f() { g::fill(&mut b); }", 1),
        (
            "fn f() { Uuid::new_v4(); uuid::Uuid::now_v7(); Uuid::new_v7(); }",
            3,
        ),
        ("use rand::rngs::OsRng;", 1),
        ("fn f() { rand::rng(); }", 1),
        ("fn f() { open(\"/dev/urandom\"); }", 1),
        ("fn f() { uuid::Builder::from_random_bytes(b); }", 0),
    ] {
        assert_eq!(facts_of(code).randomness, n, "{code}");
    }
    // The places a secret is written out, and a hand `Serialize` that exposes.
    let f = facts_of(
        "fn f(p: &P) { p.sealed_form(); crate::hidden::store(a, b); }\n\
         impl Serialize for S { fn serialize(&self) { self.0.expose(); } }\n\
         impl Serialize for T { fn serialize(&self) { self.0.len(); } }",
    );
    assert_eq!(f.sealed_callers, 2);
    assert_eq!(f.serialize_exposers, ["S"]);
    // What is a test is not read.
    let f = facts_of(
        "#[cfg(test)]\nmod t { use std::sync::Mutex; fn f() { getrandom::fill(b); fs::rename(a, b); } }\n\
         #[test]\nfn x() { Uuid::new_v4(); }\n\
         #[cfg(not(test))]\nfn y() { Uuid::new_v4(); }",
    );
    assert_eq!((f.std_locks, f.renames), (0, 0));
    assert_eq!(f.randomness, 1);
}

/// What a macro's arguments hold is read: as expressions where they parse as
/// a comma-separated list (`format!`, `write!`, `println!`, `assert*!`,
/// `vec![a, b]`, `matches!` when its pattern is an expression), as tokens
/// where they do not (`select!`'s arms, `json!`, `vec![x; n]`, a pattern with a
/// guard): paths resolved through the file's imports, methods with their number
/// of arguments, string literals. One sample for each form and each detector.
#[test]
fn what_is_inside_a_macro_is_read_too() {
    use scan::facts_of;
    // Randomness: a path (aliased too), a literal, in each form.
    for code in [
        r#"fn f() { let a = format!("{}", uuid::Uuid::new_v4()); }"#,
        r#"fn f() { write!(w, "{} {}", 1, Uuid::new_v4()); }"#,
        r#"fn f() { println!("{}", getrandom::fill(&mut b)); }"#,
        r#"fn f() { assert_eq!(a, uuid::Uuid::new_v4()); }"#,
        r#"fn f() { assert!(matches!(x, Some(_)), "{}", uuid::Uuid::new_v4()); }"#,
        r#"fn f() { let v = vec![uuid::Uuid::new_v4(), b]; }"#,
        // Not a list of expressions: tokens.
        r#"fn f() { let v = vec![uuid::Uuid::new_v4(); 3]; }"#,
        r#"fn f() { let j = json!({ "id": uuid::Uuid::new_v4().to_string() }); }"#,
        r#"fn f() { let h = html! { p { (uuid::Uuid::new_v4()) } }; }"#,
        r#"fn f() { tokio::select! { x = a => { uuid::Uuid::new_v4(); } _ = b => {} } }"#,
        r#"fn f() { matches!(x, Foo::A(_) if uuid::Uuid::new_v4() == y); }"#,
        r#"fn f() { let a = format!("{}", ::getrandom::fill(&mut b)); }"#,
        "use getrandom as g;\nfn f() { format!(\"{:?}\", g::fill(&mut b)); }",
        "use uuid::Uuid as U;\nfn f() { format!(\"{}\", U::new_v4()); }",
        r#"fn f() { tokio::select! { _ = a => { open("/dev/urandom"); } } }"#,
        // A macro in an item position, in a statement, in a pattern's guard,
        // in a macro in a macro.
        r#"record! { Event = "e" { id: String = uuid::Uuid::new_v4() } }"#,
        r#"fn f() { format!("{}", format!("{}", uuid::Uuid::new_v4())); }"#,
        r#"fn f() { json!({ "a": format!("{}", uuid::Uuid::new_v4()) }); }"#,
    ] {
        assert!(facts_of(code).randomness >= 1, "{code}");
    }
    // A method or a variable named like a word is not a path to it.
    for code in [
        r#"fn f() { format!("{}", x.getrandom()); }"#,
        r#"fn f() { json!({ "k": x.rand_core() }); }"#,
        r#"fn f() { let j = json!({ "uuid": a.new_v4() }); }"#,
        r#"fn f() { format!("{}", uuid::Builder::from_random_bytes(b)); }"#,
    ] {
        assert_eq!(facts_of(code).randomness, 0, "{code}");
    }
    // Locks, renames, modes, the client, the trust, the sealed forms.
    for (code, pick) in [
        (
            r#"fn f() { format!("{:?}", std::sync::Mutex::new(1)); }"#,
            (|f: &scan::Facts| f.std_locks) as fn(&scan::Facts) -> usize,
        ),
        (
            r#"fn f() { json!({ "a": std::sync::RwLock::new(1) }); }"#,
            |f| f.std_locks,
        ),
        (
            r#"fn f() { println!("{:?}", std::fs::rename(a, b)); }"#,
            |f| f.renames,
        ),
        (
            r#"fn f() { select! { _ = a => { std::fs::rename(a, b); } } }"#,
            |f| f.renames,
        ),
        (r#"fn f() { dbg!(std::fs::set_permissions(p, m)); }"#, |f| {
            f.modes
        }),
        (r#"fn f() { json!({ "m": o.mode(0o600) }); }"#, |f| f.modes),
        (
            r#"fn f() { select! { _ = a => { o.set_mode(1); } } }"#,
            |f| f.modes,
        ),
        (
            r#"fn f() { format!("{:?}", std::os::unix::fs::PermissionsExt::from_mode(1)); }"#,
            |f| f.modes,
        ),
        (
            r#"fn f() { json!({ "c": rustls::ClientConfig::builder() }); }"#,
            |f| f.trust_builders,
        ),
        (
            r#"fn f() { assert!(ClientConfig::builder().is_ok()); }"#,
            |f| f.trust_builders,
        ),
        (
            r#"fn f() { select! { _ = a => { tokio_native_tls::TlsConnector::new(); } } }"#,
            |f| f.client_words,
        ),
        (
            r#"fn f() { format!("{:?}", hyper::client::conn::http1::handshake(io)); }"#,
            |f| f.client_words,
        ),
        (r#"fn f() { json!({ "s": p.sealed_form() }); }"#, |f| {
            f.sealed_callers
        }),
        (
            r#"fn f() { format!("{}", crate::hidden::store(a, b)); }"#,
            |f| f.sealed_callers,
        ),
        (r#"fn f() { format!("{}", a.split(':').count()); }"#, |f| {
            f.colon_splits
        }),
        (
            r#"fn f() { let t = Instant::now(); assert!(t.elapsed() < d); }"#,
            |f| f.age_compares,
        ),
        (
            r#"fn f() { let t = Instant::now(); assert!(x > 1, "{}", t.elapsed() < d); }"#,
            |f| f.age_compares,
        ),
    ] {
        assert_eq!(pick(&facts_of(code)), 1, "{code}");
    }
    // A hand `Serialize` that exposes a secret inside a macro; a `Drop` that
    // writes inside one.
    let f = facts_of(
        "impl Serialize for A { fn serialize(&self) { write!(w, \"{}\", self.0.expose()); } }\n\
         impl Serialize for B { fn serialize(&self) { json!({ \"a\": self.0.expose() }); } }\n\
         impl Serialize for C { fn serialize(&self) { format!(\"{}\", self.0.len()); } }\n\
         impl Drop for D { fn drop(&mut self) { debug_assert!({ self.0.fill(0); true }); } }\n\
         impl Drop for E { fn drop(&mut self) { select! { _ = a => { self.0.clear(); } } } }\n\
         impl Drop for F { fn drop(&mut self) { println!(\"{}\", self.0.len()); } }",
    );
    assert_eq!(f.serialize_exposers, ["A", "B"]);
    assert_eq!(f.drop_writes, ["D", "E"]);
    // What is a test is still not read, macros or not.
    let f = facts_of(
        "#[cfg(test)]\nmod t { fn f() { format!(\"{}\", Uuid::new_v4()); } }\n\
         #[test]\nfn x() { json!({ \"a\": Uuid::new_v4() }); }",
    );
    assert_eq!(f.randomness, 0);
}

/// The reader of the fields of `record_type!`, of what reads a secret out,
/// of the aliases and the `cfg`s: a sample for each, and a negative for each.
#[test]
fn the_scanner_reads_records_exposures_aliases_and_cfgs() {
    use scan::facts_of;
    // M1: a log record's field named like a secret, whatever its type; a
    // lifetime, attributes, the other fields are read; a definition that
    // makes a struct and is not read is told.
    let f = facts_of(
        "record_type! {\n\
             /// doc\n\
             Leaky<'a> = \"leaky\", Warn {\n\
                 #[serde(skip_serializing_if = \"Option::is_none\")]\n\
                 password: Option<&'a str>,\n\
                 application: &'a str,\n\
                 session_token: Hidden<String>\n\
             }\n\
         }\n\
         log::record_type! { Fine = \"fine\", Info { reason: &'static str, } }\n\
         record_type! { Empty = \"empty\", Info {} }",
    );
    assert_eq!(
        f.record_secret_fields,
        ["Leaky.password", "Leaky.session_token"]
    );
    assert!(f.unread_macros.is_empty());
    let f = facts_of("record_type! { Broken = , }");
    assert_eq!(f.unread_macros, ["record_type! (unparsed)"]);
    let f = facts_of(
        "macro_rules! record_type { () => { struct A {} } }\n\
         macro_rules! makes_fields { ($n:ident) => { pub struct $n { password: String } } }\n\
         macro_rules! plain { ($n:ident) => { fn $n() {} } }",
    );
    assert_eq!(f.unread_macros, ["makes_fields"]);
    // M2: every form of reading a secret out; a named method of another kind is
    // not one; a `serialize_with` and a `with` are counted, a `deserialize_with`
    // is not.
    for (code, n) in [
        ("fn f() { x.expose(); }", 1),
        ("fn f() { x.expose::<T>(); }", 1),
        ("fn f() { HiddenText::expose(&x); }", 1),
        ("fn f() { crate::hidden::Hidden::<String>::expose(&x); }", 1),
        (
            "use crate::hidden::HiddenText as H;\nfn f() { H::expose(&x); }",
            1,
        ),
        ("fn f() { let g = HiddenText::expose; }", 1),
        ("fn f() { format!(\"{}\", x.expose()); }", 1),
        ("fn f() { json!({ \"a\": x.expose::<String>() }); }", 1),
        ("fn f() { json!({ \"a\": H::expose(&x) }); }", 1),
        (
            "fn f() { select! { _ = a => { x.expose::<Vec<u8>>(); } } }",
            1,
        ),
        ("fn f() { x.exposed(); expose(); y.expose_all(); }", 0),
        (
            "fn f() { json!({ \"expose\": 1, \"a\": b.expose_not() }); }",
            0,
        ),
    ] {
        assert_eq!(facts_of(code).expose_calls, n, "{code}");
    }
    for (code, n) in [
        ("struct A { #[serde(serialize_with = \"f\")] a: u8 }", 1),
        ("struct A { #[serde(with = \"m\", default)] a: u8 }", 1),
        (
            "struct A { #[serde(default, serialize_with = \"f\")] a: u8, #[serde(with = \"m\")] b: u8 }",
            2,
        ),
        ("struct A { #[serde(deserialize_with = \"f\")] a: u8 }", 0),
        ("struct A { #[serde(rename = \"with\")] a: u8 }", 0),
    ] {
        assert_eq!(facts_of(code).serde_with, n, "{code}");
    }
    // L1: a `type` alias, chained or through a `use`, a qualified self path,
    // a name imported two ways.
    for code in [
        "type Id = uuid::Uuid;\nfn f() { Id::new_v4(); }",
        "use uuid::Uuid;\ntype Id = Uuid;\ntype Other = Id;\nfn f() { Other::new_v4(); }",
        "fn f() { <uuid::Uuid>::new_v4(); }",
        "use uuid::Uuid;\nfn f() { <Uuid as Default>::new_v4(); }",
        "use uuid::Uuid;\nfn f() { <Uuid>::new_v4(); }",
        "use mine::Uuid;\nfn g() { Uuid::now(); }\nmod m { use uuid::Uuid; fn f() { Uuid::new_v4(); } }",
        "type Fill = getrandom::fill;\nfn f() { Fill(&mut b); }",
    ] {
        assert!(facts_of(code).randomness >= 1, "{code}");
    }
    assert_eq!(
        facts_of("type Id = mine::Thing;\nfn f() { Id::new_v4(); }").randomness,
        0
    );
    // L2: a range's end is a path, a method's name is not.
    for code in [
        "fn f() { vec![0..getrandom::fill(&mut b)]; }",
        "fn f() { json!({ \"a\": 0..=getrandom::fill(&mut b) }); }",
        "fn f() { select! { _ = a => { for i in 0..uuid::Uuid::new_v4() {} } } }",
    ] {
        assert_eq!(facts_of(code).randomness, 1, "{code}");
    }
    assert_eq!(
        facts_of("fn f() { json!({ \"a\": x.getrandom::fill(&mut b) }); }").randomness,
        0
    );
    // L4: what is only a test, by its predicate and its path.
    for (code, n) in [
        ("#[cfg(test)]\nfn f() { Uuid::new_v4(); }", 0),
        ("#[cfg(all(test, unix))]\nfn f() { Uuid::new_v4(); }", 0),
        ("#[cfg(all(unix, test))]\nfn f() { Uuid::new_v4(); }", 0),
        ("#[test]\nfn f() { Uuid::new_v4(); }", 0),
        ("#[tokio::test]\nasync fn f() { Uuid::new_v4(); }", 0),
        ("#[sqlx::test]\nasync fn f() { Uuid::new_v4(); }", 0),
        (
            "#[cfg(test)]\nmacro_rules! m { () => { Uuid::new_v4() } }",
            0,
        ),
        (
            "#[cfg(feature = \"latest\")]\nfn f() { Uuid::new_v4(); }",
            1,
        ),
        (
            "#[cfg(feature = \"attestation\")]\nfn f() { Uuid::new_v4(); }",
            1,
        ),
        (
            "#[cfg(any(not(test), unix))]\nfn f() { Uuid::new_v4(); }",
            1,
        ),
        ("#[cfg(any(test, unix))]\nfn f() { Uuid::new_v4(); }", 1),
        ("#[cfg(not(test))]\nfn f() { Uuid::new_v4(); }", 1),
        ("#[cfg(unix)]\nfn f() { Uuid::new_v4(); }", 1),
        ("#[cfg(feature = \"test\")]\nfn f() { Uuid::new_v4(); }", 1),
    ] {
        assert_eq!(facts_of(code).randomness, n, "{code}");
    }
    // L5: a local named like a crate, a module named like a word, a type of
    // another crate: none is the thing.
    for code in [
        "fn f(rand: u8) { format!(\"{}\", rand); }",
        "fn f() { let getrandom = 1; json!({ \"a\": getrandom }); }",
        "mod http2_notes { pub fn f() {} }\nfn g() { http2_notes::f(); }",
        "mod http2 { pub fn f() {} }\nfn g() { crate::http2::f(); }",
        "use mine::PoisonError;\nfn g() { PoisonError::f(); }",
        "use mine::TlsConnector;\nfn g() { TlsConnector; }",
    ] {
        let f = facts_of(code);
        assert_eq!(
            (f.randomness, f.client_words, f.std_locks),
            (0, 0, 0),
            "{code}"
        );
    }
    assert_eq!(facts_of("fn f() { rand::random(); }").randomness, 1);
    assert_eq!(
        facts_of("fn f() { hyper::client::conn::http2::handshake(io); }").client_words,
        1
    );
    // L6: an `include!` is counted, in a function and in an item, whatever it
    // includes.
    assert_eq!(
        facts_of("mod v { include!(concat!(env!(\"OUT_DIR\"), \"/v.rs\")); }\nfn f() { include!(\"x.rs\"); }").includes,
        2
    );
    assert_eq!(facts_of("fn f() { include_str!(\"x.txt\"); }").includes, 0);
}

/// A secret is never a bare `String`, bytes or array, in a named field, an
/// enum variant's field or a tuple: the type of a secret is `Hidden`. A field
/// that holds sealed bytes, a hash, a name or a map key is not a secret, and
/// is listed so that the next one is looked at.
const BARE_SECRET_FIELDS: [(&str, usize); 11] = [
    // `EntryBounds.key`: a registry entry's key, a name (`LoginIn.password` is a `Hidden` now).
    ("crates/vibe/src/api/forms.rs", 1),
    // A Storage object's key in a call of Application code: a name, not a secret.
    ("crates/vibe/src/gateway/args.rs", 2),
    // `Info.key`: a Storage object's key.
    ("crates/vibe/src/gateway/wire.rs", 1),
    // Sealed bytes of the client secret (ciphertext).
    ("crates/vibe/src/oidc/connection.rs", 1),
    // Sealed bytes of a refresh token (ciphertext).
    ("crates/vibe/src/oidc/sessions.rs", 1),
    // `grant`: the grant's SHA-256, not the grant; `refresh_token`: sealed bytes.
    ("crates/vibe/src/oidc/tool.rs", 2),
    // The key of a recorded row of an Application's data: data, not a secret.
    ("crates/vibe/src/own_db/history.rs", 2),
    // `After.key` and `TransactionKey`: `vm.transaction_key()`, the backend's pid, the virtual transaction id and the transaction's start (read from `own_db_schema.sql`): what tells one transaction from another, a MAC's input and no secret.
    ("crates/vibe/src/own_db/migrate.rs", 2),
    // A Storage object's key: its name.
    ("crates/vibe/src/storage/key.rs", 1),
    // `Metadata.key`: a Storage object's key.
    ("crates/vibe/src/storage/mod.rs", 1),
    // A JSON key named in a refusal: a name, not a secret.
    ("crates/vibe/src/tool/test_users.rs", 4),
];

#[test]
fn a_field_named_like_a_secret_is_a_hidden_value() {
    let found = counted(&[], |f| f.bare_fields.len());
    hold(
        "a field named like a secret that is a bare `String`, bytes or array",
        "Make it a `crate::hidden::HiddenText` or `HiddenKey` (AGENTS.md, rule 18); sealed bytes or a hash \
         are not a secret and are listed with their reason",
        &found,
        &BARE_SECRET_FIELDS,
    );
}

/// A log record is not given a secret: a field of a `record_type!` named like
/// one is refused whatever its type (a record is written out whole, and a
/// `Hidden` cannot be, so a field that says secret there is a plain value
/// somebody named after one).
const RECORD_SECRET_FIELDS: [(&str, usize); 0] = [];

#[test]
fn a_log_record_has_no_field_named_like_a_secret() {
    let found = counted(&[], |f| f.record_secret_fields.len());
    hold(
        "a field of a log record named like a secret",
        "A log record says what happened and never holds a secret (AGENTS.md, rule 9): rename the \
         field for what it is, or leave it out",
        &found,
        &RECORD_SECRET_FIELDS,
    );
}

#[test]
fn a_macro_that_makes_fields_is_one_the_scanner_reads() {
    let mut unread = Vec::new();
    for (file, facts) in facts() {
        for name in &facts.unread_macros {
            unread.push(format!("{file}: {name}"));
        }
    }
    assert!(
        unread.is_empty(),
        "{}\n\nA `macro_rules!` with a `struct` in its body makes fields the secret detector does \
         not see. Teach `support/scan.rs` its grammar (as `record_type!`'s) and list it in \
         `FIELD_MACROS_READ`, or write the types out.",
        unread.join("\n")
    );
}

/// Where a secret is read out (`.expose()`, `Hidden::expose(&x)`, in a macro
/// too): every call, by file, with what the secret is used for there. A new
/// place is a new line here, and the list only shrinks. `HiddenText::as_str`
/// is the other reader; it cannot be told from any `as_str` without types and
/// is not counted.
const EXPOSE_CALLS: [(&str, usize); 22] = [
    // `InstallationKey::expose` hands the key's bytes on to the sealing; `to_base64` writes them as text for the local run's file `secret-key` (mode 0600).
    ("crates/vibe/src/credentials/key.rs", 2),
    // the key the sealing's keys are derived from, and the token that is sealed.
    ("crates/vibe/src/credentials/seal.rs", 2),
    // the two keys the identity tag is a MAC under.
    ("crates/vibe/src/executor/identity.rs", 2),
    // the role's password, sent to the database in its startup.
    ("crates/vibe/src/executor/wire.rs", 1),
    // the setup credential, given once to the person starting the program as a line of text
    // (`vibe setup` without `--json`; the `--json` line is `SetupLine`, by `hidden::store`).
    ("crates/vibe/src/main.rs", 1),
    // the client secret, to be sealed.
    ("crates/vibe/src/oidc/connection.rs", 1),
    // the sign-in's state, nonce and code, put in the redirect to the provider and read back.
    ("crates/vibe/src/oidc/mod.rs", 6),
    // the form of a call to the provider's token endpoint (code, verifier, refresh token, client secret, Basic) and the ID token's verification.
    ("crates/vibe/src/oidc/provider.rs", 7),
    // the nonce, compared in constant time with the token's.
    ("crates/vibe/src/oidc/token.rs", 1),
    // the grant in the tool's redirect and the sign-in's value (the credential answered once is `MadeView`'s, written by `hidden::store`).
    ("crates/vibe/src/oidc/tool.rs", 2),
    // the seed a sign-in's nonce, verifier and sealed state are made from.
    ("crates/vibe/src/oidc/under_way.rs", 10),
    // `Password::verifier`: the SCRAM verifier made of the password.
    ("crates/vibe/src/own_db/known.rs", 1),
    // a fresh platform password sealed, and the runtime password given to the address.
    ("crates/vibe/src/own_db/mod.rs", 2),
    // the roles' passwords sent to the database when they are made, and sealed.
    ("crates/vibe/src/own_db/provision.rs", 4),
    // the platform password the relay connects with.
    ("crates/vibe/src/own_db/relay.rs", 1),
    // the private key hashed into a certificate's mark, and read as a key.
    ("crates/vibe/src/own_tls.rs", 2),
    // the address's password given to the connection's configuration.
    ("crates/vibe/src/platform_db/address.rs", 1),
    // `Login::password`: where a check connects with it; the login is written out only through `sealed_form`.
    ("crates/vibe/src/resources/connection.rs", 1),
    // the random part of the setup credential.
    ("crates/vibe/src/setup.rs", 1),
    // the grant the browser hands the tool's port, checked for its form (its body is `SignInBody`, written by `hidden::store`).
    ("crates/vibe/src/tool/browser.rs", 1),
    // the `Bearer` header of the tool's calls (a header's value must be the text).
    ("crates/vibe/src/tool/client.rs", 1),
    // the credential's digest, made when it is checked.
    ("crates/vibe/src/tool_credentials.rs", 1),
];

#[test]
fn a_secret_is_read_out_only_where_it_is_used() {
    let found = counted(&["crates/vibe/src/hidden.rs"], |f| f.expose_calls);
    hold(
        "a call of `expose`",
        "Read a secret out only where it is used (sent to the database, compared, sealed); add the \
         place here with its reason",
        &found,
        &EXPOSE_CALLS,
    );
}

/// `#[serde(serialize_with = ..)]` and `#[serde(with = ..)]` by file: a field
/// written by a function of its own, which is how a secret could leave
/// without an `impl Serialize` that calls `expose`.
const SERDE_WITH: [(&str, usize); 10] = [
    // `hidden::store` for `LoginBody.password`, sent once in a request's body of the tool.
    ("crates/vibe/src/api/wire.rs", 1),
    // `as_text`: an entry's id written as a string (`collect_str(&i64)`).
    ("crates/vibe/src/app_logs.rs", 1),
    // `hidden::store` for `SetupLine.credential`, the setup credential printed once by
    // `vibe setup --json` (it was a `json!` of `expose`, in a file no structure test read until
    // the fence around `main.rs` was lifted: made visible here, not added; `EXPOSE_CALLS` for
    // `main.rs` fell from 2 to 1 with it).
    ("crates/vibe/src/main.rs", 1),
    // `store_password`: a Resource's login written through `sealed_form`, the
    // named place a secret is stored (`SEALED_CALLERS`).
    ("crates/vibe/src/resources/connection.rs", 1),
    // `hidden::store` for `OidcBody.client_secret`, sent once in a request's body.
    ("crates/vibe/src/tool/admin.rs", 1),
    // `hidden::store` and `hidden::store_any` for `SignInBody.verifier` and `.grant`, the body of
    // `POST /v1/tool-sign-ins`, sent once (it was a `json!` of `expose`d texts, counted under
    // `EXPOSE_CALLS` 3 and `JSON_MACRO` 2 until the closing pass: made visible here, not added).
    ("crates/vibe/src/tool/browser.rs", 2),
    // `hidden::store` for the credential in the tool's file (mode 0600).
    ("crates/vibe/src/tool/credential_file.rs", 1),
    // `hidden::store` for the secret in `dev.json` (mode 0600).
    ("crates/vibe/src/tool/local/control.rs", 1),
    // `hidden::store` for the two passwords in `state.json` (mode 0600).
    ("crates/vibe/src/tool/local/postgres.rs", 2),
    // `hidden::store` for `MadeView.credential`, the credential answered once to the person who
    // asked for it, by `POST /v1/tool-credentials` and by a confirmed sign-in of the tool (moved
    // here from `api/credentials.rs`, where it was counted, so that `oidc/tool.rs` writes the same
    // type instead of a `json!` of `expose`).
    ("crates/vibe/src/tool_credentials.rs", 1),
];

/// A file with a `serialize_with` that also calls `expose`, with what each
/// does: `resources/connection.rs`'s `store_password` calls `sealed_form`
/// only; the `expose` there is `Login::password`, a getter for the checks.
/// `tool/browser.rs`'s `expose` checks the form of the grant a browser hands
/// the tool's port, and its `serialize_with`s are `hidden::store`'s.
/// `tool_credentials.rs`'s `expose` makes a presented credential's digest,
/// and its `serialize_with` is `hidden::store`'s. `main.rs`'s `expose` prints
/// the setup credential as text (`vibe setup` without `--json`), and its
/// `serialize_with` is `hidden::store`'s for the `--json` line.
const SERDE_WITH_AND_EXPOSE: [&str; 4] = [
    "crates/vibe/src/main.rs",
    "crates/vibe/src/resources/connection.rs",
    "crates/vibe/src/tool/browser.rs",
    "crates/vibe/src/tool_credentials.rs",
];

#[test]
fn a_field_is_written_by_a_function_of_its_own_only_where_it_is_listed() {
    let found = counted(&[], |f| f.serde_with);
    hold(
        "a `serialize_with` or `with` attribute",
        "A function that writes a field out may write a secret: list it here with what it writes, \
         and it may call no `expose`",
        &found,
        &SERDE_WITH,
    );
    for (file, facts) in facts() {
        assert!(
            facts.serde_with == 0
                || facts.expose_calls == 0
                || file.ends_with("hidden.rs")
                || SERDE_WITH_AND_EXPOSE.contains(&file.as_str()),
            "{file} has a `serialize_with` or `with` and calls `expose`: a secret may be written by it"
        );
    }
}

/// `include!`: code outside the scan.
const INCLUDES: [(&str, usize); 0] = [];

#[test]
fn no_code_is_included_that_the_scan_does_not_read() {
    let found = counted(&[], |f| f.includes);
    hold(
        "an `include!`",
        "Code included from another file is not read by these tests; write it as a module",
        &found,
        &INCLUDES,
    );
}

/// Where a `Drop` writes to something: a count or a flag released, never a
/// buffer that held a secret (`engine/src/local.rs`: a hold on a bound; `sent.rs`: a
/// body's control; `shares.rs`: a count of users).
const WIPES_ALLOWED: [(&str, usize); 3] = [
    ("crates/engine/src/local.rs", 1),
    ("crates/vibe/src/sent.rs", 1),
    ("crates/vibe/src/shares.rs", 1),
];

/// A secret overwritten by hand, or a `Drop` that writes to what it drops.
#[test]
fn nothing_is_overwritten_by_hand() {
    let wiped = counted(&["crates/vibe/src/hidden.rs"], |f| {
        f.wipes + f.drop_writes.len()
    });
    hold(
        "a buffer overwritten by hand (a loop, `fill`, `write_volatile`, a `Drop` that writes)",
        "A secret is a `crate::hidden::Hidden`, overwritten by `zeroize` when it is dropped \
         (AGENTS.md, rule 18); a buffer that holds one is a `zeroize::Zeroizing`",
        &wiped,
        &WIPES_ALLOWED,
    );
    let compared = counted(&["crates/vibe/src/hidden.rs"], |f| {
        f.serialize_exposers.len()
    });
    hold(
        "a hand `impl Serialize` that calls `expose`",
        "A secret is written only through `Hidden::sealed_form` (AGENTS.md, rule 18)",
        &compared,
        &[],
    );
    let mut constant_time = BTreeMap::new();
    for (file, code) in outside("crates/vibe/src/hidden.rs") {
        let n = code.matches("ConstantTimeEq").count() + code.matches(".ct_eq(").count();
        if n > 0 {
            constant_time.insert(file, n);
        }
    }
    hold(
        "a constant-time comparison written outside `hidden`",
        "Two secrets are compared with `Hidden::same` (AGENTS.md, rule 18)",
        &constant_time,
        &[],
    );
}

/// Where `Hidden::sealed_form` and `hidden::store` are called: the places a
/// secret is written out, sealed or stored.
const SEALED_CALLERS: [(&str, usize); 2] = [
    // `Password::sealed_form`, the password's own method that asks `Hidden`.
    ("crates/vibe/src/platform_db/address.rs", 1),
    // `store_password`, where a Resource's login is sealed whole in the platform database.
    ("crates/vibe/src/resources/connection.rs", 1),
];

#[test]
fn a_secret_is_written_out_only_where_it_is_sealed_or_stored() {
    let found = counted(&["crates/vibe/src/hidden.rs"], |f| f.sealed_callers);
    hold(
        "a call of `sealed_form` or `hidden::store`",
        "Write a secret out only where it is sealed or stored (AGENTS.md, rule 18); add the place \
         here with its reason",
        &found,
        &SEALED_CALLERS,
    );
}

/// Counts of `needles` in each file's code, outside `home`.
fn counted_outside(home: &str, needles: &[&str]) -> BTreeMap<String, usize> {
    let mut found = BTreeMap::new();
    for (file, code) in outside(home) {
        let n: usize = needles
            .iter()
            .map(|needle| code.matches(needle).count())
            .sum();
        if n > 0 {
            found.insert(file, n);
        }
    }
    found
}

#[test]
fn the_session_mac_is_written_once_for_each_domain() {
    let found = counted_outside(
        "crates/vibe/src/executor/identity.rs",
        &["vm.ctx v1", "vm.rewrite v1"],
    );
    hold(
        "a domain word of the identity's MAC outside `executor/identity.rs`",
        "The tag of an attached identity is `IdentityKey::tag`, the one function (AGENTS.md, rule 20)",
        &found,
        &[],
    );
    let identity = sources()
        .into_iter()
        .find(|(file, _)| file == "crates/vibe/src/executor/identity.rs")
        .unwrap()
        .1;
    for domain in ["\"vm.ctx v1\\n\"", "\"vm.rewrite v1\\n\""] {
        assert_eq!(identity.matches(domain).count(), 1, "{domain}");
    }
    assert_eq!(identity.matches(".chain_update(self.k1").count(), 1);
    assert_eq!(identity.matches(".chain_update(self.k2").count(), 1);
}

#[test]
fn the_sign_in_state_is_laid_out_in_one_type_each() {
    let under_way = sources()
        .into_iter()
        .find(|(file, _)| file == "crates/vibe/src/oidc/under_way.rs")
        .unwrap()
        .1;
    // One writer and one reader of each layout: the `began` word is written
    // and read where `ApplicationLayout` and `ToolLayout` are.
    assert_eq!(under_way.matches("struct ApplicationLayout").count(), 1);
    assert_eq!(under_way.matches("struct ToolLayout").count(), 1);
    assert_eq!(
        under_way.matches("to_be_bytes()").count(),
        3,
        "`began` twice, the tool's `port`"
    );
    assert_eq!(
        under_way.matches("split_first_chunk::<8>").count(),
        2,
        "one reader each"
    );
    assert_eq!(under_way.matches("fn read(").count(), 2);
    assert_eq!(under_way.matches("fn read_tool(").count(), 0);
}

/// Randomness named outside `random`, through any path, alias or glob:
/// `getrandom`, `rand`, `OsRng`, `SystemRandom`, `Uuid::new_v4` and its
/// kin, a literal `/dev/urandom`.
const RANDOMNESS_OUTSIDE: [(&str, usize); 0] = [];

#[test]
fn randomness_comes_from_the_random_module() {
    let found = counted(&["crates/vibe/src/random.rs"], |f| f.randomness);
    hold(
        "a source of randomness named outside `random`",
        "Ask `crate::random` (`bytes`, `hex`, `uuid`); it is the one source and gives the one \
         error, `NoRandomness` (AGENTS.md, rule 19)",
        &found,
        &RANDOMNESS_OUTSIDE,
    );
}

/// Conversions written out beside a crate or a home that does them: base64's
/// alphabet, hex digits read by hand.
const BY_HAND_CONVERSIONS: [&str; 4] = [
    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
    "from_str_radix(",
    ".to_digit(16)",
    "from_digit(",
];

/// Where a conversion is still written by hand: nowhere. The percent
/// decoder reads its two digits with `crate::hex::byte` (strict about them,
/// which `percent_decode` is not: it passes a broken escape on).
const BY_HAND_ALLOWED: [(&str, usize); 0] = [];

#[test]
fn conversions_are_a_crate_s_or_a_home_s_and_not_written_again() {
    let found = counted_outside("crates/vibe/src/host_port.rs", &BY_HAND_CONVERSIONS);
    hold(
        "a conversion written by hand (base64's alphabet, hex digits)",
        "Use the `base64` or `data-encoding` crate, `crate::hex` or `crate::percent` (AGENTS.md, rule 21)",
        &found,
        &BY_HAND_ALLOWED,
    );
}

/// Where a `host:port` is still taken apart by hand (`split_once(':')`,
/// `rsplitn(2, ':')`, `find(':')`, in any form with a `":"`): `host_port::split`
/// is the one.
const COLON_SPLITS_ALLOWED: [(&str, usize); 3] = [
    // `host_name`: keeps what `host_port::split` would change (ADR 0033, `host_name_is_what_it_was`).
    ("crates/vibe/src/ingress.rs", 1),
    // The Postgres address's strict parser: its refusals differ from `split`'s on purpose (ADR 0033).
    ("crates/vibe/src/platform_db/address.rs", 1),
    // `header` of `vibe request`: splits an HTTP header line `name: value` at its first colon.
    // It is no `host:port`; `host_port::split` cuts at the last colon and knows brackets.
    ("crates/vibe/src/tool/local/mod.rs", 1),
];

#[test]
fn a_host_and_port_are_split_by_host_port() {
    let found = counted(&["crates/vibe/src/host_port.rs"], |f| f.colon_splits);
    hold(
        "a `host:port` taken apart at a colon by hand",
        "Use `crate::host_port::split` (AGENTS.md, rule 21); where a caller's rule differs, say why beside it",
        &found,
        &COLON_SPLITS_ALLOWED,
    );
}

/// The writers of text that a URL's text could be put together in: a format
/// macro, `concat!`, and `push_str`.
const TEXT_WRITERS: [&str; 6] = [
    "format!(",
    "write!(",
    "writeln!(",
    "format_args!(",
    "concat!(",
    "push_str(",
];

/// The string literals of the call that opens at `open` (the index of its
/// `(`), up to the parenthesis that closes it; `None` when it does not close.
fn call_literals(chars: &[char], open: usize) -> Option<Vec<String>> {
    let mut depth = 0_usize;
    let mut literals = Vec::new();
    let mut i = open;
    while i < chars.len() {
        match chars[i] {
            '"' => {
                let mut text = String::new();
                i += 1;
                while i < chars.len() && chars[i] != '"' {
                    if chars[i] == '\\' {
                        i += 1;
                    }
                    if let Some(c) = chars.get(i) {
                        text.push(*c);
                    }
                    i += 1;
                }
                literals.push(text);
            }
            '(' | '[' | '{' => depth += 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(literals);
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

/// How many calls of [`TEXT_WRITERS`] in `code` hold a literal with `://`:
/// a URL's text put together by hand.
fn url_writers(code: &str) -> usize {
    let chars: Vec<char> = code.chars().collect();
    let text: String = chars.iter().collect();
    let mut found = 0;
    for writer in TEXT_WRITERS {
        for (at, _) in text.match_indices(writer) {
            // A writer of its own name, not the end of a longer one
            // (`my_format!(`).
            let before = text[..at].chars().next_back();
            if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            let open = text[..at + writer.len() - 1].chars().count();
            if call_literals(&chars, open)
                .is_some_and(|literals| literals.iter().any(|l| l.contains("://")))
            {
                found += 1;
            }
        }
    }
    found
}

#[test]
fn the_reader_of_url_writers_reads_what_it_should() {
    for (code, expected) in [
        (r#"let a = format!("{scheme}://{host}");"#, 1),
        (r#"let a = format!("http://{}.{}{}", a, b, c);"#, 1),
        (r#"write!(out, "https://{h}")?;"#, 1),
        (r#"text.push_str("://");"#, 1),
        (r#"let a = concat!("http", "://", "x");"#, 1),
        (r#"let a = format!("{} {}", f(x), "://");"#, 1),
        (r#"let a = format!("{} {}", policy, address.text());"#, 0),
        (r#"let a = format!("{host}:{port}");"#, 0),
        (r#"if s.starts_with("https://") {}"#, 0),
        (r#"let a = my_format!("https://{x}");"#, 0),
        (r#"let a = format!("a \" b {}", "x");"#, 0),
    ] {
        assert_eq!(url_writers(code), expected, "{code}");
    }
}

/// Where a URL's text is still put together outside `origin::Address`: the
/// texts for a person that show the form of an address (`https://<host>`),
/// which are sentences, not addresses.
const URL_WRITERS_ALLOWED: [(&str, usize); 1] = [
    // `invalid_issuer`'s message of the `invalid-issuer` refusal: "give
    // https://<host>..., or http:// on a loopback host", the form of an
    // issuer said to a person, with `{why}` in it; no address is written.
    ("crates/vibe/src/oidc/connection.rs", 1),
];

#[test]
fn an_address_is_written_by_origin_address() {
    let mut found = BTreeMap::new();
    for (file, code) in outside("crates/vibe/src/origin.rs") {
        let n = url_writers(&code);
        if n > 0 {
            found.insert(file, n);
        }
    }
    hold(
        "a URL's text put together by a format macro or push_str",
        "Write it with `crate::origin::Address` (AGENTS.md, rule 21): a scheme, a host, a port and a path, in one writer",
        &found,
        &URL_WRITERS_ALLOWED,
    );
}

/// A file mode written by hand: an octal literal of three or four digits
/// (`0o600`, `0o6_00`, `0o640_u32`) anywhere, and any number written in the
/// call of `mode(` or `from_mode(` (`.mode(384)`, `from_mode(0x180)`): a
/// mode is a name from `disk`.
fn octal_modes(code: &str) -> usize {
    let mut found = 0;
    let mut rest = code;
    while let Some(at) = rest.find("0o") {
        let after = &rest[at + 2..];
        let digits = after
            .chars()
            .take_while(|c| ('0'..='7').contains(c) || *c == '_')
            .filter(|c| *c != '_')
            .count();
        let before = rest[..at].chars().next_back();
        let part_of_word = before.is_some_and(|c| c.is_alphanumeric() || c == '_');
        if (3..=4).contains(&digits) && !part_of_word {
            found += 1;
        }
        rest = after;
    }
    // A number given straight to a mode call, in any base.
    for call in ["mode(", "from_mode("] {
        for (at, _) in code.match_indices(call) {
            let before = code[..at].chars().next_back();
            if before.is_some_and(|c| c.is_alphanumeric() || c == '_') {
                continue;
            }
            let argument = code[at + call.len()..].trim_start();
            let literal = argument.starts_with(|c: char| c.is_ascii_digit());
            // `0o` was counted above.
            if literal && !argument.starts_with("0o") {
                found += 1;
            }
        }
    }
    found
}

#[test]
fn the_reader_of_octal_modes_reads_what_it_should() {
    assert_eq!(
        octal_modes(".mode(0o700) and from_mode(0o600) 0o640_u32"),
        3
    );
    assert_eq!(octal_modes("let x = 0o7; let y = 0o12345; 0b0o600"), 0);
    // The bypasses: underscores in the digits, a decimal or hex number given
    // to a mode call; a name is not a finding.
    assert_eq!(octal_modes("let m = 0o6_00;"), 1);
    assert_eq!(
        octal_modes("options.mode(384); Permissions::from_mode(0x180);"),
        2
    );
    assert_eq!(octal_modes("options.mode(PRIVATE_FILE); x.mode(mode);"), 0);
}

/// Where a mode is still an octal literal and where a file is still written
/// by hand beside `disk`: nowhere.
const OCTAL_MODES_ALLOWED: [(&str, usize); 0] = [];

#[test]
fn a_mode_is_a_name_from_disk_and_not_an_octal_literal() {
    let mut found = BTreeMap::new();
    for (file, code) in outside("crates/vibe/src/disk.rs") {
        let n = octal_modes(&code);
        if n > 0 {
            found.insert(file, n);
        }
    }
    let allowed: Vec<(&str, usize)> = OCTAL_MODES_ALLOWED
        .iter()
        .copied()
        .filter(|(_, n)| *n > 0)
        .collect();
    hold(
        "a file mode written as an octal literal",
        "Name it in `crate::disk` (`PRIVATE_FILE`, `PRIVATE_FOLDER`, `STORAGE_FILE`, ...) with its \
         reason (AGENTS.md, rule 22)",
        &found,
        &allowed,
    );
}

/// Where a `rename` is called by hand, through any path, alias or glob of
/// `std::fs` or `tokio::fs`: `disk::write_atomic` is the one.
const ATOMIC_WRITES_ALLOWED: [(&str, usize); 0] = [];

#[test]
fn a_file_lands_through_write_atomic_and_not_a_rename_written_again() {
    let found = counted(&["crates/vibe/src/disk.rs"], |f| f.renames);
    hold(
        "a rename onto a target (an atomic write by hand)",
        "Write through `crate::disk::write_atomic`: the temporary file, the mode, the sync, the \
         rename and the cleanup are its (AGENTS.md, rule 22)",
        &found,
        &ATOMIC_WRITES_ALLOWED,
    );
}

/// Where a mode is set by hand whatever its argument: `set_permissions`,
/// `from_mode`, `.mode(..)`, `.set_mode(..)`. A mode is a named one of `disk`.
const MODE_CALLS_ALLOWED: [(&str, usize); 0] = [];

#[test]
fn a_mode_is_set_by_disk_and_by_nothing_else() {
    let found = counted(&["crates/vibe/src/disk.rs"], |f| f.modes);
    hold(
        "a mode set by hand (`set_permissions`, `from_mode`, `.mode(..)`)",
        "Name it in `crate::disk` and ask it for the file or the folder (AGENTS.md, rule 22)",
        &found,
        &MODE_CALLS_ALLOWED,
    );
}

/// Where a lock of `std::sync` is still named (a path, a glob, an alias, a
/// renamed import) or a poisoned one recovered by hand: nowhere in the
/// program since 2026-11-30 (the engine and the runner were the last).
/// `clippy.toml` bans the types too (since 2026-11-30); the black-box
/// harness, which this test does not read and which holds std locks, is
/// linted by its own `blackbox/clippy.toml` without them.
const STD_LOCKS_ALLOWED: [(&str, usize); 0] = [];

#[test]
fn a_lock_is_parking_lot_s_and_a_poisoned_one_is_not_recovered_by_hand() {
    let found = counted(&[], |f| f.std_locks);
    hold(
        "a lock of `std::sync` or a poisoned one recovered by hand",
        "Use `parking_lot::{Mutex, RwLock}`: they do not poison, so `.lock()` is the whole call \
         (AGENTS.md, rule 23). No lock is held across an await (rule 5)",
        &found,
        &STD_LOCKS_ALLOWED,
    );
}

/// Where a `sleep(..).await` is inside a `loop`, `while` or `for`: a wait
/// written as look, pause, look again. What is waited for outside the program
/// is `crate::wait::until` or `forever`, and what happens inside it wakes the
/// waiter (`Notify`, `watch`, a joined task). The rest are pauses that are
/// right by hand, each with its reason; the list only shrinks.
const SLEEP_LOOPS_ALLOWED: [(&str, usize); 4] = [
    // `RETRY_AFTER` before a new pass of the relay when it was asked again while it ran: a fixed pause bounded by the loop's owner, nothing to grow.
    ("crates/vibe/src/own_db/relay.rs", 1),
    // `RELOAD_PAUSE` until a reload of the list succeeds, the loop held by a `Weak`: a fixed pause, no deadline.
    ("crates/vibe/src/outbound/mod.rs", 1),
    // 50 ms after an accept error (a file limit, say) so that the loop does not spin: a fixed pause.
    ("crates/vibe/src/server.rs", 1),
    // `vibe logs --follow` polls the log on purpose, every `POLL`, until it is interrupted.
    ("crates/vibe/src/tool/logs.rs", 1),
];

#[test]
fn a_wait_is_not_a_loop_of_looks_and_pauses() {
    let found = counted(&["crates/vibe/src/wait.rs"], |f| f.sleep_loops);
    hold(
        "a `sleep(..).await` in a loop",
        "Wait for a thing outside the program with `crate::wait::until` (or `forever`), and for one \
         inside it on an event (`Notify`, `watch`, a joined task); a fixed pause that is right by \
         hand is listed here with its reason (AGENTS.md, rule 7)",
        &found,
        &SLEEP_LOOPS_ALLOWED,
    );
}

#[test]
fn the_check_for_sleeps_in_loops_reads_what_it_should() {
    use scan::facts_of;
    for (code, n) in [
        ("async fn f() { loop { tokio::time::sleep(d).await; } }", 1),
        ("async fn f() { while x() { sleep(d).await; } }", 1),
        (
            "async fn f() { for _ in 0..3 { time::sleep(d).await; } }",
            1,
        ),
        // Nested loops count the sleep once.
        ("async fn f() { loop { while y() { sleep(d).await; } } }", 1),
        // `sleep_until`, an alias, a name bound to a sleep, a thread's sleep.
        (
            "async fn f() { loop { tokio::time::sleep_until(t).await; } }",
            1,
        ),
        (
            "use tokio::time::sleep as nap;\nasync fn f() { loop { nap(d).await; } }",
            1,
        ),
        (
            "use tokio::time::sleep_until as until;\nasync fn f() { loop { until(t).await; } }",
            1,
        ),
        ("async fn f() { loop { let s = sleep(d); s.await; } }", 1),
        ("fn f() { loop { std::thread::sleep(d); } }", 1),
        (
            "use std::thread;\nfn f() { while x() { thread::sleep(d); } }",
            1,
        ),
        (
            "use std::thread::sleep;\nfn f() { for _ in 0..3 { sleep(d); } }",
            1,
        ),
        // A thread's sleep outside a loop, and a future awaited that is no sleep.
        ("fn f() { std::thread::sleep(d); }", 0),
        ("async fn f() { loop { let s = other(d); s.await; } }", 0),
        ("async fn f() { let s = sleep(d); loop { s2.await; } }", 0),
        // Not in a loop, a timer in a `select!`, or a sleep not awaited here.
        ("async fn f() { sleep(d).await; }", 0),
        (
            "async fn f() { loop { tokio::select! { () = sleep(d) => {} } } }",
            0,
        ),
        ("async fn f() { loop { let s = sleep(d); } }", 0),
        // A function inside a loop starts again outside it; a test is skipped.
        ("async fn f() { sleep(d).await; loop { break; } }", 0),
        (
            "#[cfg(test)]\nmod t { async fn f() { loop { sleep(d).await; } } }",
            0,
        ),
    ] {
        assert_eq!(facts_of(code).sleep_loops, n, "{code}");
    }
}

/// Where a time is compared with `<`, `>`, `<=` or `>=` outside `throttle`:
/// a deadline is not a mark (a deadline is an instant that is waited for, and
/// is held by the caller), a cache keeps a value with its age, and a map of
/// marks has one for each kind; none is one "at most once in this time".
const THROTTLES_ALLOWED: [(&str, usize); 16] = [
    // A deadline.
    ("crates/vibe/src/credentials.rs", 2),
    // A deadline: the request's own end, past which a printed line the full
    // queue cannot take is dropped (a synchronous callback, no timer).
    ("crates/engine/src/host.rs", 1),
    // What was kept and for how long (a cache with its age).
    ("crates/vibe/src/oidc/provider.rs", 2),
    // A deadline: the call's own 30 seconds.
    ("crates/vibe/src/outbound/wire.rs", 1),
    // A deadline.
    ("crates/vibe/src/resources/read_back.rs", 2),
    // A map of marks, one for each kind of accept failure said: a `Throttle` is one mark.
    ("crates/vibe/src/server.rs", 1),
    // A map of marks, one for each kind said.
    ("crates/vibe/src/shares.rs", 2),
    // States of an enum that hold their own time (opened, closed, said).
    ("crates/vibe/src/storage/directory.rs", 5),
    // A deadline (`given_up` or `at`).
    ("crates/vibe/src/storage/mod.rs", 1),
    // A deadline.
    ("crates/vibe/src/structure/definition.rs", 1),
    // A deadline.
    ("crates/vibe/src/structure/mod.rs", 1),
    // A deadline of the sign-in (`now >= deadline`, twice).
    ("crates/vibe/src/tool/browser.rs", 2),
    // A measured duration against a threshold to say it is slow (`took > SLOW_LOOK`), not a mark.
    ("crates/vibe/src/tool/local/dev.rs", 1),
    // A file's age against the time after which a killed download's leftover is removed (`age > STALE_AFTER`), read from the file's mtime: not a mark of the tool's own.
    ("crates/vibe/src/tool/local/download.rs", 1),
    // How long a connection retry has waited (`waited < READY_WAIT`, `waited < REFUSED_WAIT`): the probe says when to give up, and it is no "at most once" mark.
    ("crates/vibe/src/tool/local/postgres.rs", 2),
    // A deadline waited for (`now >= deadline` in `wait::until`), the one loop of looks and pauses.
    ("crates/vibe/src/wait.rs", 1),
];

#[test]
fn at_most_once_in_a_time_is_a_throttle() {
    let found = counted(&["crates/vibe/src/throttle.rs"], |f| f.age_compares);
    hold(
        "a time compared with a period by hand",
        "Ask a `crate::throttle::Throttle` (`claim`, `is_due`, `mark`) (AGENTS.md, rule 24)",
        &found,
        &THROTTLES_ALLOWED,
    );
}

#[test]
fn a_hidden_value_has_no_equality_and_no_blanket_serialize() {
    let hidden = sources()
        .into_iter()
        .find(|(file, _)| file == "crates/vibe/src/hidden.rs")
        .unwrap()
        .1;
    for banned in [
        "PartialEq for Hidden",
        "Eq for Hidden",
        "Serialize for Hidden",
        "derive(PartialEq",
        "Display for Hidden",
    ] {
        assert!(
            !hidden.contains(banned),
            "`Hidden` must not have `{banned}` (AGENTS.md, rule 18)"
        );
    }
    assert!(
        hidden.contains("Serialize for Stored"),
        "the one place a secret is written"
    );
}

/// A client handshake, a TLS connector, http2, `hyper_util`'s client or a
/// `rustls` client connection named outside `client`, through any path or
/// alias.
const CLIENT_OUTSIDE: [(&str, usize); 0] = [];

#[test]
fn an_http_client_call_is_made_of_the_client_module() {
    let found = counted(&["crates/vibe/src/client.rs"], |f| f.client_words);
    hold(
        "a client handshake, TLS connector or http2 named outside `client`",
        "Use `crate::client` (`tls`, `handshake`, `exchange_whole`, `read_bounded`) (AGENTS.md, rule 25)",
        &found,
        &CLIENT_OUTSIDE,
    );
}

/// The trust configuration of a TLS client has one home: `crate::trust`
/// (`client_config`, the authorities of Mozilla's roots and `VIBE_CA_FILE`).
/// Another `ClientConfig::builder` is a client that trusts something else.
const TRUST_BUILDERS_ALLOWED: [(&str, usize); 0] = [];

#[test]
fn the_trust_of_a_tls_client_is_built_in_trust() {
    let found = counted(&["crates/vibe/src/trust.rs"], |f| f.trust_builders);
    hold(
        "a `ClientConfig::builder` outside `trust`",
        "Ask `crate::trust::client_config` (AGENTS.md, rule 25)",
        &found,
        &TRUST_BUILDERS_ALLOWED,
    );
}
