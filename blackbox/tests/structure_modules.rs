//! The modules of each of the three crates of the executable (`vibe`,
//! `vibe-protocol`, `vibe-engine`) depend one way only
//! (`docs/architecture/module-map.md`): a module depends on modules listed
//! before it in that crate's list. The program admits no exceptions. The
//! other crates retain only the individual dependencies named in the map.
//!
//! The file is the one statement of the orders; this test reads it and the
//! sources (`crates/vibe/src`, `crates/protocol/src`, `crates/engine/src`)
//! and fails when they disagree: a dependence that points at a later module,
//! a module the list does not have, or a listed module that is gone. How the
//! crates depend on each other is `structure_crates.rs`.
//!
//! A dependence is a path beginning `crate::<module>` in a module's code:
//! not in a comment, not in a line of SQL's comment inside a string, and
//! not in the `#[cfg(test)]` module that ends a file. `use crate::{a, b}`
//! counts for each name in the braces.
#![expect(
    clippy::string_slice,
    reason = "source text is sliced at positions found in that same text"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

mod support;
use support::{root, rust_files};

/// Entries between a pair of markers in the module map.
fn marked_lines<'a>(map: &'a str, name: &str) -> impl Iterator<Item = &'a str> {
    let begin = format!("<!-- {name}:begin -->");
    let end = format!("<!-- {name}:end -->");
    let (_, rest) = map
        .split_once(&begin)
        .unwrap_or_else(|| panic!("no {begin} in the map"));
    let (section, _) = rest
        .split_once(&end)
        .unwrap_or_else(|| panic!("no {end} in the map"));
    section
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| {
            line.strip_prefix("- ")
                .unwrap_or_else(|| panic!("expected a list entry in the map, got {line}"))
        })
}

fn entry(line: &str) -> &str {
    let (names, reason) = line
        .split_once(": ")
        .unwrap_or_else(|| panic!("missing explanation for {line}"));
    assert!(!reason.trim().is_empty(), "missing explanation for {line}");
    names
}

/// Compare sorted lists so even a repeated exception fails. The observed
/// entries have one canonical spelling, with the direction included.
fn exceptions<'a>(map: &'a str, name: &str) -> Vec<&'a str> {
    let mut entries: Vec<_> = marked_lines(map, name).map(entry).collect();
    entries.sort_unstable();
    entries
}

/// A module's code: its lines without comments, up to the test module that
/// ends the file.
fn code_of(text: &str) -> String {
    let mut code = String::new();
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("#[cfg(test)]") {
            break;
        }
        if trimmed.starts_with("//") || trimmed.starts_with("--") {
            continue;
        }
        let kept = line.split("//").next().unwrap();
        code.push_str(kept);
        code.push('\n');
    }
    code
}

fn is_name(byte: u8) -> bool {
    byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'
}

/// The first segments of the paths in `code` that begin `crate::`.
fn named_after_crate(code: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let bytes = code.as_bytes();
    let mut rest = 0;
    while let Some(found) = code[rest..].find("crate::") {
        let at = rest + found + "crate::".len();
        rest = at;
        if bytes.get(at) == Some(&b'{') {
            // `crate::{a, b::c, d::{e, f}}`: the names at depth one.
            let mut depth = 0_usize;
            let mut at_start = false;
            let mut index = at;
            while let Some(&byte) = bytes.get(index) {
                match byte {
                    b'{' => {
                        depth += 1;
                        at_start = depth == 1;
                    }
                    b'}' => {
                        depth -= 1;
                        if depth == 0 {
                            break;
                        }
                    }
                    b',' if depth == 1 => at_start = true,
                    _ if depth == 1 && at_start && is_name(byte) => {
                        let end = (index..bytes.len())
                            .find(|&i| !is_name(bytes[i]))
                            .unwrap_or(bytes.len());
                        names.insert(code[index..end].to_owned());
                        at_start = false;
                        index = end;
                        continue;
                    }
                    _ => {}
                }
                index += 1;
            }
        } else {
            let end = (at..bytes.len())
                .find(|&i| !is_name(bytes[i]))
                .unwrap_or(bytes.len());
            if end > at {
                names.insert(code[at..end].to_owned());
            }
        }
    }
    names
}

/// Each module of a crate (a file or a folder of its source, without
/// `lib.rs` and `main.rs`) with the modules its code names.
fn dependences(source: &Path) -> BTreeMap<String, BTreeSet<String>> {
    let mut files = Vec::new();
    rust_files(source, &mut files);
    let mut texts: BTreeMap<String, String> = BTreeMap::new();
    for file in files {
        let inside = file.strip_prefix(source).unwrap();
        let first = inside.components().next().unwrap().as_os_str();
        let module = first.to_str().unwrap().trim_end_matches(".rs").to_owned();
        if module == "lib" || module == "main" {
            continue;
        }
        let text = fs::read_to_string(&file).unwrap();
        texts.entry(module).or_default().push_str(&code_of(&text));
    }
    let modules: BTreeSet<String> = texts.keys().cloned().collect();
    texts
        .into_iter()
        .map(|(module, code)| {
            let named = named_after_crate(&code)
                .into_iter()
                .filter(|name| *name != module && modules.contains(name))
                .collect();
            (module, named)
        })
        .collect()
}

/// A crate's source folder, and the markers of its order and of its allowed
/// cycles in the map.
struct Crate {
    source: &'static str,
    order: &'static str,
    cycles: &'static str,
}

const PROGRAM: Crate = Crate {
    source: "crates/vibe/src",
    order: "module-order",
    cycles: "module-cycles",
};

const PROTOCOL: Crate = Crate {
    source: "crates/protocol/src",
    order: "protocol-order",
    cycles: "protocol-cycles",
};

const ENGINE: Crate = Crate {
    source: "crates/engine/src",
    order: "engine-order",
    cycles: "engine-cycles",
};

fn depends_only_on_modules_listed_before(krate: &Crate) {
    let repository = root();
    let map_path = repository.join("docs/architecture/module-map.md");
    let map = fs::read_to_string(&map_path).unwrap();
    let order: Vec<String> = marked_lines(&map, krate.order)
        .map(entry)
        .map(|name| {
            name.strip_prefix('`')
                .and_then(|name| name.strip_suffix('`'))
                .unwrap_or_else(|| panic!("expected a module name, got {name}"))
                .to_owned()
        })
        .collect();
    let dependences = dependences(&repository.join(krate.source));
    let source = krate.source;

    let listed: BTreeSet<&String> = order.iter().collect();
    assert_eq!(listed.len(), order.len(), "a module is listed twice");
    let there: BTreeSet<&String> = dependences.keys().collect();
    let not_listed: Vec<_> = there.difference(&listed).collect();
    let gone: Vec<_> = listed.difference(&there).collect();
    assert!(
        not_listed.is_empty() && gone.is_empty(),
        "docs/architecture/module-map.md and {source} do not have the same modules: \
         not in the list {not_listed:?}; listed and gone {gone:?}. A new module goes into \
         the list at the place its dependences allow."
    );

    let place: BTreeMap<&str, usize> = order
        .iter()
        .enumerate()
        .map(|(index, name)| (name.as_str(), index))
        .collect();
    let mut backwards = Vec::new();
    for (module, named) in &dependences {
        for other in named {
            if place[other.as_str()] > place[module.as_str()] {
                backwards.push(format!("`{module}` → `{other}`"));
            }
        }
    }
    backwards.sort_unstable();
    let allowed = exceptions(&map, krate.cycles);
    if source == PROGRAM.source {
        assert!(
            allowed.is_empty(),
            "vibe permits no backward dependencies, found exceptions {allowed:?}"
        );
    }
    assert_eq!(
        backwards, allowed,
        "backward dependencies in {source} must exactly match the directed exceptions in docs/architecture/module-map.md. Move shared code earlier and remove obsolete exceptions."
    );
}

#[test]
fn a_module_depends_only_on_modules_listed_before_it() {
    depends_only_on_modules_listed_before(&PROGRAM);
}

#[test]
fn only_the_exact_directed_exceptions_are_accepted() {
    let expected = ["`a` → `b`", "`a` → `c`"];
    let matches = |entries: &str| {
        let map = format!("<!-- edges:begin -->\n{entries}\n<!-- edges:end -->");
        exceptions(&map, "edges") == expected
    };
    assert!(matches("- `a` → `c`: why\n- `a` → `b`: uses `x`"));
    for invalid in [
        "- `a` → `b`: missing one",
        "- `a` → `b`: why\n- `a` → `c`: why\n- `a` → `c`: duplicate",
        "- `b` → `a`: reversed\n- `a` → `c`: why",
        "- `a` → `b`: why\n- `a` → `d`: unknown",
        "- `a` → `b`: why\n- `a` → `c`: why\n- `b` → `c`: stale",
        "- `a`, `b`, `c`: group",
    ] {
        assert!(!matches(invalid), "accepted {invalid}");
    }
}

#[test]
#[should_panic(expected = "missing explanation")]
fn an_exception_needs_a_reason() {
    entry("`a` → `b`");
}

#[test]
fn a_module_of_the_protocol_depends_only_on_modules_listed_before_it() {
    depends_only_on_modules_listed_before(&PROTOCOL);
}

#[test]
fn a_module_of_the_engine_depends_only_on_modules_listed_before_it() {
    depends_only_on_modules_listed_before(&ENGINE);
}

#[test]
fn the_reading_of_paths_finds_what_it_should() {
    let code = code_of(
        "use crate::{log, oidc::sessions, server::{A, B}};\n\
         // crate::commented\n\
         let x = crate::registry::hex(1); // crate::trailing\n\
         \"\n   -- crate::in_sql\n\";\n\
         #[cfg(test)]\nmod tests { use crate::only_tests; }\n",
    );
    let names: Vec<String> = named_after_crate(&code).into_iter().collect();
    assert_eq!(names, ["log", "oidc", "registry", "server"]);
}
