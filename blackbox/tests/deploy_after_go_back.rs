//! Deploying after going back (CONTRACT.md, "Versions, going back, and
//! logs: Deploying after going back"): `vibe deploy` compares the project
//! with the Application's latest Version, not the serving one, since its
//! migrations are the ones applied.
//!
//! Each project has an own table `notes` made by its first migration and
//! two rows put in by a second, hand-written one, as in the tests of
//! migrations at deploy.

use std::fs;

use blackbox::api::marked_bundle;
use blackbox::assert_api_error;
use blackbox::deploy::{
    BUILDERS, Deployed, NOTES_WITH_TITLE_AND_TAGS_SCHEMA_TS, commit_all, deploy, generated, git_ok,
    hand_written, notes_project, own, signed_in, versions_of,
};
use blackbox::generate::{journal, journal_migrations};
use blackbox::own_database::version_body_with_migrations;
use blackbox::people::dana;
use blackbox::project::NOTES_SCHEMA_TS;
use blackbox::records::event;
use blackbox::tool::Machine;
use blackbox::vm::vm;
use serde_json::{Value, json};

/// `vibe go-back <name> --json`, which must end with `0`.
fn go_back(machine: &Machine, name: &str) -> Value {
    machine.run(&["go-back", name, "--json"]).ok_json()
}

#[test]
fn after_going_back_a_deploy_applies_only_what_it_adds_to_the_latest_version() {
    let vm = vm();
    let machine = signed_in(&vm);
    let project = notes_project(&machine, "back-then-deploy", "back-board");
    Deployed::of(&deploy(&machine, &project.dir, &["--allow-source-upload"]));
    let tags = generated(&machine, &project, NOTES_WITH_TITLE_AND_TAGS_SCHEMA_TS, &[]);
    commit_all(&project.dir, "tags");
    Deployed::of(&deploy(&machine, &project.dir, &["--allow-source-upload"]));
    let gone = go_back(&machine, "back-board");
    assert_eq!(gone["serving_version"], 1, "{gone}");
    assert_eq!(gone["migrations_not_undone"], json!([tags.name]), "{gone}");

    let more = hand_written(
        &machine,
        &project,
        "more_notes",
        "INSERT INTO \"notes\" (\"body\") VALUES ('third');\n",
    );
    commit_all(&project.dir, "a third note");
    let deployed = Deployed::of(&deploy(&machine, &project.dir, &["--allow-source-upload"]));
    assert_eq!(
        deployed.version, 3,
        "expected the next Version numbered after the latest"
    );
    assert_eq!(
        deployed.migrations_applied,
        [more],
        "expected only what the new Version adds to the latest Version's migrations"
    );
    let db = own(&vm, "back-board");
    assert!(db.has_table("tags"));
    assert_eq!(
        db.column("SELECT body FROM notes ORDER BY id"),
        ["first", "second", "third"],
        "expected the rows of the seed once and the new one"
    );
    // No deploy read the list of Versions, only the one Version: every
    // request to the API has a `request` record with its method and path.
    let lists: Vec<Value> = vm
        .records()
        .into_iter()
        .filter(|r| {
            event(r) == "request"
                && r["method"] == "GET"
                && r["path"] == "/v1/applications/back-board/versions"
        })
        .collect();
    assert_eq!(
        lists,
        Vec::<Value>::new(),
        "expected no deploy to read the list of Versions"
    );
    assert!(
        vm.records().iter().any(|r| event(r) == "request"
            && r["method"] == "GET"
            && r["path"]
                .as_str()
                .is_some_and(|p| p.starts_with("/v1/applications/back-board/versions/"))),
        "expected a deploy to read the latest Version by itself (GET .../versions/<number>)"
    );
    assert_eq!(versions_of(&vm, "back-board"), (3, json!(3)));
}

#[test]
fn after_going_back_a_destroying_migration_the_latest_version_has_is_not_asked_about_again() {
    let vm = vm();
    let machine = signed_in(&vm);
    let project = notes_project(&machine, "back-no-question", "dropped-board");
    Deployed::of(&deploy(&machine, &project.dir, &["--allow-source-upload"]));
    let dropping = generated(&machine, &project, NOTES_SCHEMA_TS, &["--allow-data-loss"]);
    commit_all(&project.dir, "drop title");
    Deployed::of(&deploy(
        &machine,
        &project.dir,
        &["--allow-data-loss", "--allow-source-upload"],
    ));
    let gone = go_back(&machine, "dropped-board");
    assert_eq!(
        gone["migrations_not_undone"],
        json!([dropping.name]),
        "{gone}"
    );

    project.write("README.md", "A change of no migration.\n");
    commit_all(&project.dir, "readme");
    let deployed = Deployed::of(&deploy(&machine, &project.dir, &["--allow-source-upload"]));
    assert_eq!(deployed.version, 3);
    assert_eq!(
        deployed.migrations_applied,
        Vec::<String>::new(),
        "expected nothing applied: the latest Version has every migration"
    );
}

#[test]
fn after_going_back_migrations_diverged_is_told_against_the_latest_version() {
    let vm = vm();
    let machine = signed_in(&vm);
    let project = notes_project(&machine, "back-diverged", "diverged-board");
    Deployed::of(&deploy(&machine, &project.dir, &["--allow-source-upload"]));
    let first_commit = git_ok(&project.dir, &["rev-parse", "HEAD"])
        .trim()
        .to_owned();
    let tags = generated(&machine, &project, NOTES_WITH_TITLE_AND_TAGS_SCHEMA_TS, &[]);
    commit_all(&project.dir, "tags");
    Deployed::of(&deploy(&machine, &project.dir, &["--allow-source-upload"]));
    go_back(&machine, "diverged-board");

    // Give the same list to the tool and the API. Only the direct API
    // request should reach the installation.
    let api = vm.api_as(&dana().in_groups(&[BUILDERS]));
    let diverged = || {
        let message = deploy(&machine, &project.dir, &[]).json_error(1, "migrations-diverged");
        let body = version_body_with_migrations(
            &marked_bundle("refused"),
            &[],
            &journal_migrations(&project.dir),
        );
        assert_api_error(
            &api.send_version("diverged-board", &body),
            409,
            "migrations-diverged",
        );
        message
    };
    let mut entries = journal(&project.dir);
    let renamed = "0002_other_name";
    entries["entries"][2]["tag"] = json!(renamed);
    project.write("migrations/meta/_journal.json", &entries.to_string());
    fs::rename(
        project.dir.join(&tags.file),
        project.dir.join(format!("migrations/{renamed}.sql")),
    )
    .unwrap();
    commit_all(&project.dir, "same migration with a different name");
    let message = diverged();
    assert!(message.contains(&tags.name), "{message}");
    assert!(message.contains(renamed), "{message}");

    let first = &journal_migrations(&project.dir)[0];
    project.write(
        &format!("migrations/{}.sql", first.name),
        &format!("{}\n-- changed\n", first.sql),
    );
    commit_all(&project.dir, "also change an earlier migration");
    let message = diverged();
    assert!(message.contains(&first.name), "{message}");
    assert!(!message.contains(renamed), "{message}");

    // The project as it was when Version 1 was deployed: it is in step with
    // the serving Version and lacks a migration of the latest.
    git_ok(&project.dir, &["reset", "-q", "--hard", &first_commit]);
    let message = diverged();
    assert!(
        message.contains(&tags.name),
        "expected the message to name the latest Version's migration the project lacks ({}), got {message:?}",
        tags.name
    );
    assert_eq!(
        versions_of(&vm, "diverged-board"),
        (2, json!(1)),
        "expected no new Version"
    );
    let sends = vm
        .records()
        .into_iter()
        .filter(|r| {
            event(r) == "request"
                && r["method"] == "POST"
                && r["path"] == "/v1/applications/diverged-board/versions"
        })
        .count();
    assert_eq!(
        sends, 5,
        "two successful deploys and three direct refusals, each failed deploy stops locally"
    );
}
