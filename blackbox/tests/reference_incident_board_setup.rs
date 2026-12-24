//! The committed reference Application and the real commands that make it
//! (`blackbox/CONTRACT.md`, "The reference Application: incident-board"):
//! the repository holds only the reference-owned overlay — the Application
//! sources, local test rows, pulled Resource output, generated migration,
//! `vibe.dev.json` and README — while a materialized project adds that
//! overlay to the real `vibe new incident-board` template and SDK, and the
//! project passes `vibe check`.

use std::fs;
use std::path::Path;

use blackbox::deploy::BUILDERS;
use blackbox::generate::{Generated, generate, journal_tags, number_of};
use blackbox::people::dana;
use blackbox::project::{
    PACKAGES, Report, Tree, check, new_project_in_repository, sdk_version, tarball_path,
    template_files,
};
use blackbox::reference;
use blackbox::scenario::Scenario;
use blackbox::tool::{Machine, signed_in_as};
use serde_json::{Value, json};

fn read(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()))
}

fn sorted(mut files: Vec<String>) -> Vec<String> {
    files.sort();
    files
}

#[test]
fn the_reference_fixture_holds_only_its_overlay_and_materializes_onto_the_real_template() {
    let fixture = reference::require_fixture();
    let owned = reference::reference_owned_files();
    for relative in &owned {
        let path = fixture.join(relative);
        assert!(
            path.is_file(),
            "expected the committed reference Application to hold the reference-owned {relative} at {}",
            path.display()
        );
    }
    assert_eq!(
        sorted(Tree::of(&fixture).files()),
        owned,
        "expected the committed reference fixture to hold only the allowlisted reference-owned files"
    );
    for directory in [".vibe", "node_modules", ".git"] {
        assert!(
            !fixture.join(directory).exists(),
            "expected the committed reference fixture not to hold {directory}"
        );
    }
    let template = template_files();
    for relative in &template {
        if !owned.contains(relative) {
            assert!(
                !fixture.join(relative).exists(),
                "expected the committed reference fixture not to commit the template-owned or SDK file {relative}"
            );
        }
    }
    for relative in [reference::SHARED_ROWS, reference::OWN_ROWS] {
        let text = reference::read_fixture(relative);
        assert!(
            text.to_lowercase().contains("insert into"),
            "expected the local test rows {relative} to hold INSERT statements for the local run:\n{text}"
        );
    }

    let manifest = reference::manifest(&fixture);
    reference::assert_reference_manifest(&manifest, "the committed reference Manifest");
    reference::assert_outsider_without_grant(&fixture);
    let _granted = reference::granted_user(&fixture);

    // A fresh real template, and a materialized project that adds only the
    // reference-owned overlay to it.
    let machine = Machine::new();
    let fresh = new_project_in_repository(&machine, reference::APPLICATION);
    let materialized = reference::materialize(&machine);
    let mut expected_files: Vec<String> = template.clone();
    for file in &owned {
        if !expected_files.contains(file) {
            expected_files.push(file.clone());
        }
    }
    assert_eq!(
        sorted(Tree::of(&materialized.dir).files()),
        sorted(expected_files),
        "expected the materialized reference project to be the real template plus the reference-owned overlay"
    );
    for relative in &template {
        let materialized_file = materialized.path(relative);
        assert!(
            materialized_file.is_file(),
            "expected the materialized reference project to hold the template file {relative}"
        );
        assert!(
            fresh.path(relative).is_file(),
            "expected the fresh real template project to hold {relative}"
        );
        if owned.contains(relative) {
            assert_eq!(
                read(&materialized_file),
                read(&fixture.join(relative)),
                "expected {relative} of the materialized project to be the reference-owned overlay file"
            );
        } else {
            assert_eq!(
                read(&materialized_file),
                read(&fresh.path(relative)),
                "expected {relative} of the materialized project to be the real `vibe new incident-board` output"
            );
        }
    }
    for relative in &owned {
        assert_eq!(
            read(&materialized.path(relative)),
            read(&fixture.join(relative)),
            "expected the materialized project to hold the reference-owned {relative} as the fixture does"
        );
    }

    // The SDK's tarball is the real template's, from the current program, and
    // the fixture commits no copy of it.
    let version = sdk_version();
    let tarball = tarball_path(&version);
    assert_eq!(
        read(&materialized.path(&tarball)),
        read(&fresh.path(&tarball)),
        "expected {tarball} of the materialized project to be the SDK tarball this program carries"
    );
    let packages: Vec<String> = sorted(
        fs::read_dir(materialized.path(PACKAGES))
            .unwrap_or_else(|e| panic!("cannot read {PACKAGES} of the materialized project: {e}"))
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect(),
    );
    assert_eq!(
        packages,
        [format!("vm-sdk-{version}.tgz")],
        "expected only the current SDK tarball in the materialized project's {PACKAGES}"
    );
    assert!(
        !fixture.join(PACKAGES).exists(),
        "expected the committed reference fixture not to hold {PACKAGES}"
    );
    let package = fs::read_to_string(materialized.path("package.json"))
        .unwrap_or_else(|e| panic!("cannot read package.json of the materialized project: {e}"));
    assert!(
        package.contains(&format!(
            "\"@vm/sdk\": \"file:.vibe/packages/vm-sdk-{version}.tgz\""
        )),
        "expected package.json to name the current SDK tarball:\n{package}"
    );

    // One generated own migration, with its snapshot and journal.
    let tags = journal_tags(&fixture);
    assert_eq!(
        tags.len(),
        1,
        "expected the reference Application to have one generated own migration, got {tags:?}"
    );
    let tag = &tags[0];
    let number = number_of(tag).unwrap_or_else(|| panic!("expected a migration tag, got {tag:?}"));
    for relative in [
        format!("migrations/{tag}.sql"),
        format!("migrations/meta/{number}_snapshot.json"),
        "migrations/meta/_journal.json".to_owned(),
    ] {
        let path = fixture.join(&relative);
        assert!(
            path.is_file(),
            "expected the generated migration file {relative} at {}",
            path.display()
        );
    }
    let snapshot = serde_json::from_str::<Value>(
        &fs::read_to_string(fixture.join(format!("migrations/meta/{number}_snapshot.json")))
            .unwrap(),
    )
    .expect("the migration snapshot is JSON");
    assert!(
        snapshot["tables"].is_object(),
        "expected a drizzle-kit snapshot with tables, got {snapshot}"
    );
}

#[test]
fn pulling_devops_generating_the_own_migration_and_checking_match_the_real_commands() {
    let fixture = reference::require_fixture();
    let scenario = Scenario::start();
    scenario.register_writable(reference::RESOURCE);
    scenario.grant(reference::RESOURCE, BUILDERS, "read");
    let machine = signed_in_as(&scenario.vm, &dana().in_groups(&[BUILDERS]));

    let fresh = new_project_in_repository(&machine, reference::APPLICATION);
    fs::copy(
        fixture.join(reference::MANIFEST_TS),
        fresh.path(reference::MANIFEST_TS),
    )
    .unwrap_or_else(|e| panic!("cannot copy the reference Manifest: {e}"));

    let pull_args = [
        "pull",
        reference::RESOURCE,
        "--project",
        fresh.dir.to_str().unwrap(),
        "--json",
    ];
    let pulled = machine.run(&pull_args);
    let printed = pulled.ok_json();
    assert_eq!(
        printed["resource"],
        json!(reference::RESOURCE),
        "{}",
        pulled.describe()
    );
    assert_eq!(
        printed["your_access"],
        json!("read"),
        "expected the Builder's read Grant copied by the pull\n{}",
        pulled.describe()
    );
    assert!(
        printed["fingerprint"]
            .as_str()
            .is_some_and(|f| f.starts_with("sha256:") && f.len() == 7 + 64),
        "expected a sha256 fingerprint\n{}",
        pulled.describe()
    );
    let files = printed["files"]
        .as_array()
        .unwrap_or_else(|| panic!("expected `files` an array\n{}", pulled.describe()));
    assert_eq!(files.len(), 3, "{}", pulled.describe());
    assert!(
        files.iter().all(|file| file["changed"] == json!(true)),
        "expected the first pull to write all three generated files\n{}",
        pulled.describe()
    );
    assert_eq!(
        printed["test_users"]["file"],
        json!(reference::DEV_JSON),
        "{}",
        pulled.describe()
    );
    assert_eq!(
        printed["test_users"]["changed"],
        json!(true),
        "{}",
        pulled.describe()
    );
    assert_eq!(
        printed["test_users"]["grant"],
        json!({ "group": "builder", "resource": reference::RESOURCE, "access": "read" }),
        "{}",
        pulled.describe()
    );

    for relative in [
        reference::PULLED_SCHEMA,
        reference::PULLED_INDEX,
        reference::PULLED_STANDIN,
    ] {
        assert_eq!(
            read(&fixture.join(relative)),
            read(&fresh.path(relative)),
            "expected {relative} of the reference Application to be what `vibe pull {resource}` writes",
            resource = reference::RESOURCE
        );
    }
    assert_eq!(
        read(&fixture.join(reference::DEV_JSON)),
        read(&fresh.path(reference::DEV_JSON)),
        "expected vibe.dev.json of the reference Application to be what `vibe new` and `vibe pull {}` write",
        reference::RESOURCE
    );

    // Pulling twice changes nothing.
    let again = machine.run(&pull_args);
    let second = again.ok_json();
    assert!(
        second["files"]
            .as_array()
            .is_some_and(|files| files.iter().all(|file| file["changed"] == json!(false))),
        "expected a second pull to change no file\n{}",
        again.describe()
    );
    assert_eq!(
        second["test_users"]["changed"],
        json!(false),
        "expected a second pull to leave vibe.dev.json unchanged\n{}",
        again.describe()
    );

    // The own migration is the real output of `vibe generate` for the
    // reference schema.
    fs::copy(
        fixture.join(reference::SCHEMA_TS),
        fresh.path(reference::SCHEMA_TS),
    )
    .unwrap_or_else(|e| panic!("cannot copy the reference schema: {e}"));
    let tags = journal_tags(&fixture);
    let tag = tags
        .first()
        .unwrap_or_else(|| panic!("expected a generated migration in the reference Application"));
    let (_, suffix) = tag
        .split_once('_')
        .unwrap_or_else(|| panic!("expected a migration tag <number>_<name>, got {tag:?}"));
    let made = Generated::made(
        &generate(&machine, &fresh.dir, &["--name", suffix]),
        &fresh.dir,
    );
    assert_eq!(made.name, *tag);
    let fixture_sql = read(&fixture.join(format!("migrations/{tag}.sql")));
    let fresh_sql = read(&fresh.path(&made.file));
    assert_eq!(
        fixture_sql, fresh_sql,
        "expected migrations/{tag}.sql of the reference Application to be what `vibe generate --name {suffix}` writes"
    );
    let number = number_of(tag).unwrap_or_else(|| panic!("expected a migration tag, got {tag:?}"));
    let snapshot_name = format!("migrations/meta/{number}_snapshot.json");
    let expected_snapshot = normalized_snapshot(&fixture.join(&snapshot_name));
    let generated_snapshot = normalized_snapshot(&fresh.path(&snapshot_name));
    assert_eq!(
        generated_snapshot, expected_snapshot,
        "expected {snapshot_name} of the reference Application to be the real drizzle-kit snapshot"
    );
    assert_eq!(
        normalized_journal(&fixture.join("migrations/meta/_journal.json")),
        normalized_journal(&fresh.path("migrations/meta/_journal.json")),
        "expected the reference journal to be the real drizzle-kit journal"
    );
    Generated::nothing(&generate(&machine, &fresh.dir, &[]));

    // The materialized project is in step with its schema and passes the
    // check, which writes nothing in it.
    let materialized = reference::materialize(&machine);
    Generated::nothing(&generate(&machine, &materialized.dir, &[]));
    let before = Tree::of(&materialized.dir);
    let checked = check(&machine, &materialized.dir);
    Report::clean(&checked);
    assert_eq!(
        before.differences(&Tree::of(&materialized.dir)),
        Vec::<String>::new(),
        "expected `vibe check` to write nothing in the materialized reference Application"
    );
}

fn normalized_snapshot(path: &Path) -> Value {
    let text =
        fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let mut value: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("{} is not JSON: {e}", path.display()));
    if let Some(object) = value.as_object_mut() {
        // drizzle-kit makes a fresh random id and previous id for each run.
        object.remove("id");
        object.remove("prevId");
    }
    value
}

fn normalized_journal(path: &Path) -> Value {
    let text =
        fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let mut value: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("{} is not JSON: {e}", path.display()));
    if let Some(entries) = value["entries"].as_array_mut() {
        for entry in entries {
            if let Some(object) = entry.as_object_mut() {
                // drizzle-kit records the time of generation.
                object.remove("when");
            }
        }
    }
    value
}
