//! The modules of each of the three crates of the executable (`vibe`,
//! `vibe-protocol`, `vibe-engine`) depend one way only
//! (`docs/architecture/module-map.md`): a module depends on modules listed
//! before it in that crate's list. No crate admits an exception.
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

/// A crate's source folder, order and empty cycle section in the map.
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
    let exceptions: Vec<_> = marked_lines(&map, krate.cycles).collect();
    assert!(
        backwards.is_empty() && exceptions.is_empty(),
        "{source} must have no backward dependencies. Found {backwards:?}, with map exceptions {exceptions:?}"
    );
}

#[test]
fn a_module_depends_only_on_modules_listed_before_it() {
    depends_only_on_modules_listed_before(&PROGRAM);
}

#[test]
#[should_panic(expected = "missing explanation")]
fn a_module_needs_a_reason() {
    entry("`a`");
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

/// A project has one sequence of migration, type, load and static checks.
/// The command's Git and Resource preparation may happen separately. The
/// local run also loads a bundle but never runs this sequence.
fn project_check_steps(code: &str) -> Vec<&'static str> {
    use syn::visit::{self, Visit};

    #[derive(Default)]
    struct Calls(Vec<&'static str>);

    impl Calls {
        fn record(&mut self, name: &syn::Ident) {
            for step in ["migrations", "types", "statics"] {
                if name == step {
                    self.0.push(step);
                }
            }
        }
    }

    impl<'ast> Visit<'ast> for Calls {
        fn visit_expr_call(&mut self, call: &'ast syn::ExprCall) {
            if let syn::Expr::Path(target) = call.func.as_ref() {
                let mut path = target.path.segments.iter().rev();
                if let Some(function) = path.next() {
                    self.record(&function.ident);
                    if function.ident == "check" && path.next().is_some_and(|m| m.ident == "load") {
                        self.0.push("load::check");
                    }
                }
            }
            visit::visit_expr_call(self, call);
        }

        fn visit_expr_method_call(&mut self, call: &'ast syn::ExprMethodCall) {
            self.record(&call.method);
            visit::visit_expr_method_call(self, call);
        }
    }

    let mut calls = Calls::default();
    calls.visit_file(&syn::parse_file(code).expect("tool source parses"));
    calls.0
}

#[test]
fn project_check_steps_count_calls_and_ignore_unrelated_checks() {
    let code = r#"
        fn check() {
            migrations(project);
            project.types();
            super::load::check(bundle);
            checks::statics(project);
            git::check(project);
            let example = "types()";
        }
        fn deploy() {
            check::migrations(project);
            load::check(bundle);
        }
    "#;
    assert_eq!(
        project_check_steps(code),
        [
            "migrations",
            "types",
            "load::check",
            "statics",
            "migrations",
            "load::check"
        ]
    );
}

#[test]
fn the_project_checks_have_one_call_site_each_across_check_and_deploy() {
    let folder = root().join("crates/vibe/src/tool");
    let mut files = Vec::new();
    rust_files(&folder, &mut files);
    let mut sites = BTreeMap::new();
    for file in files {
        let path = file.strip_prefix(&folder).unwrap();
        if path.starts_with("local") || path == Path::new("local.rs") {
            continue;
        }
        let code = support::code_of(&fs::read_to_string(&file).unwrap());
        for step in project_check_steps(&code) {
            sites
                .entry(step)
                .or_insert_with(Vec::new)
                .push(path.to_owned());
        }
    }
    assert!(
        sites.len() == 4 && sites.values().all(|owners| owners.len() == 1),
        "expected one call per project check across the two commands, found {sites:#?}"
    );
}
