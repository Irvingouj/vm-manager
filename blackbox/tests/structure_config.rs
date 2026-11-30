//! The environment is read once, by `crate::config` (AGENTS.md, rule 27;
//! docs/adr/0035): this reads the program's source and fails on
//!
//! - a read of the process's environment or its raw command line anywhere
//!   else: `env::var`, `var_os`, `vars`, `vars_os`, `args`, `args_os`,
//!   `set_var`, `remove_var`, `temp_dir` and `home_dir` (which read `TMPDIR`
//!   and `HOME`), `getenv`, `secure_getenv`, `environ`, in any form they are
//!   imported, and an alias of the module (`use std::env as e;`,
//!   `use std::env::{self as e};`), so that no call through an alias can
//!   exist;
//! - the crates that read it for the program (`dirs`, `home`, `directories`,
//!   `dotenv`, `dotenvy`, `envy`, `which`) and `tempfile`'s temporary folders
//!   with no explicit folder (`tempdir`, `TempDir::new`, `NamedTempFile::new`:
//!   they read `TMPDIR`; the program makes no temporary file with a crate
//!   today);
//! - a variable `config.rs` does not list: the variables are a closed set
//!   (`Variable`, one variant each, its name written once), the list of names
//!   here equals it, and each name is in `blackbox/CONTRACT.md` or in a
//!   counted table of the undocumented;
//! - a `String` member of `Settings` for something that has a type, outside a
//!   counted allow-list.
//!
//! `env!` and `option_env!` are compile-time and are fine, so are
//! `env::consts`, `current_dir` and `current_exe`. The arguments are clap's:
//! `main.rs` parses them once (`Cli::try_parse`).
//!
//! Test modules are not read for the program's rule, but they may not set the
//! environment either (`set_var` and `remove_var` are unsafe-adjacent and
//! racy): what they read or set is a second counted table, so that it only
//! shrinks. Tests of `config` give it a reader and set nothing.
//!
//! The exceptions that remain are files that another effort is rewriting
//! ("after #100"); their numbers are exact, and one that is removed makes the
//! test fail until the number is lowered. `clippy.toml` has the same ban as a
//! commented block, because those files, `build.rs` and the black-box harness
//! trip it.
//!
//! Files only: nothing is built. Not read: vendored code.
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
use support::{code_of, root, rust_files, without_comments};

/// The functions of `std::env` that read or change what the process was given.
const BANNED: [&str; 10] = [
    "var",
    "var_os",
    "vars",
    "vars_os",
    "args",
    "args_os",
    "set_var",
    "remove_var",
    "temp_dir",
    "home_dir",
];

/// Names that read the environment whoever's they are.
const BANNED_WORDS: [&str; 3] = ["getenv", "secure_getenv", "environ"];

/// Crates that read the environment for the program.
const BANNED_CRATES: [&str; 8] = [
    "dirs",
    "home",
    "directories",
    "dotenv",
    "dotenvy",
    "envy",
    "which",
    "tempfile",
];

/// Temporary files and folders that name no folder (so read `TMPDIR`).
const BANNED_TEMP: [&str; 4] = ["tempdir", "tempfile", "TempDir::new", "NamedTempFile::new"];

/// The one home of the environment, and how many reads it makes.
const HOME: (&str, usize) = ("crates/vibe/src/config.rs", 1);

/// Files outside the home that still read it: "after #100", the engine's and
/// the program's own start-up are being rewritten by another effort.
const EXCEPTIONS: [(&str, usize); 2] = [
    // `database_address` reads `VIBE_DATABASE_URL` with `std::env::var_os(variable)`
    // (line 648), and `run` checks by hand what clap can: `--administrators-group`
    // needs `--stand-in-sign-in` (`requires`), `--storage-root` is a `PathBuf`,
    // `--outbound-private` a `value_parser`, and the loopback rule and the
    // domain. After #100 `main` calls `config::for_serve()` first (the TLS pair,
    // the key, the database address set and text, in the order of the start-up
    // failures), takes the address with `config::secret(Secret::DatabaseUrl)`,
    // and drops its own read and those checks.
    ("crates/vibe/src/main.rs", 1),
    // `std::env::temp_dir()` (line 147): the folder of the local run's
    // scratch files, which reads `TMPDIR`.
    ("crates/vibe/src/tool/project_tools.rs", 1),
];

/// What test modules read or set: only shrinks. `disk.rs` and `own_tls.rs`
/// make a folder in `temp_dir()`; the two vocabulary tests ask whether
/// `VIBE_WRITE_VOCABULARY` is set (to write the sample files).
const TEST_READS: [(&str, usize); 4] = [
    ("crates/vibe/src/disk.rs", 1),
    ("crates/vibe/src/own_tls.rs", 1),
    ("crates/vibe/src/gateway/vocabulary.rs", 1),
    ("crates/vibe/src/gateway/wire_samples.rs", 1),
];

/// The variables of `config::Variable`: the names are contract.
const NAMES: [&str; 19] = [
    "VIBE_CA_FILE",
    "VIBE_SECRET_KEY",
    "VIBE_TLS_CERT_FILE",
    "VIBE_TLS_KEY_FILE",
    "VIBE_DATABASE_URL",
    "VIBE_LOG",
    "VIBE_LOCAL_POSTGRES_BIN",
    "VIBE_LOCAL_POSTGRES_MIRROR",
    "VIBE_OIDC_CLIENT_SECRET",
    "VIBE_SETUP_CREDENTIAL",
    "VIBE_RESOURCE_READ_PASSWORD",
    "VIBE_RESOURCE_WRITE_PASSWORD",
    "VIBE_RESOURCE_STRUCTURE_PASSWORD",
    "BROWSER",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "HOME",
];

/// Names that `blackbox/CONTRACT.md` does not mention, each with its reason.
/// Only shrinks.
const UNDOCUMENTED: [(&str, &str); 0] = [];

/// `Settings` members that are a `String` or hold one, each with its reason.
const STRING_MEMBERS: [(&str, &str); 2] = [
    (
        "local_postgres_mirror",
        "the download builds its addresses from the text and judges each as it fetches it; config checks it is an http(s) address with a host",
    ),
    ("browser", "words handed to a child process, as written"),
];

fn is_name(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}

/// `word` as an identifier at `at` in `text`.
fn word_at(text: &str, at: usize, word: &str) -> bool {
    !text[..at].chars().next_back().is_some_and(is_name)
        && !text[at + word.len()..].chars().next().is_some_and(is_name)
}

/// The text after `::` (spaces allowed), if `rest` begins with it.
fn after_path(rest: &str) -> Option<&str> {
    rest.trim_start().strip_prefix("::").map(str::trim_start)
}

fn name_of(text: &str) -> String {
    text.chars().take_while(|c| is_name(*c)).collect()
}

/// The reads of the environment in `code`, one for each.
fn reads(code: &str) -> Vec<String> {
    let mut found = Vec::new();
    let flat: String = code.split_whitespace().collect::<Vec<_>>().join(" ");
    // `env :: name`, as a path (not `denv::`, not `env!`).
    for (at, _) in flat.match_indices("env") {
        if !word_at(&flat, at, "env") {
            continue;
        }
        let Some(after) = after_path(&flat[at + 3..]) else {
            continue;
        };
        let name = name_of(after);
        // Inside a `use` it is the next scan's.
        if BANNED.contains(&name.as_str()) && !in_use(&flat, at) {
            found.push(format!("env::{name}"));
        }
    }
    for word in BANNED_WORDS {
        for (at, _) in flat.match_indices(word) {
            if word_at(&flat, at, word) {
                found.push(word.to_owned());
            }
        }
    }
    // A crate that reads it: `dirs::config_dir()`, not `crate::home::x`.
    for name in BANNED_CRATES {
        for (at, _) in flat.match_indices(name) {
            let before = flat[..at].trim_end();
            if word_at(&flat, at, name)
                && !before.ends_with("::")
                && after_path(&flat[at + name.len()..]).is_some()
            {
                found.push(format!("{name}::"));
            }
        }
    }
    for word in BANNED_TEMP {
        for (at, _) in flat.match_indices(word) {
            if word_at(&flat, at, word) && flat[at + word.len()..].trim_start().starts_with('(') {
                found.push(format!("{word}("));
            }
        }
    }
    // `use ... env ...;`
    for (at, _) in flat.match_indices("use ") {
        if flat[..at].chars().next_back().is_some_and(is_name) {
            continue;
        }
        let end = flat[at..].find(';').map_or(flat.len(), |n| at + n);
        let statement = &flat[at + 4..end];
        for (e, _) in statement.match_indices("env") {
            if !word_at(statement, e, "env") {
                continue;
            }
            let after = statement[e + 3..].trim_start();
            if after.starts_with("as ") {
                found.push("use env as".to_owned());
            } else if let Some(items) = after_path(after) {
                if items.starts_with('*') {
                    found.push("use env::*".to_owned());
                } else if let Some(list) = items.strip_prefix('{') {
                    for item in list.split('}').next().unwrap_or("").split(',') {
                        let item = item.trim();
                        let name = name_of(item);
                        if name == "self" && item[4..].trim_start().starts_with("as ") {
                            found.push("use env::{self as}".to_owned());
                        } else if BANNED.contains(&name.as_str()) {
                            found.push(format!("use env::{name}"));
                        }
                    }
                } else {
                    let name = name_of(items);
                    if BANNED.contains(&name.as_str()) {
                        found.push(format!("use env::{name}"));
                    }
                }
            }
        }
        // `use dirs;`, `use which as w;`
        let first = name_of(statement.trim_start_matches("::"));
        if BANNED_CRATES.contains(&first.as_str()) && !statement.contains("::") {
            found.push(format!("use {first}"));
        }
    }
    found
}

/// Whether the position `at` of `flat` is inside a `use` statement.
fn in_use(flat: &str, at: usize) -> bool {
    let start = flat[..at].rfind(';').map_or(0, |n| n + 1);
    flat[start..at]
        .split_whitespace()
        .any(|word| word == "use" || word.starts_with("use{"))
}

/// The sources: path from the root, whole text.
fn sources() -> Vec<(String, String)> {
    let mut files = Vec::new();
    rust_files(&root().join("crates/vibe/src"), &mut files);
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
            (shown, fs::read_to_string(&file).unwrap())
        })
        .collect()
}

/// Reads in the program's code, and in the test modules only.
fn counts() -> (BTreeMap<String, usize>, BTreeMap<String, usize>) {
    let (mut code, mut tests) = (BTreeMap::new(), BTreeMap::new());
    for (file, text) in sources() {
        let in_code = reads(&code_of(&text)).len();
        let in_all = reads(&without_comments(&text)).len();
        if in_code > 0 {
            code.insert(file.clone(), in_code);
        }
        if in_all > in_code {
            tests.insert(file, in_all - in_code);
        }
    }
    (code, tests)
}

/// Checks `found` against `allowed`, both ways.
fn hold(what: &str, found: &BTreeMap<String, usize>, allowed: &BTreeMap<&str, usize>) {
    let mut wrong = Vec::new();
    for (file, has) in found {
        let may = allowed.get(file.as_str()).copied().unwrap_or(0);
        if *has > may {
            wrong.push(format!(
                "{file} {what} {has} times; {may} allowed. Take the setting from crate::config (a member of config::Settings, or config::secret for a secret), and the arguments from clap (AGENTS.md, rule 27)."
            ));
        }
    }
    for (file, may) in allowed {
        let has = found.get(*file).copied().unwrap_or(0);
        if has < *may {
            wrong.push(format!(
                "{file} now {what} {has}, and this test allows {may}: lower the number (the list only shrinks)."
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn the_environment_is_read_by_config_alone_and_the_exceptions_only_shrink() {
    let (code, _) = counts();
    let mut allowed: BTreeMap<&str, usize> = EXCEPTIONS.iter().copied().collect();
    allowed.insert(HOME.0, HOME.1);
    hold("reads the environment or the command line", &code, &allowed);
}

#[test]
fn test_modules_read_the_environment_as_little_as_they_did_and_set_nothing() {
    let (_, tests) = counts();
    let allowed: BTreeMap<&str, usize> = TEST_READS.iter().copied().collect();
    hold(
        "reads or sets the environment in its tests",
        &tests,
        &allowed,
    );
    // None of the reads is a write.
    for (file, text) in sources() {
        let all = reads(&without_comments(&text));
        assert!(
            !all.iter()
                .any(|r| r.contains("set_var") || r.contains("remove_var")),
            "{file} sets the environment: a test gives config a reader instead"
        );
    }
}

/// The names in the `variables! { .. }` of `config.rs`, in its order.
fn listed_names(config: &str) -> Vec<(String, String)> {
    let from = config.find("variables! {").unwrap();
    let block = &config[from..];
    let block = &block[..block.find("\n}").unwrap()];
    block
        .lines()
        .filter_map(|line| {
            let (variant, name) = line.trim().split_once(" = ")?;
            let name = name.trim().strip_prefix('"')?.split('"').next()?;
            Some((variant.to_owned(), name.to_owned()))
        })
        .collect()
}

#[test]
fn the_variables_are_the_closed_set_and_their_names_are_contract() {
    let config = fs::read_to_string(root().join(HOME.0)).unwrap();
    let listed: Vec<String> = listed_names(&config).into_iter().map(|(_, n)| n).collect();
    let table: Vec<String> = NAMES.iter().map(|n| (*n).to_owned()).collect();
    assert_eq!(
        listed, table,
        "config::Variable and the list of names in this test differ: a new variable is a variant there and a name here (and in blackbox/CONTRACT.md)"
    );
    // The one reader takes a `Variable`.
    assert!(config.contains("fn from_process(variable: Variable)"));
    assert!(!config.contains("fn from_process(name: &str)"));
    let contract = fs::read_to_string(root().join("blackbox/CONTRACT.md")).unwrap();
    let mentioned = |name: &str| {
        contract
            .match_indices(name)
            .any(|(at, _)| word_at(&contract, at, name))
    };
    let undocumented: Vec<&str> = NAMES.iter().copied().filter(|n| !mentioned(n)).collect();
    let counted: Vec<&str> = UNDOCUMENTED.iter().map(|(n, _)| *n).collect();
    assert_eq!(
        undocumented, counted,
        "the variables CONTRACT.md does not name differ from the counted table (the table only shrinks)"
    );
    for (name, reason) in UNDOCUMENTED {
        assert!(!reason.is_empty(), "{name} needs its reason");
    }
}

/// The members of `pub struct Settings`, with their types.
fn members(config: &str, name: &str) -> Vec<(String, String)> {
    let from = config.find(&format!("pub struct {name} {{")).unwrap();
    let body = &config[from..];
    let body = &body[..body.find("\n}").unwrap()];
    let body = without_comments(body);
    let mut out = Vec::new();
    for line in body.lines().skip(1) {
        let line = line.trim().trim_start_matches("pub ");
        if let Some((member, ty)) = line.split_once(':') {
            out.push((
                member.trim().to_owned(),
                ty.trim().trim_end_matches(',').to_owned(),
            ));
        }
    }
    out
}

#[test]
fn settings_has_no_bare_string_for_something_that_has_a_type() {
    let config = fs::read_to_string(root().join(HOME.0)).unwrap();
    let with_string: Vec<String> = members(&config, "Settings")
        .into_iter()
        .filter(|(_, ty)| ty.contains("String"))
        .map(|(member, _)| member)
        .collect();
    let allowed: Vec<String> = STRING_MEMBERS
        .iter()
        .map(|(m, _)| (*m).to_owned())
        .collect();
    assert_eq!(
        with_string, allowed,
        "a member of Settings that is a String needs a type (a path, an enum, a Hidden), or a row with its reason in STRING_MEMBERS"
    );
    // And no secret is a member: a secret is read when it is taken.
    for (member, ty) in members(&config, "Settings") {
        assert!(
            !ty.contains("Hidden"),
            "{member} holds a secret in the static settings: read it with config::secret when it is taken"
        );
    }
}

#[test]
fn the_home_is_where_the_module_map_says_and_is_listed() {
    let map = fs::read_to_string(root().join("docs/architecture/module-map.md")).unwrap();
    assert!(
        map.contains("- `config`:"),
        "the module map does not list `config`"
    );
    assert!(root().join(HOME.0).is_file());
}

#[test]
fn the_reader_sees_each_form_a_read_can_take() {
    // Each sample is at least one read.
    let each = [
        "let v = std::env::var(\"X\");",
        "let v = std::env::var_os(\"X\");",
        "for (a, b) in std::env::vars() {}",
        "for (a, b) in std::env::vars_os() {}",
        "let a: Vec<String> = std::env::args().collect();",
        "let a = std::env::args_os();",
        "unsafe { std::env::set_var(\"X\", \"1\") }",
        "unsafe { std::env::remove_var(\"X\") }",
        "let t = std::env::temp_dir();",
        "let h = std::env::home_dir();",
        "use std::env;\nfn f() { let v = env::var(\"X\"); }",
        "use std::env;\nfn f() { let v = env :: var_os(\"X\"); }",
        "let v = std::env\n    ::var(\"X\");",
        "use std::env::var;",
        "use std::env::var_os as read;",
        "use std::env::{self, args};",
        "use std::{env::{var, vars}, io};",
        "use std::env::*;",
        "use std::env as e;\nfn f() { e::var(\"X\"); }",
        "use std::env::{self as e};\nfn f() { e::var(\"X\"); }",
        "let v = unsafe { libc::getenv(p) };",
        "let v = unsafe { libc::secure_getenv(p) };",
        "extern \"C\" { static environ: *const *const u8; }",
        "use std::{env};\nfn f() { env::args(); }",
        "let d = dirs::config_dir();",
        "let d = home::home_dir();",
        "let d = directories::ProjectDirs::from(a, b, c);",
        "dotenvy::dotenv().ok();",
        "dotenv::dotenv().ok();",
        "let c: Config = envy::from_env().unwrap();",
        "let p = which::which(\"git\");",
        "use dirs;",
        "use which::which;",
        "let d = tempfile::tempdir().unwrap();",
        "let d = TempDir::new().unwrap();",
        "let f = NamedTempFile::new().unwrap();",
        "let f = tempfile().unwrap();",
    ];
    for sample in each {
        assert!(!reads(sample).is_empty(), "not seen: {sample}");
    }
    // Each sample is not one.
    let none = [
        "let o = env!(\"CARGO_PKG_VERSION\");",
        "let o = option_env!(\"X\");",
        "let os = std::env::consts::OS;",
        "let d = std::env::current_dir();",
        "let d = std::env::current_exe();",
        "let v = denv::var(\"X\");",
        "let v = config::var(\"X\");",
        "fn environment() {}",
        "let args = Args::of(x);",
        "use std::env::consts::ARCH;",
        "use std::env;",
        "let v = settings.var;",
        "let p = crate::home::folder();",
        "let d = TempDir::new_in(folder).unwrap();",
        "let f = NamedTempFile::new_in(folder).unwrap();",
        "let which = 1; let home = 2;",
        "fn tempdir_in(x: u8) {}",
    ];
    for sample in none {
        assert!(
            reads(sample).is_empty(),
            "seen, wrongly: {sample}: {:?}",
            reads(sample)
        );
    }
    // A `use` and its call are counted once each form.
    assert_eq!(reads("use std::env::var;\nfn f() { var(\"X\"); }").len(), 1);
    assert_eq!(reads("use std::env;\nfn f() { env::var(\"X\"); }").len(), 1);
}

#[test]
fn the_name_list_and_member_readers_see_what_they_should() {
    let sample = "variables! {\n    A = \"VIBE_A\",\n    B = \"B\",\n}\n";
    assert_eq!(
        listed_names(sample),
        [
            ("A".to_owned(), "VIBE_A".to_owned()),
            ("B".to_owned(), "B".to_owned())
        ]
    );
    let sample = "pub struct Settings {\n    pub a: Option<PathBuf>,\n    // c: String,\n    pub b: Vec<String>,\n}\n";
    assert_eq!(
        members(sample, "Settings"),
        [
            ("a".to_owned(), "Option<PathBuf>".to_owned()),
            ("b".to_owned(), "Vec<String>".to_owned())
        ]
    );
}

#[test]
fn the_home_makes_its_one_read_and_the_rule_is_in_agents_md() {
    let home = fs::read_to_string(root().join(HOME.0)).unwrap();
    assert_eq!(reads(&code_of(&home)).len(), HOME.1);
    let agents = fs::read_to_string(root().join("AGENTS.md")).unwrap();
    assert!(
        agents.contains("27. **The environment is read once"),
        "AGENTS.md has no rule 27 for the environment"
    );
}
