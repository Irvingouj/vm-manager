//! One formal mechanism a concern (AGENTS.md, rules 18 to 28; docs/adr/0033):
//! this reads the program's source and fails on the way a concern was done
//! by hand before its one home existed:
//!
//! - H9, a secret: a hand `impl Debug`/`Display` for a type whose name or
//!   field says secret, password, key, token or credential; `fill(0)`; a
//!   constant-time comparison outside `hidden`;
//! - H26, the MAC of an Application's session: its domain words written in
//!   Rust once each, in `executor/identity.rs`;
//! - H27, the sealed sign-in state: its layouts written and read in one
//!   type each;
//! - H17, randomness: `getrandom`, `ring::rand` and `Uuid::new_v4` outside
//!   `random`;
//!
//! The exceptions that remain are named below with their number, and the
//! number must be exact: one that is removed makes the test fail until the
//! number is lowered, so the lists only shrink. Each remaining exception is
//! in a folder another effort is rewriting (the API, the Dashboard, OIDC,
//! the tool), and goes when that is done.
//!
//! Files only: nothing is built. Not read: vendored code and test modules.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    clippy::string_slice,
    reason = "test code: a failed expectation is a failing test"
)]

use std::collections::BTreeMap;
use std::fs;

mod support;
use support::{code_of, root, rust_files};

/// The program's source that is read: its path from the repository's root
/// and its text without comments and without its test module.
fn sources() -> Vec<(String, String)> {
    let mut files = Vec::new();
    for folder in ["crates/vibe/src", "crates/authz/src"] {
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

/// The text of the block that opens at the first `{` of `text`, to its
/// matching `}` (braces inside a string literal are not counted).
fn block_of(text: &str) -> &str {
    let mut depth = 0_usize;
    let mut in_string = false;
    let mut escaped = false;
    let mut start = None;
    for (i, c) in text.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_string = false;
            }
            continue;
        }
        match c {
            '"' => in_string = true,
            '{' => {
                if start.is_none() {
                    start = Some(i);
                }
                depth += 1;
            }
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0
                    && let Some(start) = start
                {
                    return &text[start..=i];
                }
            }
            _ => {}
        }
    }
    text
}

/// The types that `impl Debug for` or `impl Display for` is written by hand
/// for, in `code`, that say secret by their name or a member's, and whose
/// impl either writes a word of hiding (the way a secret was hidden before
/// `Hidden`) or reads a member that says secret (the way it would be
/// shown). An impl that shows a chosen part of a type that holds a secret,
/// and reads no member that says so, is not this.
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
        let body = block_of(&code[at..]);
        let hides = body.contains("hidden") || body.contains("(..)\"");
        let reads = body
            .split(|c: char| !(c.is_alphanumeric() || c == '_' || c == '.'))
            .any(|word| word.starts_with("self.") && says_secret(word));
        if hides || reads {
            found.push(name);
        }
    }
    found
}

/// Where a hand `Debug` or `Display` of a secret is still written, by file:
/// each is a type in a folder that is being rewritten.
const HAND_SHOWN_SECRETS: [(&str, usize); 0] = [];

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
                impl fmt::Debug for Pool { fn f() { f.debug_struct(\"Pool\").finish_non_exhaustive() } }";
    assert_eq!(
        hand_shown_secrets(code),
        ["Password", "Target", "Holder", "Keyed"]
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

/// Overwriting a secret by hand: the compiler may drop a write nobody reads
/// after. `zeroize` (in `Hidden`) is the one way.
fn hand_wipes(code: &str) -> usize {
    code.matches(".fill(0)").count()
        + code.matches(".fill(0_u8)").count()
        + code.matches("impl Drop for").count()
            * usize::from(code.contains("zeroize") || code.contains(".fill("))
}

#[test]
fn the_reader_of_hand_wipes_reads_what_it_should() {
    assert_eq!(hand_wipes("bytes.fill(0);\nother.fill(0_u8);"), 2);
    assert_eq!(hand_wipes("let x = 1;"), 0);
}

#[test]
fn nothing_is_overwritten_by_hand_and_nothing_is_compared_outside_hidden() {
    let mut wiped = BTreeMap::new();
    for (file, code) in outside("crates/vibe/src/hidden.rs") {
        let n = hand_wipes(&code);
        if n > 0 {
            wiped.insert(file, n);
        }
    }
    hold(
        "`fill(0)` on a buffer",
        "A secret is a `crate::hidden::Hidden`, overwritten by `zeroize` when it is dropped \
         (AGENTS.md, rule 18); a buffer that holds one is a `zeroize::Zeroizing`",
        &wiped,
        &[],
    );
    let mut compared = BTreeMap::new();
    for (file, code) in outside("crates/vibe/src/hidden.rs") {
        let n = code.matches("ConstantTimeEq").count() + code.matches(".ct_eq(").count();
        if n > 0 {
            compared.insert(file, n);
        }
    }
    hold(
        "a constant-time comparison written outside `hidden`",
        "Two secrets are compared with `crate::hidden::same` (AGENTS.md, rule 18)",
        &compared,
        &[],
    );
}

/// The tuple structs in `code` whose name says secret, password or
/// credential and that hold the value itself: `struct X(String)`,
/// `struct X(Vec<u8>)`, `struct X([u8; N])`, with or without `pub`.
fn bare_secret_types(code: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (at, _) in code.match_indices("struct ") {
        let rest = &code[at + "struct ".len()..];
        let name: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        let lower = name.to_ascii_lowercase();
        if !["secret", "password", "credential"]
            .iter()
            .any(|w| lower.contains(w))
        {
            continue;
        }
        let Some(inside) = rest[name.len()..].strip_prefix('(') else {
            continue;
        };
        let inside = inside.trim_start();
        let inside = inside
            .strip_prefix("pub(super)")
            .or_else(|| inside.strip_prefix("pub(crate)"))
            .or_else(|| inside.strip_prefix("pub"))
            .unwrap_or(inside);
        let held = inside.split(')').next().unwrap_or("").trim();
        if held == "String"
            || held == "Vec<u8>"
            || (held.starts_with("[u8;") && held.ends_with(']'))
        {
            found.push(name);
        }
    }
    found
}

/// Where a secret is still a type of its own over a bare `String` or
/// bytes: each is in the tool, which another effort is rewriting.
const BARE_SECRET_TYPES: [(&str, usize); 3] = [
    ("crates/vibe/src/tool/credential_file.rs", 1),
    ("crates/vibe/src/tool/local/control.rs", 1),
    ("crates/vibe/src/tool/local/postgres.rs", 1),
];

#[test]
fn the_reader_of_bare_secret_types_reads_what_it_should() {
    let code = "pub struct Secret(String);\n\
                pub(super) struct ControlSecret(pub(super) String);\n\
                struct Password(HiddenText);\n\
                struct StoredPassword(Option<String>);\n\
                struct Credential([u8; 32]);\n\
                struct Plain(String);\n\
                struct Passwords { a: String }";
    assert_eq!(
        bare_secret_types(code),
        ["Secret", "ControlSecret", "Credential"]
    );
}

#[test]
fn a_secret_is_a_hidden_value_and_not_a_bare_string() {
    let mut found = BTreeMap::new();
    for (file, code) in sources() {
        let bare = bare_secret_types(&code);
        if !bare.is_empty() {
            found.insert(file, bare.len());
        }
    }
    hold(
        "a secret type that holds a bare `String` or bytes",
        "A secret holds a `crate::hidden::HiddenText` or `HiddenKey` (AGENTS.md, rule 18)",
        &found,
        &BARE_SECRET_TYPES,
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

/// Randomness from three sources, written again where it was needed.
const RANDOMNESS_WORDS: [&str; 4] = [
    "getrandom::",
    "SystemRandom",
    "SecureRandom",
    "Uuid::new_v4",
];

/// Where a source of randomness is still named outside `random`: the
/// tool's local run, the request ids of `hosts` and `ingress`, the
/// transaction names of the gateway.
const RANDOMNESS_OUTSIDE: [(&str, usize); 9] = [
    ("crates/vibe/src/gateway/transaction.rs", 2),
    ("crates/vibe/src/hosts.rs", 1),
    ("crates/vibe/src/ingress.rs", 1),
    ("crates/vibe/src/tool/local/control.rs", 2),
    ("crates/vibe/src/tool/local/download.rs", 2),
    ("crates/vibe/src/tool/local/mod.rs", 2),
    ("crates/vibe/src/tool/local/postgres.rs", 1),
    ("crates/vibe/src/tool/local/rows.rs", 1),
    ("crates/vibe/src/tool/project_tools.rs", 1),
];

#[test]
fn randomness_comes_from_the_random_module() {
    let found = counted_outside("crates/vibe/src/random.rs", &RANDOMNESS_WORDS);
    hold(
        "a source of randomness named outside `random`",
        "Ask `crate::random` (`bytes`, `hex`, `uuid`); it is the one source and gives the one \
         error, `NoRandomness` (AGENTS.md, rule 19)",
        &found,
        &RANDOMNESS_OUTSIDE,
    );
}

/// Conversions written out beside a crate or a home that does them: base64's
/// alphabet, hex digits read by hand, the last colon of a `host:port`.
const BY_HAND_CONVERSIONS: [&str; 5] = [
    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
    "from_str_radix(",
    ".to_digit(16)",
    "from_digit(",
    "rsplit_once(':')",
];

/// Where a conversion is still written by hand: the percent decoder (the one
/// home of reading hex digits, strict about them, which a crate is not:
/// `percent_decode` passes a broken escape on), and the places in the tool
/// and the ingress that another effort is rewriting.
const BY_HAND_ALLOWED: [(&str, usize); 3] = [
    ("crates/vibe/src/ingress.rs", 1),
    ("crates/vibe/src/percent.rs", 1),
    ("crates/vibe/src/tool/local/dev.rs", 3),
];

#[test]
fn conversions_are_a_crate_s_or_a_home_s_and_not_written_again() {
    let mut found = counted_outside("crates/vibe/src/host_port.rs", &BY_HAND_CONVERSIONS);
    // The one home of splitting a `host:port` is `host_port`; the one of
    // hex is `hex` and `percent`, and of base64 the crate.
    found.retain(|_, n| *n > 0);
    hold(
        "a conversion written by hand (base64's alphabet, hex digits, the last colon of `host:port`)",
        "Use the `base64` or `data-encoding` crate, `crate::hex`, `crate::percent`, or \\
         `crate::host_port::split` (AGENTS.md, rule 21)",
        &found,
        &BY_HAND_ALLOWED,
    );
}

/// The octal literal of a file mode (`0o600`, `0o750`): three or four
/// digits after `0o`.
fn octal_modes(code: &str) -> usize {
    let mut found = 0;
    let mut rest = code;
    while let Some(at) = rest.find("0o") {
        let after = &rest[at + 2..];
        let digits = after
            .chars()
            .take_while(|c| ('0'..='7').contains(c))
            .count();
        let before = rest[..at].chars().next_back();
        let part_of_word = before.is_some_and(|c| c.is_alphanumeric() || c == '_');
        if (3..=4).contains(&digits) && !part_of_word {
            found += 1;
        }
        rest = after;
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
}

/// Where a mode is still an octal literal and where a file is still written
/// by hand beside `disk`: the local run's files in the tool (`vibe dev`'s
/// control file, the local Postgres's state and key, its downloads) and the
/// scratch folder of the project tools.
const OCTAL_MODES_ALLOWED: [(&str, usize); 6] = [
    ("crates/vibe/src/tool/local/control.rs", 1),
    ("crates/vibe/src/tool/local/download.rs", 2),
    ("crates/vibe/src/tool/local/postgres.rs", 6),
    ("crates/vibe/src/tool/local/run.rs", 1),
    ("crates/vibe/src/tool/project_tools.rs", 1),
    ("crates/vibe/src/tool/new.rs", 0),
];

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

/// A file written to a temporary name and renamed over its target, by hand:
/// `write_atomic` is the one.
const ATOMIC_WRITES_ALLOWED: [(&str, usize); 3] = [
    ("crates/vibe/src/tool/local/control.rs", 1),
    ("crates/vibe/src/tool/local/download.rs", 1),
    ("crates/vibe/src/tool/local/postgres.rs", 1),
];

#[test]
fn a_file_lands_through_write_atomic_and_not_a_rename_written_again() {
    let found = counted_outside("crates/vibe/src/disk.rs", &["fs::rename("]);
    hold(
        "a rename onto a target (an atomic write by hand)",
        "Write through `crate::disk::write_atomic`: the temporary file, the mode, the sync, the \
         rename and the cleanup are its (AGENTS.md, rule 22)",
        &found,
        &ATOMIC_WRITES_ALLOWED,
    );
}

/// How many times `code` names a lock of `std::sync` (a `Mutex`, a `RwLock`
/// or their guards, in a path or in a `use` list) or recovers a poisoned
/// one by hand.
fn std_lock_uses(code: &str) -> usize {
    let mut found = code.matches("PoisonError").count() + code.matches("poisoned").count();
    for (at, _) in code.match_indices("std::sync::") {
        let after = &code[at + "std::sync::".len()..];
        let named = if let Some(list) = after.strip_prefix('{') {
            list.split('}').next().unwrap_or("")
        } else {
            after.split([';', ' ', '<', '(', ',']).next().unwrap_or("")
        };
        for word in named.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
            if matches!(
                word,
                "Mutex" | "MutexGuard" | "RwLock" | "RwLockReadGuard" | "RwLockWriteGuard"
            ) {
                found += 1;
            }
        }
    }
    found
}

#[test]
fn the_reader_of_std_locks_reads_what_it_should() {
    let code = "use std::sync::{Arc, Mutex, PoisonError};\n\
                x.lock().unwrap_or_else(PoisonError::into_inner);\n\
                static A: std::sync::Mutex<u8> = std::sync::Mutex::new(0);\n\
                use std::sync::Arc;\n\
                use parking_lot::Mutex;\n\
                let g: tokio::sync::Mutex<u8>;\n\
                use std::sync::atomic::Ordering;";
    // `Mutex` and `PoisonError` in the list and the call, and the two paths.
    assert_eq!(std_lock_uses(code), 5);
}

/// Where a lock of `std::sync` is still used and a poisoned one recovered by
/// hand: the engine and the runner (ADR 0024 is rewriting them), the
/// gateway, OIDC, the ingress, the log (whose records another effort is
/// retyping) and the tool's local run. Everything else holds `parking_lot`
/// locks, which do not poison, so there is nothing to recover.
const STD_LOCKS_ALLOWED: [(&str, usize); 15] = [
    ("crates/vibe/src/engine/host.rs", 7),
    ("crates/vibe/src/engine/mod.rs", 23),
    ("crates/vibe/src/gateway/calls.rs", 4),
    ("crates/vibe/src/gateway/mod.rs", 4),
    ("crates/vibe/src/gateway/transaction.rs", 5),
    ("crates/vibe/src/ingress.rs", 5),
    ("crates/vibe/src/log.rs", 5),
    ("crates/vibe/src/oidc/connection.rs", 4),
    ("crates/vibe/src/oidc/provider.rs", 7),
    ("crates/vibe/src/oidc/sessions.rs", 5),
    ("crates/vibe/src/runner/host.rs", 13),
    ("crates/vibe/src/runner/mod.rs", 4),
    ("crates/vibe/src/tool/local/dev.rs", 5),
    ("crates/vibe/src/tool/local/download.rs", 5),
    ("crates/vibe/src/tool/local/run.rs", 6),
];

#[test]
fn a_lock_is_parking_lot_s_and_a_poisoned_one_is_not_recovered_by_hand() {
    let mut found = BTreeMap::new();
    for (file, code) in sources() {
        let n = std_lock_uses(&code);
        if n > 0 {
            found.insert(file, n);
        }
    }
    hold(
        "a lock of `std::sync` or a poisoned one recovered by hand",
        "Use `parking_lot::{Mutex, RwLock}`: they do not poison, so `.lock()` is the whole call \
         (AGENTS.md, rule 23). No lock is held across an await (rule 5)",
        &found,
        &STD_LOCKS_ALLOWED,
    );
}

/// "At most once in this time" written as a comparison of an `Instant`'s age
/// with a period, where `Throttle` is the one type for it.
const THROTTLE_WORDS: [&str; 4] = [
    ".elapsed() <",
    ".elapsed() >=",
    ".elapsed() >",
    ".elapsed() <=",
];

/// Where such a comparison is still written: OIDC (3: the keys' refetch and
/// how long they are kept), and the directory of a Storage Resource (3: how
/// long an opening or a failure holds, and when a problem is said again,
/// which are states of an enum and not a single mark).
const THROTTLES_ALLOWED: [(&str, usize); 2] = [
    ("crates/vibe/src/oidc/provider.rs", 3),
    ("crates/vibe/src/storage/directory.rs", 3),
];

#[test]
fn at_most_once_in_a_time_is_a_throttle() {
    let found = counted_outside("crates/vibe/src/throttle.rs", &THROTTLE_WORDS);
    hold(
        "an age compared with a period by hand",
        "Ask a `crate::throttle::Throttle` (`claim`, `is_due`, `mark`) (AGENTS.md, rule 24)",
        &found,
        &THROTTLES_ALLOWED,
    );
}
