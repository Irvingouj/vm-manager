//! What the structure tests (`structure_*.rs`) share: where the repository
//! is and how its files are read, how a count a file is held against its
//! table, and what is a test in a tree `syn` parsed. A folder under
//! `tests/` is not a test target, so this is compiled into each file that
//! says `mod support;`.
#![expect(
    dead_code,
    reason = "each structure test uses some of these, none all of them"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use syn::punctuated::Punctuated;
use syn::{Attribute, Meta, Token};

/// Checks `found` (a count a file) against `allowed`, both ways: more than
/// allowed fails, and fewer than allowed fails until the number is lowered
/// (the list only shrinks).
pub fn hold(what: &str, advice: &str, found: &BTreeMap<String, usize>, allowed: &[(&str, usize)]) {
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

/// Whether `c` can be part of a Rust identifier.
pub fn is_word(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// Whether `attrs` mark a test: `#[test]` (by any path), or a `cfg` of
/// `test` alone or inside an `all(..)`.
pub fn is_test(attrs: &[Attribute]) -> bool {
    attrs.iter().any(|attr| {
        if attr
            .path()
            .segments
            .last()
            .is_some_and(|s| s.ident == "test")
        {
            return true;
        }
        cfg_test(attr)
    })
}

fn cfg_test(attr: &Attribute) -> bool {
    attr.path().is_ident("cfg") && attr.parse_args::<Meta>().is_ok_and(|meta| test_only(&meta))
}

/// `test`, or an `all(..)` that has it.
pub fn test_only(meta: &Meta) -> bool {
    match meta {
        Meta::Path(p) => p.is_ident("test"),
        Meta::List(l) if l.path.is_ident("all") => l
            .parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)
            .is_ok_and(|inner| inner.iter().any(test_only)),
        _ => false,
    }
}

/// Only follow unambiguous, conventional module declarations from a crate
/// root. A missing or unreadable parent leaves its whole branch in scope.
#[derive(Default)]
pub struct TestModules(BTreeSet<PathBuf>);

impl TestModules {
    pub fn under(source: &Path) -> Self {
        let mut tests = Self::default();
        let mut items = Vec::new();
        for name in ["lib.rs", "main.rs"] {
            let file = source.join(name);
            if file.try_exists().unwrap_or(true) {
                let Some(parsed) = read_module(&file) else {
                    return tests;
                };
                items.extend(parsed.items);
            }
        }
        tests.collect(source, &items, Scope::Production);
        tests
    }

    pub fn contains(&self, file: &Path) -> bool {
        self.0.contains(file)
    }

    fn collect(&mut self, folder: &Path, items: &[syn::Item], parent: Scope) {
        use syn::ext::IdentExt;
        let mut declarations = BTreeMap::new();
        for item in items {
            if let syn::Item::Mod(module) = item {
                declarations
                    .entry(module.ident.unraw().to_string())
                    .and_modify(|entry| *entry = None)
                    .or_insert(Some(module));
            }
        }
        for (name, declaration) in declarations {
            let Some(module) = declaration else { continue };
            if module
                .attrs
                .iter()
                .any(|a| a.path().is_ident("path") || a.path().is_ident("cfg_attr"))
            {
                continue;
            }
            let scope = if module.attrs.iter().any(cfg_test) {
                Scope::Test
            } else {
                parent
            };
            let child = folder.join(name);
            if let Some((_, nested)) = &module.content {
                self.collect(&child, nested, scope);
                continue;
            }
            let flat = child.with_extension("rs");
            let nested = child.join("mod.rs");
            let file = match (flat.try_exists(), nested.try_exists()) {
                (Ok(true), Ok(false)) => flat,
                (Ok(false), Ok(true)) => nested,
                _ => continue,
            };
            if child.is_dir()
                && let Some(parsed) = read_module(&file)
            {
                self.collect(&child, &parsed.items, scope);
            }
            if matches!(scope, Scope::Test) {
                self.0.insert(file);
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Scope {
    Production,
    Test,
}

fn read_module(path: &Path) -> Option<syn::File> {
    syn::parse_file(&fs::read_to_string(path).ok()?).ok()
}

/// The product trees are immutable during a structure suite. Index their
/// declarations once even when many HTTP checks walk the same files. Temporary
/// source trees have their own lifetime and are never cached here.
pub fn is_test_module(shown: &str) -> bool {
    use std::sync::OnceLock;
    static PRODUCT: OnceLock<Vec<TestModules>> = OnceLock::new();
    let file = root().join(shown);
    let Some(source) = file.ancestors().find(|p| p.ends_with("src")) else {
        return false;
    };
    if source.starts_with(root().join("crates")) {
        return PRODUCT
            .get_or_init(|| {
                ["vibe", "protocol", "engine"]
                    .iter()
                    .map(|name| TestModules::under(&root().join("crates").join(name).join("src")))
                    .collect()
            })
            .iter()
            .any(|tests| tests.contains(&file));
    }
    TestModules::under(source).contains(&file)
}

/// The names of the aliases in `sources` that `alias_names` finds (an alias
/// of a type the test looks for), read four rounds so that an alias of an
/// alias is found too.
pub fn aliases_of(
    sources: &[&str],
    alias_names: fn(&syn::File, &mut BTreeSet<String>),
) -> BTreeSet<String> {
    let files: Vec<syn::File> = sources
        .iter()
        .map(|s| syn::parse_file(s).expect("a file of the program parses"))
        .collect();
    let mut known = BTreeSet::new();
    for _ in 0..4 {
        for file in &files {
            alias_names(file, &mut known);
        }
    }
    known
}

/// The repository's root: the folder above this crate's.
pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .to_path_buf()
}

/// The text of `path`, from the repository's root; a file that cannot be
/// read fails the test, naming it.
pub fn read(path: &str) -> String {
    fs::read_to_string(root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

/// Every `.rs` file under `folder`, at any depth, added to `into`.
pub fn rust_files(folder: &Path, into: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            rust_files(&path, into);
        } else if path.extension().is_some_and(|e| e == "rs") {
            into.push(path);
        }
    }
}

/// How far the string, raw string or character literal that starts at
/// `chars[at]` goes (the index after its last character); `None` when a
/// literal does not start there (a lifetime is not one).
fn literal_end(chars: &[char], at: usize) -> Option<usize> {
    let quote = |from: usize| -> Option<usize> {
        // A `"` string: to the next `"` that is not escaped.
        let mut i = from + 1;
        while i < chars.len() {
            match chars[i] {
                '\\' => i += 2,
                '"' => return Some(i + 1),
                _ => i += 1,
            }
        }
        Some(chars.len())
    };
    match chars.get(at)? {
        '"' => quote(at),
        'r' | 'b' => {
            // r"..", r#".."#, b"..", br#".."#; not an identifier ending in r or b.
            if at > 0 && (chars[at - 1].is_alphanumeric() || chars[at - 1] == '_') {
                return None;
            }
            let mut i = at + 1;
            if chars[at] == 'b' && chars.get(i) == Some(&'r') {
                i += 1;
            } else if chars[at] == 'b' {
                return if chars.get(i) == Some(&'"') {
                    quote(i)
                } else {
                    None
                };
            }
            let mut hashes = 0;
            while chars.get(i) == Some(&'#') {
                hashes += 1;
                i += 1;
            }
            if chars.get(i) != Some(&'"') {
                return None;
            }
            i += 1;
            while i < chars.len() {
                if chars[i] == '"' && (0..hashes).all(|h| chars.get(i + 1 + h) == Some(&'#')) {
                    return Some(i + 1 + hashes);
                }
                i += 1;
            }
            Some(chars.len())
        }
        '\'' => {
            if chars.get(at + 1) == Some(&'\\') {
                let mut i = at + 2;
                while i < chars.len() && chars[i] != '\'' {
                    i += 1;
                }
                Some((i + 1).min(chars.len()))
            } else if chars.get(at + 2) == Some(&'\'') {
                Some(at + 3)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// `source` without its comments (`//` to the end of the line, in whole
/// lines and after code, and `/* .. */`), keeping the line breaks. A `//`
/// inside a string or a character is not a comment.
pub fn without_comments(source: &str) -> String {
    let chars: Vec<char> = source.chars().collect();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    while i < chars.len() {
        if let Some(end) = literal_end(&chars, i) {
            out.extend(&chars[i..end]);
            i = end;
        } else if chars[i] == '/' && chars.get(i + 1) == Some(&'/') {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
        } else if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
            let mut depth = 0;
            while i < chars.len() {
                if chars[i] == '/' && chars.get(i + 1) == Some(&'*') {
                    depth += 1;
                    i += 2;
                } else if chars[i] == '*' && chars.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    if chars[i] == '\n' {
                        out.push('\n');
                    }
                    i += 1;
                }
            }
        } else {
            out.push(chars[i]);
            i += 1;
        }
    }
    out
}

/// `code` (already without comments) without its test modules: each
/// `#[cfg(test)]` followed by a `mod`, cut from the attribute to the brace
/// that closes the module, by counting braces outside strings. What comes
/// after a test module is kept.
pub fn without_test_modules(code: &str) -> String {
    let chars: Vec<char> = code.chars().collect();
    let attribute: Vec<char> = "#[cfg(test)]".chars().collect();
    let mut out = String::with_capacity(code.len());
    let mut i = 0;
    while i < chars.len() {
        if let Some(end) = literal_end(&chars, i) {
            out.extend(&chars[i..end]);
            i = end;
            continue;
        }
        if chars[i..].starts_with(&attribute)
            && let Some(end) = test_module_end(&chars, i + attribute.len())
        {
            i = end;
            continue;
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Where the module that follows a `#[cfg(test)]` (whose attribute ends at
/// `from`) ends, none when what follows is not a module with a body.
fn test_module_end(chars: &[char], from: usize) -> Option<usize> {
    let mut i = from;
    let skip_space = |i: &mut usize| {
        while chars.get(*i).is_some_and(|c| c.is_whitespace()) {
            *i += 1;
        }
    };
    skip_space(&mut i);
    // Other attributes, a visibility.
    while chars.get(i) == Some(&'#') {
        while chars.get(i).is_some_and(|c| *c != ']') {
            i += 1;
        }
        i += 1;
        skip_space(&mut i);
    }
    let rest: String = chars[i..chars.len().min(i + 40)].iter().collect();
    let after_vis = if rest.starts_with("pub(") {
        i + rest.find(')')? + 1
    } else if rest.starts_with("pub ") {
        i + 3
    } else {
        i
    };
    i = after_vis;
    skip_space(&mut i);
    let rest: String = chars[i..chars.len().min(i + 4)].iter().collect();
    if rest != "mod " {
        return None;
    }
    // To the body's `{`; `mod x;` has none.
    while i < chars.len() && chars[i] != '{' && chars[i] != ';' {
        i += 1;
    }
    if chars.get(i) != Some(&'{') {
        return None;
    }
    let mut depth = 0_usize;
    while i < chars.len() {
        if let Some(end) = literal_end(chars, i) {
            i = end;
            continue;
        }
        match chars[i] {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
        i += 1;
    }
    Some(chars.len())
}

/// A source file as the structure tests that count forms read it: without
/// comments and without its test modules.
pub fn code_of(source: &str) -> String {
    without_test_modules(&without_comments(source))
}
