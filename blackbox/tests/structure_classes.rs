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
const HAND_SHOWN_SECRETS: [(&str, usize); 2] = [
    // `LoginBody`, with the password the tool sends: its hand `Debug` hides
    // it; in `api/**`, which this effort does not edit.
    ("crates/vibe/src/api/wire.rs", 1),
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

/// Overwriting a secret by hand: the compiler may drop a write nobody reads
/// after. `zeroize` (in `Hidden`) is the one way. Every spelling counts:
/// `fill(0)`, `fill(0x00)`, `fill(0_u8)`, `fill(b'\0')`, `iter_mut()` followed
/// by an assignment of zero, `for b in x.iter_mut() { *b = 0 }`, `write_bytes`.
fn hand_wipes(code: &str) -> usize {
    let mut found = code.matches(".fill(0").count()
        + code.matches(".fill(b'\\0')").count()
        + code.matches("write_bytes(").count()
        + code.matches("impl Drop for").count()
            * usize::from(code.contains("zeroize") || code.contains(".fill("));
    for (at, _) in code.match_indices("iter_mut()") {
        let after: String = code[at..].chars().take(90).collect();
        let squeezed: String = after.split_whitespace().collect();
        let zeroed = ["0", "0x00", "0_u8", "0u8", "b'\\0'"].iter().any(|zero| {
            [';', ')', '}', ',']
                .iter()
                .any(|end| squeezed.contains(&format!("={zero}{end}")))
        });
        if zeroed {
            found += 1;
        }
    }
    found
}

#[test]
fn the_reader_of_hand_wipes_reads_what_it_should() {
    assert_eq!(hand_wipes("bytes.fill(0);\nother.fill(0_u8);"), 2);
    assert_eq!(
        hand_wipes("bytes.fill(0x00); b.fill(0u8); c.fill(b'\\0');"),
        3
    );
    assert_eq!(hand_wipes("for b in key.iter_mut() { *b = 0; }"), 1);
    assert_eq!(hand_wipes("key.iter_mut().for_each(|b| *b = 0x00);"), 1);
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

/// The words that make a named field a secret's.
const FIELD_WORDS: [&str; 6] = [
    "secret",
    "password",
    "token",
    "credential",
    "verifier",
    "key",
];

/// Whether `ty` is the bare value of a secret: text, bytes, an array of bytes,
/// `Bytes`, possibly inside an `Option`.
fn is_bare(ty: &str) -> bool {
    let ty: String = ty.split_whitespace().collect();
    let ty = ty
        .strip_prefix("Option<")
        .and_then(|t| t.strip_suffix('>'))
        .unwrap_or(&ty);
    ty == "String"
        || ty == "Vec<u8>"
        || ty == "Bytes"
        || ty == "Box<[u8]>"
        || (ty.starts_with("[u8;") && ty.ends_with(']'))
}

/// The fields, in the named-field structs of `code`, whose name says secret
/// (`secret`, `password`, `token`, `credential`, `verifier`, `key`) and whose
/// type is bare; each as `Struct.field`.
fn bare_secret_fields(code: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (at, _) in code.match_indices("struct ") {
        let rest = &code[at + "struct ".len()..];
        let name: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        let after = &rest[name.len()..];
        // Generics and where clauses are skipped to the brace; a tuple or a
        // unit struct has none.
        let head_end = after.find(['{', ';', '(']);
        let Some(head_end) = head_end else { continue };
        if !after[head_end..].starts_with('{') {
            continue;
        }
        let body = block_of(&after[head_end..]);
        let inside = body.trim_start_matches('{').trim_end_matches('}');
        // Fields are split at the commas that are not inside <> () [].
        let mut depth = 0_i32;
        let mut start = 0;
        let mut fields = Vec::new();
        for (i, c) in inside.char_indices() {
            match c {
                '<' | '(' | '[' => depth += 1,
                '>' | ')' | ']' => depth -= 1,
                ',' if depth == 0 => {
                    fields.push(&inside[start..i]);
                    start = i + 1;
                }
                _ => {}
            }
        }
        fields.push(&inside[start..]);
        for field in fields {
            let Some((left, ty)) = field.split_once(':') else {
                continue;
            };
            let field_name = left.split_whitespace().last().unwrap_or("");
            let lower = field_name.to_ascii_lowercase();
            if FIELD_WORDS.iter().any(|w| lower.contains(w)) && is_bare(ty) {
                found.push(format!("{name}.{field_name}"));
            }
        }
    }
    found
}

#[test]
fn the_reader_of_bare_secret_fields_reads_what_it_should() {
    let code = "pub struct Body { issuer: String, pub client_secret: String, pub(super) token: Option<String>, \
                key: [u8; 32], password: Password, verifier: HiddenText, refresh_token: Vec<u8>, \
                keys: Vec<Vec<u8>>, name: String }\n\
                struct Generic<T> where T: Copy { api_key: Bytes, other: T }\n\
                struct Tuple(String);\n\
                struct Unit;";
    assert_eq!(
        bare_secret_fields(code),
        [
            "Body.client_secret",
            "Body.token",
            "Body.key",
            "Body.refresh_token",
            "Generic.api_key"
        ]
    );
}

/// Where a field named like a secret is still bare, with the reason. A field
/// that holds sealed bytes, a hash, a name or a map key is not a secret, and
/// is listed so that the next one is looked at; one that is a secret is in a
/// file this effort may not edit.
const BARE_SECRET_FIELDS: [(&str, usize); 12] = [
    // The body of `PUT /v1/login` as the tool's server reads it; in `api/**`,
    // which this effort does not edit (its hand `Debug` is counted below).
    ("crates/vibe/src/api/wire.rs", 1),
    // `LoginIn`, the login of a Resource as the API reads it; in `api/**`.
    ("crates/vibe/src/api/forms.rs", 1),
    // The key of a Storage object in a call of Application code: its name.
    ("crates/vibe/src/gateway/args.rs", 2),
    // The secret of the local run's control file, in `tool/**`.
    ("crates/vibe/src/tool/local/control.rs", 1),
    // Sealed bytes of the client secret (ciphertext), as the database holds them.
    ("crates/vibe/src/oidc/connection.rs", 1),
    // Sealed bytes of a refresh token (ciphertext), as the database holds them.
    ("crates/vibe/src/oidc/sessions.rs", 1),
    ("crates/vibe/src/oidc/tool.rs", 1),
    // The key of a recorded row of an Application's data: data, not a secret.
    ("crates/vibe/src/own_db/history.rs", 1),
    ("crates/vibe/src/own_db/migrate.rs", 1),
    // The key of a Storage object: its name.
    ("crates/vibe/src/storage/mod.rs", 1),
    // A credential the tool holds in memory (`Made`) and writes to its file;
    // in `tool/**`, which this effort does not edit.
    ("crates/vibe/src/tool/credential_file.rs", 1),
    ("crates/vibe/src/tool/mod.rs", 1),
];

#[test]
fn a_field_named_like_a_secret_is_a_hidden_value() {
    let mut found = BTreeMap::new();
    for (file, code) in sources() {
        let bare = bare_secret_fields(&code);
        if !bare.is_empty() {
            found.insert(file, bare.len());
        }
    }
    hold(
        "a field named like a secret that is a bare `String`, bytes or array",
        "Make it a `crate::hidden::HiddenText` or `HiddenKey` (AGENTS.md, rule 18); sealed bytes or a hash \
         are not a secret and are listed with their reason",
        &found,
        &BARE_SECRET_FIELDS,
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

/// Where a source of randomness is still named outside `random`: files this
/// change may not edit (the gateway's transaction names, the tool).
const RANDOMNESS_OUTSIDE: [(&str, usize); 7] = [
    ("crates/vibe/src/gateway/transaction.rs", 2),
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
const BY_HAND_CONVERSIONS: [&str; 9] = [
    "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
    "from_str_radix(",
    ".to_digit(16)",
    "from_digit(",
    "rsplit_once(':')",
    "rfind(':')",
    "split(':')",
    "rsplit(':')",
    "splitn(2, ':')",
];

/// Where a conversion is still written by hand: the percent decoder (the one
/// home of reading hex digits, strict about them, which a crate is not:
/// `percent_decode` passes a broken escape on), `ingress::host_name` (keeps
/// what `host_port::split` would change: see its comment and its test), and
/// the tool's local run (`tool/**`, not edited here).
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
/// by hand beside `disk`: the tool's local run and the project tools
/// (`tool/**`, not edited here).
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

/// How many times `code` renames a file: a call of `fs::rename(`, a bare
/// `rename(` through `use std::fs::rename` (also renamed, `rename as mv`, or
/// in a `{..}` list), `tokio::fs::rename`.
fn renames(code: &str) -> usize {
    let mut found = code.matches("fs::rename(").count() + code.matches("fs::rename;").count();
    for (at, _) in code.match_indices("use std::fs::{") {
        let list = code[at..].split('}').next().unwrap_or("");
        found += list
            .split(|c: char| !(c.is_alphanumeric() || c == '_'))
            .filter(|w| *w == "rename")
            .count();
    }
    if code.contains("fs::rename as ") {
        found += 1;
    }
    found
}

#[test]
fn the_reader_of_renames_reads_what_it_should() {
    assert_eq!(renames("std::fs::rename(a, b)?; fs::rename(c, d)?;"), 2);
    assert_eq!(renames("use std::fs::rename;\nrename(a, b)?;"), 1);
    assert_eq!(renames("use std::fs::{File, rename};"), 1);
    assert_eq!(renames("use std::fs::rename as mv;\nmv(a, b)?;"), 1);
    assert_eq!(renames("tokio::fs::rename(a, b).await?;"), 1);
    assert_eq!(renames("let renamed = name.rename();"), 0);
}

#[test]
fn a_file_lands_through_write_atomic_and_not_a_rename_written_again() {
    let mut found = BTreeMap::new();
    for (file, code) in outside("crates/vibe/src/disk.rs") {
        let n = renames(&code);
        if n > 0 {
            found.insert(file, n);
        }
    }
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
                "Mutex"
                    | "MutexGuard"
                    | "RwLock"
                    | "RwLockReadGuard"
                    | "RwLockWriteGuard"
                    | "Condvar"
            ) {
                found += 1;
            }
        }
    }
    // `use std::sync;` (or `use std::{.., sync, ..}`) and then `sync::Mutex`:
    // the module imported, the type named through it. A path through
    // `tokio::sync::` or `parking_lot` is not this.
    let module_imported = code.contains("use std::sync;")
        || code.contains("use std::sync as ")
        || code.contains("use std::{sync")
        || code.contains(", sync,")
        || code.contains(", sync}");
    if module_imported {
        for kind in ["Mutex", "RwLock", "Condvar"] {
            for (at, _) in code.match_indices(&format!("sync::{kind}")) {
                if !code[..at].ends_with("std::") && !code[..at].ends_with("tokio::") {
                    found += 1;
                }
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
    // The bypasses: the module imported, a renamed import, a Condvar.
    assert_eq!(
        std_lock_uses("use std::sync;\nlet m = sync::Mutex::new(0);"),
        1
    );
    assert_eq!(std_lock_uses("use std::sync::{Arc, Mutex as Lock};"), 1);
    assert_eq!(std_lock_uses("use std::sync::Condvar;"), 1);
    assert_eq!(
        std_lock_uses("use std::sync;\nlet m = tokio::sync::Mutex::new(0);"),
        0
    );
}

/// Where a lock of `std::sync` is still used: files this change may not edit
/// (the engine, the runner, the gateway, the log layer, the tool's local run).
/// `clippy.toml` cannot ban the types until this table is empty (see there).
const STD_LOCKS_ALLOWED: [(&str, usize); 11] = [
    ("crates/vibe/src/engine/host.rs", 7),
    ("crates/vibe/src/engine/mod.rs", 23),
    ("crates/vibe/src/gateway/calls.rs", 4),
    ("crates/vibe/src/gateway/mod.rs", 4),
    ("crates/vibe/src/gateway/transaction.rs", 5),
    ("crates/vibe/src/log.rs", 7),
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
/// with a period, where `Throttle` is the one type for it: an `.elapsed()` (or
/// `duration_since`) whose statement compares with `<`, `>`, `<=` or `>=`,
/// whatever follows it (`.as_secs() >`, `.as_millis() <`).
fn age_comparisons(code: &str) -> usize {
    let mut found = 0;
    for needle in [
        ".elapsed()",
        ".duration_since(",
        ".saturating_duration_since(",
    ] {
        for (at, _) in code.match_indices(needle) {
            let statement: String = code[at..]
                .chars()
                .take_while(|c| !matches!(c, ';' | '{' | '}'))
                .take(80)
                .filter(|c| !c.is_whitespace())
                .collect();
            let statement = statement.replace("->", "").replace("=>", "");
            if statement.contains('<') || statement.contains('>') {
                found += 1;
            }
        }
    }
    found
}

#[test]
fn the_reader_of_age_comparisons_reads_what_it_should() {
    assert_eq!(age_comparisons("if at.elapsed() < EVERY { return; }"), 1);
    assert_eq!(age_comparisons("if at.elapsed().as_secs() >= 5 { x }"), 1);
    assert_eq!(
        age_comparisons("let late = now.duration_since(then) > LIMIT;"),
        1
    );
    assert_eq!(
        age_comparisons("let took = started.elapsed();\nlog(took);"),
        0
    );
    assert_eq!(
        age_comparisons("let ms = started.elapsed().as_millis();"),
        0
    );
}

/// Where such a comparison is still written: OIDC (3: the keys' refetch and
/// how long they are kept), and the directory of a Storage Resource (3: how
/// long an opening or a failure holds, and when a problem is said again,
/// which are states of an enum and not a single mark).
const THROTTLES_ALLOWED: [(&str, usize); 5] = [
    ("crates/vibe/src/oidc/provider.rs", 2),
    // A map of marks, one for each kind of thing said (what a mention is
    // said about, an accept failure): a `Throttle` is one mark.
    ("crates/vibe/src/server.rs", 1),
    ("crates/vibe/src/shares.rs", 2),
    ("crates/vibe/src/storage/directory.rs", 3),
    // In the tool's local run (`tool/**`, not edited here).
    ("crates/vibe/src/tool/local/download.rs", 1),
];

#[test]
fn at_most_once_in_a_time_is_a_throttle() {
    let mut found = BTreeMap::new();
    for (file, code) in outside("crates/vibe/src/throttle.rs") {
        let n = age_comparisons(&code);
        if n > 0 {
            found.insert(file, n);
        }
    }
    hold(
        "an age compared with a period by hand",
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

/// The handshake and the TLS of an HTTP/1.1 client call, written again
/// where `client` is their home.
const CLIENT_WORDS: [&str; 2] = ["http1::handshake", "TlsConnector::from("];

/// Where the same shape is still written: the tool (`tool/client.rs`, the
/// local run's `download.rs` and `control.rs`), in `tool/**`, which this
/// change does not edit; each also builds its own TLS connector (the server's `http1::Builder` is a server, not counted).
const CLIENT_OUTSIDE: [(&str, usize); 3] = [
    ("crates/vibe/src/tool/client.rs", 2),
    ("crates/vibe/src/tool/local/control.rs", 1),
    ("crates/vibe/src/tool/local/download.rs", 2),
];

#[test]
fn an_http_client_call_is_made_of_the_client_module() {
    let found = counted_outside("crates/vibe/src/client.rs", &CLIENT_WORDS);
    hold(
        "a client handshake or TLS connector written outside `client`",
        "Use `crate::client` (`tls`, `handshake`, `exchange_whole`, `read_bounded`) (AGENTS.md, rule 25)",
        &found,
        &CLIENT_OUTSIDE,
    );
}
