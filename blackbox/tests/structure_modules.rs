//! The modules of each of the three crates of the executable (`vibe`,
//! `vibe-protocol`, `vibe-engine`) depend one way only
//! (`docs/architecture/module-map.md`): a module depends on modules listed
//! before it in that crate's list, except inside a cycle the file allows by
//! name.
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

/// The names in backticks at the head of each `- ` line between the two
/// markers `<!-- <name>:begin -->` and `<!-- <name>:end -->`, line by line.
fn marked_lines(map: &str, name: &str) -> Vec<Vec<String>> {
    let begin = format!("<!-- {name}:begin -->");
    let end = format!("<!-- {name}:end -->");
    let from = map
        .find(&begin)
        .unwrap_or_else(|| panic!("no {begin} in the map"));
    let to = map
        .find(&end)
        .unwrap_or_else(|| panic!("no {end} in the map"));
    map[from + begin.len()..to]
        .lines()
        .filter(|line| line.starts_with("- "))
        .map(|line| {
            // The names are before the first colon: "- `a`, `b`: why".
            let head = line.split(": ").next().unwrap();
            head.split('`')
                .skip(1)
                .step_by(2)
                .map(str::to_owned)
                .collect()
        })
        .collect()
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
        .into_iter()
        .map(|mut names| {
            assert_eq!(names.len(), 1, "one module a line of the order: {names:?}");
            names.remove(0)
        })
        .collect();
    let cycles = marked_lines(&map, krate.cycles);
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
    let together = |a: &str, b: &str| {
        cycles
            .iter()
            .any(|cycle| cycle.iter().any(|m| m == a) && cycle.iter().any(|m| m == b))
    };
    for cycle in &cycles {
        for module in cycle {
            assert!(
                place.contains_key(module.as_str()),
                "an allowed cycle names {module}, which is not a module of {source}"
            );
        }
    }
    let mut wrong = Vec::new();
    for (module, named) in &dependences {
        for other in named {
            if place[other.as_str()] > place[module.as_str()] && !together(module, other) {
                wrong.push(format!("{module} -> {other}"));
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "a module of {source} depends on a module listed after it in \
         docs/architecture/module-map.md: {wrong:?}. Either what is depended on is in the \
         wrong module (move it to one both may reach), or the module's place in the list is \
         wrong; the file says how to tell."
    );
}

fn allowed_cycles_are_still_cycles(krate: &Crate) {
    // An exception that is no longer needed is taken out of the file, so
    // that the list of them only shrinks.
    let repository = root();
    let map = fs::read_to_string(repository.join("docs/architecture/module-map.md")).unwrap();
    let order: Vec<String> = marked_lines(&map, krate.order)
        .into_iter()
        .flatten()
        .collect();
    let place = |name: &str| order.iter().position(|m| m == name).unwrap();
    let dependences = dependences(&repository.join(krate.source));
    for cycle in marked_lines(&map, krate.cycles) {
        let backwards = cycle.iter().any(|module| {
            dependences[module]
                .iter()
                .any(|other| cycle.contains(other) && place(other) > place(module))
        });
        assert!(
            backwards,
            "the modules {cycle:?} of {} no longer depend on each other against the order: \
             take the line out of docs/architecture/module-map.md",
            krate.source
        );
    }
}

#[test]
fn a_module_depends_only_on_modules_listed_before_it() {
    depends_only_on_modules_listed_before(&PROGRAM);
}

#[test]
fn an_allowed_cycle_is_still_a_cycle() {
    allowed_cycles_are_still_cycles(&PROGRAM);
}

#[test]
fn a_module_of_the_protocol_depends_only_on_modules_listed_before_it() {
    depends_only_on_modules_listed_before(&PROTOCOL);
    allowed_cycles_are_still_cycles(&PROTOCOL);
}

#[test]
fn a_module_of_the_engine_depends_only_on_modules_listed_before_it() {
    depends_only_on_modules_listed_before(&ENGINE);
    allowed_cycles_are_still_cycles(&ENGINE);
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
