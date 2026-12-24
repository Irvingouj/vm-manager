//! A fact that is written in more than one file is the same in each. These
//! are the ones no build ties together: the program is Rust, the SDK's
//! tooling is JavaScript, a fixture project is a folder of plain files, and
//! the release's image is named in a workflow, a script and the harness.
//!
//! - The names no Application may take: `crates/protocol/src/application_name.rs` and the
//!   SDK's check of a Manifest (`sdk/src/tooling/manifest.ts`), which refuses
//!   before the API would.
//! - The `tsconfig.json` a new project is given (`crates/vibe/template/`)
//!   and the copies the fixture projects carry: the fixtures stand for what
//!   `vibe new` writes, so they are held to it (but `allowJs`, in the ones
//!   whose hostile calls are JavaScript).
//! - The exact versions of the tools the npm workspace pins, one each
//!   wherever a `package.json` pins one exactly.
//! - The image a release publishes and the glibc setting for a manual launch.
//! - The commands the site's page of commands is captured for
//!   (`site/scripts/capture-commands.sh`) and the commands the tool's clap
//!   derive declares.
//!
//! - The declarations of the globals (`sdk/globals.d.ts`) and what the SDK's
//!   tooling makes of TypeScript's library files.
//!
//! Node reads the SDK's TypeScript declarations and regenerates its globals.
#![expect(
    clippy::string_slice,
    reason = "source text is sliced at positions found in that same text"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

mod support;
use support::{read, root};

#[test]
fn upgrade_waiters_take_the_programs_migration_lock() {
    let mark = "const MIGRATIONS_LOCK: i64 =";
    assert_eq!(
        line_with("crates/vibe/src/own_db/mod.rs", mark).trim(),
        line_with("blackbox/tests/history_upgrade_lock.rs", mark).trim()
    );
}

#[test]
fn own_database_form_agrees_with_the_contract_and_upgrade_fixtures() {
    let form = blackbox::history_earlier::CURRENT_FORM;
    assert_eq!(
        line_with("crates/vibe/src/own_db/mod.rs", "pub const FORM:").trim(),
        format!("pub const FORM: i32 = {form};")
    );
    assert!(
        line_with("blackbox/CONTRACT.md", "The current own database form is")
            .contains(&format!("The current own database form is {form}."))
    );
}

/// The texts between double quotes in `text`.
fn quoted(text: &str) -> Vec<String> {
    text.split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

/// The first line of `path` that has `mark`.
fn line_with(path: &str, mark: &str) -> String {
    read(path)
        .lines()
        .find(|line| line.contains(mark))
        .unwrap_or_else(|| panic!("{path}: no line with {mark:?}"))
        .to_owned()
}

/// The files named `name` under `folder`, outside what is installed or
/// built.
fn files_named(folder: &Path, name: &str, into: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(folder).unwrap() {
        let path = entry.unwrap().path();
        let last = path.file_name().unwrap().to_str().unwrap().to_owned();
        if path.is_dir() {
            if last != "node_modules" && last != "target" && !last.starts_with('.') {
                files_named(&path, name, into);
            }
        } else if last == name {
            into.push(path);
        }
    }
}

#[test]
fn the_sdk_reserves_the_names_the_program_reserves() {
    let origin = read("crates/protocol/src/application_name.rs");
    // `pub const API_NAME: &str = "api";` and its like, by name.
    let named: BTreeMap<&str, String> = origin
        .lines()
        .filter_map(|line| {
            let rest = line.strip_prefix("pub const ")?;
            let (name, value) = rest.split_once(": &str = ")?;
            Some((name, quoted(value).into_iter().next()?))
        })
        .collect();
    let list = line_with(
        "crates/protocol/src/application_name.rs",
        "pub const RESERVED_NAMES",
    );
    let list = &list[list.find("= [").unwrap() + 3..list.rfind(']').unwrap()];
    let program: BTreeSet<String> = list
        .split(',')
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(|part| match part.strip_prefix('"') {
            Some(text) => text.trim_end_matches('"').to_owned(),
            None => named
                .get(part)
                .unwrap_or_else(|| panic!("application_name.rs: {part} is not a text constant"))
                .clone(),
        })
        .collect();
    let sdk: BTreeSet<String> = quoted(&line_with(
        "sdk/src/tooling/manifest.ts",
        "const RESERVED = new Set(",
    ))
    .into_iter()
    .collect();
    assert!(
        program.len() >= 3,
        "application_name.rs: the reserved names were not read: {program:?}"
    );
    assert_eq!(
        program, sdk,
        "the names no Application may take differ between crates/protocol/src/application_name.rs (left) \
         and sdk/src/tooling/manifest.ts (right): `vibe check` and the API would disagree about \
         a name. Change both."
    );
}

#[test]
fn a_fixture_project_has_the_tsconfig_a_new_project_is_given() {
    let given = read("crates/vibe/template/tsconfig.json");
    let mut copies = Vec::new();
    files_named(
        &root().join("blackbox/fixtures"),
        "tsconfig.json",
        &mut copies,
    );
    files_named(
        &root().join("blackbox/sdk-types/projects"),
        "tsconfig.json",
        &mut copies,
    );
    assert!(
        copies.len() >= 5,
        "the fixture projects were not found: {copies:?}"
    );
    // One line may differ, in a fixture project whose hostile calls are
    // JavaScript (`src/hostile.js`, counted by sdk/check.js): `allowJs`, so
    // that its TypeScript imports that module, which no type checker reads
    // (no `checkJs`). A new project is given no JavaScript, and no `allowJs`.
    let allow_js = "    \"forceConsistentCasingInFileNames\": true,\n    \"allowJs\": true,\n";
    let without_allow_js = "    \"forceConsistentCasingInFileNames\": true,\n";
    assert!(
        given.contains(without_allow_js) && !given.contains(allow_js),
        "crates/vibe/template/tsconfig.json: the line `allowJs` is held after is not there, \
         or the template has `allowJs`: change this test with it"
    );
    let mut with_allow_js = Vec::new();
    let differing: Vec<_> = copies
        .iter()
        .filter(|path| {
            let text = fs::read_to_string(path).unwrap();
            let hostile = path.with_file_name("src").join("hostile.js");
            if text.contains(allow_js) {
                with_allow_js.push(*path);
                !hostile.is_file() || text.replacen(allow_js, without_allow_js, 1) != given
            } else {
                hostile.exists() || text != given
            }
        })
        .collect();
    assert!(
        differing.is_empty(),
        "these fixture projects' tsconfig.json is not the one `vibe new` writes \
         (crates/vibe/template/tsconfig.json): {differing:?}. A fixture stands for a real \
         project: when the template's file changes, copy it to each. The one line that may \
         differ is `\"allowJs\": true,` after `forceConsistentCasingInFileNames`, in a project \
         that has a `src/hostile.js` (and must, in one that has)."
    );
    assert!(
        with_allow_js.len() >= 4,
        "the fixture projects with hostile JavaScript were not found: {with_allow_js:?}"
    );
}

#[test]
fn a_tool_pinned_exactly_is_one_version_everywhere() {
    let mut manifests = Vec::new();
    for folder in ["sdk", "blackbox"] {
        files_named(&root().join(folder), "package.json", &mut manifests);
    }
    let mut pins: BTreeMap<&str, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    for manifest in &manifests {
        let text = fs::read_to_string(manifest).unwrap();
        for tool in ["drizzle-orm", "esbuild", "typescript"] {
            let mark = format!("\"{tool}\": \"");
            let Some(at) = text.find(&mark) else { continue };
            let version: String = text[at + mark.len()..]
                .chars()
                .take_while(|c| *c != '"')
                .collect();
            // A range (the SDK's peer dependence) is not a pin.
            if version.chars().all(|c| c.is_ascii_digit() || c == '.') {
                let shown = manifest.strip_prefix(root()).unwrap().display().to_string();
                pins.entry(tool)
                    .or_default()
                    .entry(version)
                    .or_default()
                    .push(shown);
            }
        }
    }
    assert_eq!(pins.len(), 3, "the pins were not found: {pins:?}");
    for (tool, versions) in &pins {
        assert_eq!(
            versions.len(),
            1,
            "{tool} is pinned at more than one version: {versions:?}. One version, in every \
             package.json and in package-lock.json."
        );
    }
}

#[test]
fn the_released_image_has_one_name() {
    let after = |path: &str, mark: &str| {
        let line = line_with(path, mark);
        let rest = line.split_once(mark).unwrap().1;
        rest.trim()
            .trim_matches('"')
            .trim_end_matches("\";")
            .to_owned()
    };
    let workflow = after(".github/workflows/release.yml", "      IMAGE: ");
    let script = after("scripts/release-check.sh", "image=");
    let harness = after("blackbox/src/release.rs", "pub const IMAGE: &str = ");
    assert!(
        workflow.contains('/'),
        "the workflow's image was not read: {workflow:?}"
    );
    assert_eq!(
        (workflow.as_str(), workflow.as_str()),
        (script.as_str(), harness.as_str()),
        "the image's name differs between .github/workflows/release.yml ({workflow}), \
         scripts/release-check.sh ({script}) and blackbox/src/release.rs ({harness})"
    );
}

const GLIBC_SETTING: &str = "MALLOC_MMAP_THRESHOLD_=32768";

#[test]
fn only_the_runtime_stage_sets_the_glibc_threshold() {
    // Join continued instructions so a second assignment cannot hide on the next line.
    let dockerfile = read("Dockerfile")
        .lines()
        .map(str::trim_end)
        .filter(|line| !line.trim_start().starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
        .replace("\\\n", "");
    let mut stage = 0;
    let mut settings = Vec::new();
    for line in dockerfile.lines() {
        let Some((instruction, args)) = line.trim().split_once(char::is_whitespace) else {
            continue;
        };
        if instruction.eq_ignore_ascii_case("FROM") {
            stage += 1;
        } else if instruction.eq_ignore_ascii_case("ENV")
            && args.split_whitespace().any(|word| {
                let word = word.trim_start_matches(['"', '\'']);
                word.starts_with("MALLOC_")
                    || word.starts_with("GLIBC_TUNABLES")
                    || word.starts_with("LD_PRELOAD")
            })
        {
            settings.push((stage, args.trim()));
        }
    }
    assert!(
        stage >= 2,
        "Dockerfile: expected builder and runtime stages"
    );
    assert_eq!(
        settings,
        [(stage, GLIBC_SETTING)],
        "Dockerfile: set only ENV {GLIBC_SETTING} once in the final stage"
    );
}

#[test]
fn the_manual_glibc_launch_matches_the_runtime_image() {
    let command = format!("{GLIBC_SETTING} vibe serve");
    let guide = read("deploy/README.md");
    assert!(
        guide.lines().any(|line| line.trim() == command) || guide.contains(&format!("`{command}`")),
        "deploy/README.md: show `{command}` for a manual glibc launch"
    );
}

#[test]
fn the_released_tool_has_one_list_of_targets() {
    // `            target: x86_64-unknown-linux-gnu` in the workflow's matrix.
    let workflow: BTreeSet<String> = read(".github/workflows/release.yml")
        .lines()
        .filter_map(|line| line.trim().strip_prefix("target: "))
        .map(|target| target.trim().to_owned())
        .collect();
    // `for target in x86_64-unknown-linux-gnu aarch64-apple-darwin; do`.
    let script: BTreeSet<String> = line_with("scripts/release-check.sh", "for target in ")
        .split_once("for target in ")
        .unwrap()
        .1
        .trim_end_matches("; do")
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    assert!(
        workflow.len() >= 2 && workflow.iter().all(|t| t.contains('-')),
        "the workflow's targets were not read: {workflow:?}"
    );
    assert_eq!(
        workflow, script,
        "the tool's targets differ between .github/workflows/release.yml ({workflow:?}) and \
         scripts/release-check.sh ({script:?}): make the two lists the same"
    );
}

// ---------------------------------------------------------------- the host's words in the SDK
//
// The words the host says to Application code are written once, in the enums
// of `crates/vibe/src/gateway/vocabulary.rs` (and `check::Reason` for a
// statement's), and the gateway writes every one of its answers through them;
// `sdk/src/vocabulary.ts` is rendered from them, and a unit test of the
// program holds the file to the enums, and each constant of the engine's
// boundary that the gateway reads (`boundary::NO_REQUEST_REASON`, `WORD_CALLS`,
// `WORD_BYTES`, `WORD_UNAVAILABLE`) equal to its enum's word. What is left to
// read here is the runner's own answers (`runner/host.rs`: a bound refused, a
// call refused): since 2026-11-30 they are written through the gateway's
// types (`Failed::limit(LimitWord::..)`, `Refusal`), and this holds that no
// word is written there as a literal again, and that each `LimitWord` the
// runner names is a word the SDK types.

/// The words of the list `name` in `sdk/src/vocabulary.ts`: the file the
/// host's own enums render (`crates/vibe/src/gateway/vocabulary.rs`), so that
/// the words the gateway's source writes are held to the enums' too.
fn vocabulary_words(name: &str) -> BTreeSet<String> {
    let text = read("sdk/src/vocabulary.ts");
    let at = text
        .find(&format!("export const {name} = ["))
        .unwrap_or_else(|| panic!("sdk/src/vocabulary.ts: no `export const {name}`"));
    let body = &text[at..];
    let end = body
        .find("] as const;")
        .unwrap_or_else(|| panic!("sdk/src/vocabulary.ts: {name} does not end"));
    quoted(&body[..end]).into_iter().collect()
}

/// The quoted word after each `"{key}": ` of `code`.
fn words_after_key(code: &str, key: &str) -> BTreeSet<String> {
    let mark = format!("\"{key}\": \"");
    code.match_indices(&mark)
        .filter_map(|(at, _)| {
            let rest = &code[at + mark.len()..];
            rest.find('"').map(|end| rest[..end].to_owned())
        })
        .collect()
}

#[test]
fn the_runners_own_answers_say_words_the_sdk_types() {
    let code = support::code_of(&read("crates/vibe/src/runner/host.rs"));
    let kinds = words_after_key(&code, "kind");
    let limits = words_after_key(&code, "limit");
    assert!(
        kinds.is_empty() && limits.is_empty() && !code.contains("json!"),
        "crates/vibe/src/runner/host.rs writes an answer by hand (kinds {kinds:?}, limits \
         {limits:?}): write it through the gateway's types (`Failed`, `Refusal`)"
    );
    assert!(
        code.contains("Failed::limit("),
        "the runner's answer to a bound refused was not found (`Failed::limit(..)`)"
    );
    // The words of `LimitWord`, from its `words!` block.
    let vocabulary = read("crates/vibe/src/gateway/vocabulary.rs");
    let block = vocabulary
        .split_once("LimitWord {")
        .and_then(|(_, rest)| rest.split_once("\n    }"))
        .map(|(block, _)| block)
        .unwrap_or_default();
    let word_of: BTreeMap<String, String> = block
        .lines()
        .filter_map(|line| {
            let (variant, rest) = line.trim().split_once(" => \"")?;
            Some((variant.to_owned(), rest.split_once('"')?.0.to_owned()))
        })
        .collect();
    let named: BTreeSet<String> = code
        .match_indices("LimitWord::")
        .filter_map(|(at, mark)| {
            let rest = &code[at + mark.len()..];
            let end = rest.find(|c: char| !c.is_ascii_alphanumeric())?;
            word_of.get(&rest[..end]).cloned()
        })
        .collect();
    assert!(
        named.len() >= 2,
        "the runner's limits were not read: {named:?} of {word_of:?}"
    );
    let failure_kinds = vocabulary_words("FAILURE_KINDS");
    assert!(
        failure_kinds.contains("limit"),
        "sdk/src/vocabulary.ts (FAILURE_KINDS) does not have `limit`"
    );
    let limit_words = vocabulary_words("LIMIT_WORDS");
    for limit in &named {
        assert!(
            limit_words.contains(limit),
            "crates/vibe/src/runner/host.rs answers with the limit {limit:?}, which sdk/src/vocabulary.ts (LIMIT_WORDS) does not have"
        );
    }
}

#[test]
fn the_sdk_package_ships_its_code_and_not_its_own_checks() {
    // `sdk/package.json`'s `files` names what `npm pack` puts in the package;
    // the SDK's own checks (check.js, the structure it checks against, the
    // table of its casts), its source and its compiler's configuration stay
    // out. A new file of the SDK that is not named there would be missing
    // from the package, so each is either named or one of these.
    const CHECKS: [&str; 9] = [
        "check.js",
        "wire-samples.json",
        "build.js",
        "check-own-structure.d.ts",
        "boundaries.json",
        "tsconfig.json",
        "tsconfig.tooling.json",
        "src",
        "package.json",
    ];
    let package: serde_json::Value = serde_json::from_str(&read("sdk/package.json")).unwrap();
    let files: BTreeSet<String> = package["files"]
        .as_array()
        .expect("sdk/package.json: no `files`")
        .iter()
        .map(|file| file.as_str().unwrap().to_owned())
        .collect();
    // A folder is named by the files in it (`tooling/main.js`), one by one:
    // a folder named whole would pack whatever is left in it.
    let named_folders: BTreeSet<&str> = files
        .iter()
        .filter_map(|file| file.split_once('/').map(|(folder, _)| folder))
        .collect();
    for named in &files {
        assert!(
            !root().join("sdk").join(named).is_dir(),
            "sdk/package.json: `files` names the folder {named}: name its files one by one"
        );
        assert!(
            root().join("sdk").join(named).exists(),
            "sdk/package.json: `files` names {named}, and there is no such file or folder in \
             sdk/ (crates/vibe/build.rs fails the build on it too)"
        );
    }
    for check in CHECKS {
        assert!(
            !files.contains(check),
            "sdk/package.json: `files` names {check}, which is the SDK's own check"
        );
    }
    let mut unnamed = Vec::new();
    for entry in fs::read_dir(root().join("sdk")).unwrap() {
        let name = entry.unwrap().file_name().to_str().unwrap().to_owned();
        if !name.starts_with('.')
            && name != "node_modules"
            && !CHECKS.contains(&name.as_str())
            && !files.contains(&name)
            && !named_folders.contains(name.as_str())
        {
            unnamed.push(name);
        }
    }
    assert!(
        unnamed.is_empty(),
        "sdk/ holds {unnamed:?}, which neither `files` of sdk/package.json names nor is one of \
         the SDK's own checks: name it, or add it to this test's list of checks"
    );
}

// Read whole initializers. An unfamiliar expression must never silently
// contribute just its first literal.
fn quantity(expr: &syn::Expr) -> Option<u64> {
    match expr {
        syn::Expr::Lit(syn::ExprLit {
            lit: syn::Lit::Int(n),
            ..
        }) => n.base10_parse().ok(),
        syn::Expr::Paren(p) => quantity(&p.expr),
        syn::Expr::Binary(b) => {
            let left = quantity(&b.left)?;
            let right = quantity(&b.right)?;
            match b.op {
                syn::BinOp::Mul(_) => left.checked_mul(right),
                syn::BinOp::Shl(_) => left.checked_mul(1_u64.checked_shl(right.try_into().ok()?)?),
                _ => None,
            }
        }
        _ => None,
    }
}

fn host_limit(file: &syn::File, path: &str, name: &str) -> u64 {
    let mut found = file.items.iter().filter_map(|item| match item {
        syn::Item::Const(c) if c.ident == name => Some(&c.expr),
        _ => None,
    });
    let expr = found
        .next()
        .unwrap_or_else(|| panic!("{path}: missing {name}"));
    assert!(found.next().is_none(), "{path}: ambiguous {name}");
    quantity(expr).unwrap_or_else(|| panic!("{path}: unsupported {name} initializer"))
}

#[test]
fn chunk_size_uses_the_whole_byte_count() {
    for source in ["64 * 1024", "(1_024 * 64)", "65_536", "64 << 10"] {
        assert_eq!(quantity(&syn::parse_str(source).unwrap()), Some(65536));
    }
    assert_eq!(quantity(&syn::parse_quote!(64 * 1000)), Some(64000));
    assert_eq!(quantity(&syn::parse_quote!(65536 + unknown)), None);
}

#[test]
fn the_sdk_and_host_agree_on_history_and_storage_limits() {
    let mut limits = BTreeMap::new();
    for (path, names) in [
        (
            "crates/vibe/src/gateway/args.rs",
            &["HISTORY_LIMIT", "HISTORY_DEFAULT_LIMIT"][..],
        ),
        (
            "crates/vibe/src/storage/mod.rs",
            &["PAGE", "DEFAULT_PAGE", "CHUNK", "CONTENT_TYPE_BYTES"][..],
        ),
    ] {
        let file = syn::parse_file(&read(path)).unwrap();
        for &name in names {
            limits.insert(name, host_limit(&file, path, name));
        }
    }
    let checked = blackbox::sdk::node(&[
        "blackbox/tests/support/sdk_limits.test.mjs",
        &serde_json::to_string(&limits).unwrap(),
    ]);
    assert_eq!(
        checked.code,
        Some(0),
        "{}\n{}",
        checked.stdout,
        checked.stderr
    );
}

#[test]
fn the_sdk_sends_only_operations_the_gateway_dispatches() {
    // The gateway's operation names are the `HostCall` enum. Every operation the SDK
    // names in a call (`invoke("sql", ..)`, `run("storage.get", ..)`) is a
    // word of it, and every arm the SDK's calls reach is
    // named: `sdk/check.js` holds the members of each call's arguments.
    let mut sent = BTreeSet::new();
    for file in [
        "sdk/src/runtime.ts",
        "sdk/src/storage.ts",
        "sdk/src/history.ts",
    ] {
        let text = read(file);
        for opener in ["invoke(\"", "run(\""] {
            for (at, _) in text.match_indices(opener) {
                let rest = &text[at + opener.len()..];
                sent.insert(rest[..rest.find('"').unwrap()].to_owned());
            }
        }
    }
    let mut dispatched = BTreeSet::new();
    // The gateway's dispatch matches the `HostCall` set, which is one
    // `words!` block of `Variant => "word"` lines (ADR 0036), in
    // `boundary.rs` (the engine reads two of its words too; the gateway's
    // vocabulary re-exports it).
    let vocabulary = read("crates/protocol/src/boundary.rs");
    let block = vocabulary
        .split_once("HostCall {")
        .and_then(|(_, rest)| rest.split_once("\n    }"))
        .map(|(block, _)| block)
        .unwrap_or_default();
    // The Gateway matches HostCall exhaustively in one place. Require
    // every variant to be named there even if a catch-all is added.
    let dispatch = support::code_of(&read("crates/vibe/src/gateway/mod.rs"));
    for line in block.lines() {
        if let Some((variant, _)) = line.trim().split_once(" => ") {
            assert!(
                dispatch.contains(&format!("HostCall::{variant}")),
                "HostCall::{variant} has no arm in gateway/mod.rs"
            );
        }
    }
    for line in block.lines() {
        let line = line.trim();
        if let Some((_, rest)) = line.split_once("=> \"")
            && let Some((word, _)) = rest.split_once('"')
        {
            dispatched.insert(word.to_owned());
        }
    }
    let expected: BTreeSet<String> = [
        "enqueue",
        "sql",
        "history",
        "tx.begin",
        "tx.commit",
        "tx.rollback",
        "storage.head",
        "storage.get",
        "storage.put",
        "storage.delete",
        "storage.list",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(
        sent, expected,
        "the operations the SDK names in sdk/src changed: update this list and the SDK's check of what it sends (sdk/check.js, 8)"
    );
    let unknown: Vec<_> = sent.difference(&dispatched).collect();
    assert!(
        unknown.is_empty(),
        "the SDK sends {unknown:?}, which no word of `HostCall` (boundary.rs) names"
    );
}

/// The environment variables the rig reads in Rust and a script sets or reads
/// in bash, and the words both say about them: `VIBE_TEST_BROWSER`
/// (`blackbox/src/firefox.rs` and `scripts/gate.sh`, which stops before
/// anything is built in the tests' own words) and `VIBE_INSTALL_IMAGE`
/// (`blackbox/src/install.rs` and `scripts/install-gate.sh`, which exports
/// it). Of the other variables of the scripts, `VIBE_IMAGE` and
/// `VIBE_VERSION` are held by `release_versions.rs` (the compose file's and
/// the Dockerfile's defaults), and `VIBE_TEST_SCOPE_CAP`, `VIBE_TEST_THREADS`
/// (`scripts/test-capped.sh`), `PORT` (`site/scripts/preview.mjs`) and
/// `SHOW_ANY` (`sdk/check.js`, a developer's switch) are read by one file each
/// and named in no other; the site's `BASE_PATH` is the next test's.
#[test]
fn the_rig_and_the_scripts_name_their_shared_variables_alike() {
    let firefox = read("blackbox/src/firefox.rs");
    let gate = read("scripts/gate.sh");
    let constant = |name: &str| {
        let mark = format!("pub const {name}: &str =");
        let at = firefox
            .find(&mark)
            .unwrap_or_else(|| panic!("blackbox/src/firefox.rs: no {mark:?}"));
        let after = &firefox[at + mark.len()..];
        let text = after.split_once("\";").unwrap().0;
        text.split_once('"').unwrap().1.to_owned()
    };
    let env = constant("ENV");
    assert_eq!(env, "VIBE_TEST_BROWSER");
    assert!(
        gate.contains(&format!("${{{env}:-}}")),
        "scripts/gate.sh does not read {env}, the variable blackbox/src/firefox.rs reads"
    );
    for (name, script) in [
        ("NO_BROWSER", "no_browser="),
        ("WHAT_TO_DO", "what_to_do="),
        ("NOT_ABSOLUTE", "not_absolute="),
    ] {
        let said = quoted(&line_with("scripts/gate.sh", script))
            .into_iter()
            .next()
            .unwrap();
        assert_eq!(
            said,
            constant(name),
            "scripts/gate.sh's {script} and blackbox/src/firefox.rs's {name} differ"
        );
    }
    assert!(
        read("blackbox/src/install.rs").contains("std::env::var(\"VIBE_INSTALL_IMAGE\")"),
        "blackbox/src/install.rs no longer reads VIBE_INSTALL_IMAGE by that name: read it here"
    );
    assert!(
        read("scripts/install-gate.sh").contains("export VIBE_INSTALL_IMAGE"),
        "scripts/install-gate.sh does not export VIBE_INSTALL_IMAGE, which blackbox/src/install.rs reads"
    );
}

/// The site's base path is read in one module, `site/base.mjs`, which the
/// build, the link check and the preview import, and the variable it reads is
/// the one `site/README.md` tells a person to set.
#[test]
fn the_sites_base_path_is_read_in_one_module_by_the_name_the_readme_gives() {
    const READ: &str = "process.env.BASE_PATH";
    assert!(
        read("site/base.mjs").contains(READ),
        "site/base.mjs no longer reads BASE_PATH by that name: read it here"
    );
    for (file, import) in [
        ("site/build.mjs", "from \"./base.mjs\""),
        ("site/scripts/check-links.mjs", "from \"../base.mjs\""),
        ("site/scripts/preview.mjs", "from \"../base.mjs\""),
    ] {
        let text = read(file);
        assert!(
            !text.contains(READ),
            "{file} reads BASE_PATH itself: use basePath() of site/base.mjs"
        );
        assert!(
            text.contains(import),
            "{file} does not import site/base.mjs"
        );
    }
    assert!(
        read("site/README.md").contains("BASE_PATH=/"),
        "site/README.md no longer says how to set BASE_PATH, which site/base.mjs reads"
    );
}

/// The lines of the shell function `name` in `path`: from `name() {` to the
/// first line that is `}` alone.
fn shell_function(path: &str, name: &str) -> String {
    let text = read(path);
    let start = format!("{name}() {{");
    let mut lines = text.lines().skip_while(|line| *line != start);
    let mut body = Vec::new();
    for line in lines.by_ref() {
        body.push(line);
        if line == "}" {
            return body.join("\n");
        }
    }
    panic!("{path}: no function {name} (a line {start:?} and, after it, a line \"}}\")")
}

/// `sha256_of` is written twice: in `scripts/release-files.sh` and in
/// `scripts/third-party-licenses.sh`, which cannot source `scripts/lib.sh`
/// because the Dockerfile copies it into the image's build stage alone
/// (`COPY scripts/third-party-licenses.sh`; `.dockerignore` lets in no other
/// script). The two are the same lines.
#[test]
fn the_release_scripts_take_a_files_sum_the_same_way() {
    let files = shell_function("scripts/release-files.sh", "sha256_of");
    let licences = shell_function("scripts/third-party-licenses.sh", "sha256_of");
    assert_eq!(
        files, licences,
        "sha256_of differs between scripts/release-files.sh and \
         scripts/third-party-licenses.sh: write the change in both"
    );
    assert!(
        read("Dockerfile").contains("COPY scripts/third-party-licenses.sh "),
        "the Dockerfile no longer copies scripts/third-party-licenses.sh alone: if the \
         script is now run in place, it can source sha256_of from scripts/lib.sh, and this \
         test goes"
    );
}

/// Whether `attrs` has `#[derive(..)]` naming `name` (by its last segment:
/// `Subcommand` and `clap::Subcommand` alike).
fn derives(attrs: &[syn::Attribute], name: &str) -> bool {
    attrs
        .iter()
        .filter(|attr| attr.path().is_ident("derive"))
        .any(|attr| {
            attr.parse_args_with(
                syn::punctuated::Punctuated::<syn::Path, syn::Token![,]>::parse_terminated,
            )
            .unwrap()
            .iter()
            .any(|path| path.segments.last().is_some_and(|s| s.ident == name))
        })
}

/// The last segment's name of a path type (`tool::AdminArgs` is
/// `AdminArgs`, `ChangeArgs<Contributors>` is `ChangeArgs`).
fn type_name(ty: &syn::Type) -> Option<String> {
    match ty {
        syn::Type::Path(path) => path.path.segments.last().map(|s| s.ident.to_string()),
        _ => None,
    }
}

/// The Subcommand enum a `#[command(subcommand)]` field holds: the field's
/// type, or what its `Option` holds (a command that also works with no more
/// words, as `vibe setup` and `vibe admin administrators` do, is an
/// `Option<..>` to clap's derive, which knows it by that same word).
fn subcommand_type(ty: &syn::Type) -> Option<String> {
    let syn::Type::Path(path) = ty else {
        return None;
    };
    let last = path.path.segments.last()?;
    if last.ident != "Option" {
        return Some(last.ident.to_string());
    }
    let syn::PathArguments::AngleBracketed(inside) = &last.arguments else {
        return None;
    };
    inside.args.iter().find_map(|argument| match argument {
        syn::GenericArgument::Type(held) => type_name(held),
        _ => None,
    })
}

/// A variant's name as clap writes a command by default: kebab case
/// (`ConnectOidc` is `connect-oidc`).
fn kebab(name: &str) -> String {
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_ascii_uppercase() && i > 0 {
            out.push('-');
        }
        out.push(c.to_ascii_lowercase());
    }
    out
}

/// Whether a clap attribute hides the command (`#[command(.., hide = true)]`).
fn hidden(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("command")
            && a.meta.require_list().is_ok_and(|list| {
                list.tokens
                    .to_string()
                    .replace(' ', "")
                    .contains("hide=true")
            })
    })
}

enum Declaration {
    Named(String, Option<String>),
    Flatten(String),
}

#[derive(Default)]
struct CommandInventory {
    enums: BTreeMap<String, Vec<Declaration>>,
    holders: BTreeMap<String, String>,
}

impl CommandInventory {
    fn add(&mut self, shown: &str, file: &syn::File) {
        for item in &file.items {
            match item {
                syn::Item::Enum(item) if derives(&item.attrs, "Subcommand") => {
                    let named_by_hand = |attrs: &[syn::Attribute]| {
                        attrs
                            .iter()
                            .any(|a| a.path().is_ident("command") || a.path().is_ident("clap"))
                    };
                    assert!(
                        !named_by_hand(&item.attrs),
                        "{shown}: the enum {} sets clap's attributes; teach declared_commands \
                         what they do to the commands' names",
                        item.ident
                    );
                    let mut variants = Vec::new();
                    for variant in &item.variants {
                        let mut attributes = variant
                            .attrs
                            .iter()
                            .filter(|a| a.path().is_ident("command") || a.path().is_ident("clap"));
                        if let Some(attr) = attributes.next()
                            && attr.path().is_ident("command")
                            && attr
                                .parse_args::<syn::Ident>()
                                .is_ok_and(|word| word == "flatten")
                        {
                            assert!(
                                attributes.next().is_none(),
                                "{shown}: unexpected attributes on flattened {}",
                                variant.ident
                            );
                            let syn::Fields::Unnamed(fields) = &variant.fields else {
                                panic!("{shown}: expected a flattened tuple variant");
                            };
                            assert_eq!(fields.unnamed.len(), 1, "flatten needs one Subcommand");
                            let inner = type_name(&fields.unnamed.first().unwrap().ty)
                                .expect("flatten needs a named Subcommand");
                            variants.push(Declaration::Flatten(inner));
                            continue;
                        }
                        // A hidden command is no person's (the engine
                        // process's `--vibe-engine`): it is on no page.
                        if hidden(&variant.attrs) {
                            continue;
                        }
                        assert!(
                            !named_by_hand(&variant.attrs),
                            "{shown}: {}::{} sets clap's attributes; teach declared_commands \
                             what they do to the command's name",
                            item.ident,
                            variant.ident
                        );
                        let argument = match &variant.fields {
                            syn::Fields::Unnamed(fields) => {
                                fields.unnamed.first().and_then(|f| type_name(&f.ty))
                            }
                            _ => None,
                        };
                        variants.push(Declaration::Named(
                            kebab(&variant.ident.to_string()),
                            argument,
                        ));
                    }
                    let before = self.enums.insert(item.ident.to_string(), variants);
                    assert!(
                        before.is_none(),
                        "{shown}: a second Subcommand enum named {}",
                        item.ident
                    );
                }
                syn::Item::Struct(item) if derives(&item.attrs, "Args") => {
                    for field in &item.fields {
                        let holds = field.attrs.iter().any(|a| {
                            a.path().is_ident("command")
                                && a.parse_args_with(
                                    syn::punctuated::Punctuated::<syn::Meta, syn::Token![,]>::parse_terminated,
                                )
                                .is_ok_and(|metas| {
                                    metas.iter().any(|m| m.path().is_ident("subcommand"))
                                })
                        });
                        if holds {
                            let inner = subcommand_type(&field.ty).unwrap();
                            let before = self.holders.insert(item.ident.to_string(), inner);
                            assert!(
                                before.is_none(),
                                "{shown}: a second Args struct named {} holds a subcommand",
                                item.ident
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }

    // A flattened enum contributes its commands at the current prefix. A
    // named variant with a subcommand field also contributes its own word.
    fn walk(&self, name: &str, prefix: &str, into: &mut BTreeSet<String>, depth: usize) {
        let variants = self
            .enums
            .get(name)
            .unwrap_or_else(|| panic!("no Subcommand enum named {name} in crates/vibe/src"));
        assert!(depth < self.enums.len(), "cycle in Subcommand {name}");
        for variant in variants {
            match variant {
                Declaration::Flatten(inner) => self.walk(inner, prefix, into, depth + 1),
                Declaration::Named(command, argument) => {
                    let line = if prefix.is_empty() {
                        command.clone()
                    } else {
                        format!("{prefix} {command}")
                    };
                    assert!(into.insert(line.clone()), "duplicate command `vibe {line}`");
                    if let Some(inner) = argument.as_ref().and_then(|a| self.holders.get(a)) {
                        self.walk(inner, &line, into, depth + 1);
                    }
                }
            }
        }
    }

    fn declared_commands(&self) -> BTreeSet<String> {
        let mut commands = BTreeSet::new();
        self.walk("Command", "", &mut commands, 0);
        commands
    }
}

/// The tool's commands as its clap derive declares them, read from
/// `crates/vibe/src` with `syn`, each written as on the command line
/// (`admin resource register`), the commands that only hold others
/// (`admin`, `admin resource`) included. The top is the enum `Command`
/// (`main.rs`). An argument struct's `#[command(subcommand)]` adds a level.
/// A single `#[command(flatten)]` on a tuple variant includes the nested
/// Subcommand enum at the same level. Commands keep clap's default kebab
/// case. Skip hidden commands and reject unrecognized naming attributes.
fn command_inventory() -> CommandInventory {
    let mut files = Vec::new();
    support::rust_files(&root().join("crates/vibe/src"), &mut files);
    let mut inventory = CommandInventory::default();
    for path in &files {
        let shown = path.strip_prefix(root()).unwrap().display().to_string();
        let file = syn::parse_file(&fs::read_to_string(path).unwrap())
            .unwrap_or_else(|e| panic!("{shown}: {e}"));
        inventory.add(&shown, &file);
    }
    inventory
}

#[test]
fn a_flattened_group_keeps_the_prefix_without_adding_a_command() {
    let mut inventory = CommandInventory::default();
    inventory.add(
        "sample",
        &syn::parse_quote! {
            #[derive(Subcommand)]
            enum Command {
                Serve,
                #[command(hide = true)]
                Engine,
                #[command(flatten)]
                Tool(tool::ToolCommand),
            }
            #[derive(clap::Subcommand)]
            enum ToolCommand { SignIn, Admin(AdminArgs) }
            #[derive(Args)]
            struct AdminArgs {
                #[command(subcommand)]
                command: Option<AdminCommand>,
            }
            #[derive(Subcommand)]
            enum AdminCommand { #[command(flatten)] More(OtherCommands) }
            #[derive(Subcommand)]
            enum OtherCommands { ConnectOidc }
        },
    );
    assert_eq!(
        inventory
            .declared_commands()
            .into_iter()
            .collect::<Vec<_>>(),
        ["admin", "admin connect-oidc", "serve", "sign-in"]
    );
}

#[test]
#[should_panic(expected = "sets clap's attributes")]
fn flatten_does_not_silently_accept_a_rename() {
    CommandInventory::default().add(
        "sample",
        &syn::parse_quote! {
            #[derive(Subcommand)]
            enum Command {
                #[command(flatten, name = "alias")]
                Tool(ToolCommand),
            }
        },
    );
}

#[test]
#[should_panic(expected = "no Subcommand enum named ToolArgs")]
fn flatten_requires_a_subcommand_enum() {
    let mut inventory = CommandInventory::default();
    inventory.add(
        "sample",
        &syn::parse_quote! {
            #[derive(Subcommand)]
            enum Command { #[command(flatten)] Tool(ToolArgs) }
            #[derive(Args)]
            struct ToolArgs {}
        },
    );
    inventory.declared_commands();
}

#[test]
#[should_panic(expected = "duplicate command `vibe show`")]
fn a_flattened_command_cannot_also_be_declared_in_its_parent() {
    let mut inventory = CommandInventory::default();
    inventory.add(
        "sample",
        &syn::parse_quote! {
            #[derive(Subcommand)]
            enum Command { Show, #[command(flatten)] Tool(ToolCommand) }
            #[derive(Subcommand)]
            enum ToolCommand { Show }
        },
    );
    inventory.declared_commands();
}

#[test]
fn the_program_delegates_the_tool_commands_to_clap_without_redeclaring_them() {
    let inventory = command_inventory();
    let mut program = Vec::new();
    let mut delegated = BTreeSet::new();
    for variant in &inventory.enums["Command"] {
        match variant {
            Declaration::Named(name, _) => program.push(name.as_str()),
            Declaration::Flatten(inner) => inventory.walk(inner, "", &mut delegated, 1),
        }
    }
    assert_eq!(program, ["serve", "setup", "mcp"]);
    for command in ["admin", "contributors", "local", "go-back"] {
        assert!(
            delegated.contains(command),
            "the tool must declare {command}"
        );
    }
}

/// The commands `site/scripts/capture-commands.sh` captures the help of,
/// in its order: each `cmd <words>` and each word of a `for c in <words>;
/// do cmd <prefix> "$c"; done`.
fn captured_commands() -> Vec<String> {
    const SCRIPT: &str = "site/scripts/capture-commands.sh";
    let mut captured = Vec::new();
    for line in read(SCRIPT).lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("for c in ") {
            let (words, body) = rest
                .split_once("; do ")
                .unwrap_or_else(|| panic!("{SCRIPT}: a `for` this test cannot read: {line}"));
            let prefix = body
                .strip_suffix("; done")
                .and_then(|b| b.strip_prefix("cmd"))
                .and_then(|b| b.trim_end().strip_suffix("\"$c\""))
                .unwrap_or_else(|| panic!("{SCRIPT}: a `for` this test cannot read: {line}"))
                .split_whitespace()
                .collect::<Vec<_>>();
            for word in words.split_whitespace() {
                let mut command = prefix.clone();
                command.push(word);
                captured.push(command.join(" "));
            }
        } else {
            for statement in line.split(';') {
                if let Some(words) = statement.trim().strip_prefix("cmd ") {
                    captured.push(words.split_whitespace().collect::<Vec<_>>().join(" "));
                }
            }
        }
    }
    captured
}

/// The page of the tool's commands (`site/content/commands.md`) is written
/// by `site/scripts/capture-commands.sh` from a list of commands typed in
/// it. This compares that list, as a set, with the commands the tool's clap
/// derive declares (`declared_commands`): a command added to the tool and
/// not to the script, or one the script names that the tool no longer has,
/// fails here, naming it. It does not compare the page's text with the
/// help: the page is captured from a built program when the script is run.
#[test]
fn the_commands_page_captures_every_command_the_tool_has() {
    let captured = captured_commands();
    let mut once = BTreeSet::new();
    for command in &captured {
        assert!(
            once.insert(command.clone()),
            "site/scripts/capture-commands.sh captures `vibe {command}` twice"
        );
    }
    let declared = command_inventory().declared_commands();
    assert!(
        declared.len() > 20 && declared.contains("admin resource register"),
        "declared_commands read only {declared:?}"
    );
    let missing: Vec<&String> = declared.difference(&once).collect();
    let extra: Vec<&String> = once.difference(&declared).collect();
    assert!(
        missing.is_empty() && extra.is_empty(),
        "site/scripts/capture-commands.sh and the tool's commands differ: the tool has \
         {missing:?} that the script does not capture, and the script captures {extra:?} that \
         the tool does not have. Change the script's list and run it again \
         (site/scripts/capture-commands.sh <a built vibe>)"
    );
}

#[test]
fn the_projects_the_rig_writes_have_the_templates_lib_and_types() {
    // Red now: the template's `lib` still names `DOM` and `DOM.Iterable`,
    // and it has no `types` (CONTRACT.md, "A project is type-checked against
    // what the platform serves: The declarations"); the rig's projects
    // (`blackbox::sdk::TSCONFIG`) already have `["ES2022"]` and the SDK's
    // declarations.
    let template: serde_json::Value =
        serde_json::from_str(&read("crates/vibe/template/tsconfig.json"))
            .unwrap_or_else(|e| panic!("crates/vibe/template/tsconfig.json is not JSON: {e}"));
    let rig: serde_json::Value = serde_json::from_str(blackbox::sdk::TSCONFIG)
        .unwrap_or_else(|e| panic!("blackbox::sdk::TSCONFIG is not JSON: {e}"));
    for option in ["lib", "types"] {
        assert_eq!(
            template["compilerOptions"][option], rig["compilerOptions"][option],
            "`compilerOptions.{option}` of crates/vibe/template/tsconfig.json (left) and of the \
             projects the rig writes (blackbox/src/sdk.rs, TSCONFIG, right) differ: the projects \
             the tests write stand for a new one. Change both."
        );
    }
}

#[test]
fn the_declarations_of_the_globals_are_what_the_tooling_makes_again() {
    let made = blackbox::sdk::node(&["sdk/tooling/main.js", "globals", "--declarations"]);
    assert_eq!(
        made.code,
        Some(0),
        "`node sdk/tooling/main.js globals --declarations` did not end with 0\n{}\n{}",
        made.stdout,
        made.stderr
    );
    let checked_in = read("sdk/globals.d.ts");
    assert!(
        made.stdout == checked_in,
        "sdk/globals.d.ts is not what `node sdk/tooling/main.js globals --declarations` makes \
         again ({} bytes made, {} checked in): a change of TypeScript's version or of the list \
         of names served shows here. Make the file again and check it in.",
        made.stdout.len(),
        checked_in.len()
    );
}

#[test]
fn the_release_notes_of_what_is_on_the_way_are_named_where_a_release_is_made() {
    // Red now: docs/releasing.md does not name docs/releases/next.md
    // (CONTRACT.md, "A project is type-checked against what the platform
    // serves": "a release's notes begin from that file and leave it empty").
    let releasing = read("docs/releasing.md");
    assert!(
        releasing.contains("docs/releases/next.md"),
        "docs/releasing.md does not name docs/releases/next.md, the notes a release begins from"
    );
    assert!(
        root().join("docs/releases/next.md").is_file(),
        "docs/releases/next.md is not there"
    );
}

#[test]
fn the_sdk_package_ships_the_declarations_of_the_globals_and_the_names_kept_out() {
    // Passes or red as the package stands (CONTRACT.md, "The SDK": the
    // package has `globals.d.ts` and `globals-kept-out.json`). The list of
    // members omitted (`sdk/tooling/globals-members-omitted.json`) is the
    // tooling's and is not asked of the package.
    let package: serde_json::Value = serde_json::from_str(&read("sdk/package.json"))
        .unwrap_or_else(|e| panic!("sdk/package.json is not JSON: {e}"));
    let files: Vec<&str> = package["files"]
        .as_array()
        .unwrap_or_else(|| panic!("sdk/package.json has no `files` array"))
        .iter()
        .filter_map(serde_json::Value::as_str)
        .collect();
    for file in ["globals.d.ts", "globals-kept-out.json"] {
        assert!(
            files.contains(&file),
            "sdk/package.json's `files` does not hold {file}: {files:?}"
        );
    }
}
