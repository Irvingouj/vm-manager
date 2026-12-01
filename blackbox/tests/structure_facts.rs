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
//!   `vibe new` writes, so they are held to it.
//! - The exact versions of the tools the npm workspace pins, one each
//!   wherever a `package.json` pins one exactly.
//! - The image a release publishes.
//!
//! Files only: nothing is built or started.
#![expect(
    clippy::string_slice,
    reason = "source text is sliced at positions found in that same text"
)]

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

mod support;
use support::{read, root};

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
    let differing: Vec<_> = copies
        .iter()
        .filter(|path| fs::read_to_string(path).unwrap() != given)
        .collect();
    assert!(
        differing.is_empty(),
        "these fixture projects' tsconfig.json is not the one `vibe new` writes \
         (crates/vibe/template/tsconfig.json): {differing:?}. A fixture stands for a real \
         project: when the template's file changes, copy it to each."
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

/// The number written right after `mark` in `text` (spaces skipped), or a
/// failing test that says what it looked for and where.
fn number_after(path: &str, text: &str, mark: &str) -> u64 {
    let at = text
        .find(mark)
        .unwrap_or_else(|| panic!("{path}: no {mark:?}: the fact this test holds has moved"));
    let digits: String = text[at + mark.len()..]
        .trim_start()
        .chars()
        .take_while(char::is_ascii_digit)
        .collect();
    digits
        .parse()
        .unwrap_or_else(|_| panic!("{path}: no number after {mark:?}"))
}

#[test]
fn the_sdk_and_the_host_bound_a_history_and_a_page_by_the_same_numbers() {
    // The host decides every bound (an SDK call is checked before anything
    // is sent only so that its error is clear), so each number the SDK
    // states is the host's. Three pairs: what the most changes one `history`
    // answers, how many when `limit` is not given, and the same for a
    // Storage list's page.
    let history_sdk = "sdk/src/history.ts";
    let history_host = "crates/vibe/src/gateway/args.rs";
    let page_host = "crates/vibe/src/storage/mod.rs";
    let types_sdk = "sdk/src/types.ts";
    let sdk = read(history_sdk);
    let host = read(history_host);
    let page = read(page_host);
    let types = read(types_sdk);
    assert_eq!(
        number_after(history_sdk, &sdk, "const MAX_LIMIT ="),
        number_after(history_host, &host, "const HISTORY_LIMIT: i64 ="),
        "the most changes one history answers: {history_sdk} and {history_host} differ"
    );
    assert_eq!(
        number_after(history_sdk, &sdk, "const DEFAULT_LIMIT ="),
        number_after(history_host, &host, "const HISTORY_DEFAULT_LIMIT: i64 ="),
        "the changes a history answers when `limit` is not given: {history_sdk} and {history_host} differ"
    );
    // The same numbers are written in the types, for the Coding agent.
    assert_eq!(
        number_after(
            types_sdk,
            &types,
            "How many changes at most: an integer from 1 to"
        ),
        number_after(history_host, &host, "const HISTORY_LIMIT: i64 =")
    );
    assert_eq!(
        number_after(
            types_sdk,
            &types,
            "The most files and folders a page holds: 1 to"
        ),
        number_after(page_host, &page, "pub const PAGE: usize =")
    );
    let default_of = |after: &str| {
        // "...; 100 when left out" / "...; 100 without it"
        let at = types
            .find(after)
            .unwrap_or_else(|| panic!("{types_sdk}: no {after:?}"));
        number_after(types_sdk, &types[at..], "; ")
    };
    assert_eq!(
        default_of("How many changes at most:"),
        number_after(history_host, &host, "const HISTORY_DEFAULT_LIMIT: i64 =")
    );
    assert_eq!(
        default_of("The most files and folders a page holds:"),
        number_after(page_host, &page, "pub const DEFAULT_PAGE: usize =")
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
    // And every variant has its arm, as before this was an enum: named in
    // the dispatch (`gateway/mod.rs`) or in `storage::Op::of_call`. The
    // dispatch's match has no catch-all over `HostCall`, so the compiler
    // holds it too; this holds it when the arm is only a name.
    let dispatch = format!(
        "{}{}",
        support::code_of(&read("crates/vibe/src/gateway/mod.rs")),
        support::code_of(&read("crates/vibe/src/gateway/storage.rs"))
    );
    for line in block.lines() {
        if let Some((variant, _)) = line.trim().split_once(" => ") {
            assert!(
                dispatch.contains(&format!("HostCall::{variant}")),
                "HostCall::{variant} has no arm in gateway/mod.rs or gateway/storage.rs"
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

#[test]
fn the_sdk_types_say_the_hosts_storage_bounds() {
    // The types tell a Coding agent two bounds of Storage in words: the
    // chunks a body is fed in, and the longest content type. The host's
    // constants decide.
    let types = read("sdk/src/types.ts");
    let storage = read("crates/vibe/src/storage/mod.rs");
    // `pub const CHUNK: usize = 64 * 1024;`: the first number is the KiB.
    let chunk = number_after("storage/mod.rs", &storage, "pub const CHUNK: usize =");
    assert!(
        read("crates/vibe/src/storage/mod.rs").contains("pub const CHUNK: usize = 64 * 1024;"),
        "storage/mod.rs: CHUNK is no longer written `64 * 1024`: read it here"
    );
    assert_eq!(
        number_after("sdk/src/types.ts", &types, "in chunks of at most"),
        chunk,
        "the chunk a file's body is fed in (KiB): sdk/src/types.ts and storage/mod.rs differ"
    );
    assert_eq!(
        number_after("sdk/src/types.ts", &types, "/** 1 to"),
        number_after(
            "storage/mod.rs",
            &storage,
            "pub const CONTENT_TYPE_BYTES: usize ="
        ),
        "the longest content type: sdk/src/types.ts and storage/mod.rs differ"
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
