//! What the tests of the reference Application (`blackbox/CONTRACT.md`,
//! "The reference Application: incident-board") share, for the local round
//! here and for the installation walk later:
//!
//! - where the committed reference project lives
//!   ([`fixture_dir`], [`require_fixture`]) and the names of its sources,
//!   generated files and local test rows;
//! - materializing a complete project under the repository's `target/` by
//!   running the real `vibe new incident-board` and copying only the
//!   allowlisted reference-owned overlay files into it ([`materialize`],
//!   [`copy_reference_overlay`], [`reference_owned_files`]), so that a local
//!   run never writes `.vibe/local/` into the checkout and the packages
//!   resolve from the root's `node_modules`;
//! - the Manifest the SDK's tooling reads ([`manifest`],
//!   [`assert_reference_manifest`]);
//! - the pulled `vibe.dev.json` test Users (`builder` with its read Grant,
//!   `outsider` in no Group and with no Grant; [`assert_reference_dev_users`]);
//! - a local run of the reference project with `vibe request`
//!   ([`LocalApp`]: [`LocalApp::get`], [`LocalApp::post_json`],
//!   [`LocalApp::send_json`]);
//! - the answers the reference Application must give, read from JSON so
//!   that a deployed Application's answer is read the same way
//!   ([`assert_incidents_body`], [`assert_returned_note`],
//!   [`assert_no_grant`], [`assert_note_history`]).

use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::http::Response;
use crate::local::{BUILDER, Local, OUTSIDER, Requested};
use crate::program::manifest_dir;
use crate::project::new_project_in_repository;
use crate::sdk::{TempProject, run_tooling};
use crate::tool::Machine;

/// The Application's name, as its Manifest and the local run give it.
pub const APPLICATION: &str = crate::local::APP;

/// The shared Resource the Manifest declares at read.
pub const RESOURCE: &str = crate::local::DEVOPS;

/// The committed reference project, relative to `blackbox/`.
pub const FIXTURE: &str = "fixtures/reference/incident-board";

/// The project's files the tests name.
pub const MANIFEST_TS: &str = "manifest.ts";
pub const SCHEMA_TS: &str = "src/db/schema.ts";
pub const INDEX_TS: &str = "src/index.ts";
pub const DEV_JSON: &str = "vibe.dev.json";
pub const SHARED_ROWS: &str = "test-rows/devops.sql";
pub const OWN_ROWS: &str = "test-rows/own-database.sql";
pub const PULLED_SCHEMA: &str = "resources/devops/schema.ts";
pub const PULLED_INDEX: &str = "resources/devops/index.ts";
pub const PULLED_STANDIN: &str = "resources/devops/standin.sql";
pub const MIGRATION_TAG: &str = "0000_notes";
pub const MIGRATION_NAME: &str = "notes";
pub const MIGRATION_NUMBER: &str = "0000";
pub const MIGRATION_SQL: &str = "migrations/0000_notes.sql";
pub const MIGRATION_SNAPSHOT: &str = "migrations/meta/0000_snapshot.json";
pub const MIGRATION_JOURNAL: &str = "migrations/meta/_journal.json";
pub const README: &str = "README.md";

/// The fixed, allowlisted files of the committed reference overlay: the
/// Application's sources, local test rows, `vibe.dev.json`, README, pulled
/// Resource output and the one generated migration. Template-owned files and
/// SDK tarballs are never part of it.
const REFERENCE_OWNED: [&str; 13] = [
    MANIFEST_TS,
    SCHEMA_TS,
    INDEX_TS,
    DEV_JSON,
    SHARED_ROWS,
    OWN_ROWS,
    PULLED_SCHEMA,
    PULLED_INDEX,
    PULLED_STANDIN,
    MIGRATION_SQL,
    MIGRATION_SNAPSHOT,
    MIGRATION_JOURNAL,
    README,
];

/// The reference-owned files that are sources rather than the output of
/// `vibe pull` and `vibe generate`: copied into a project made by `vibe new`
/// before the real pull and generate run, so that the walk performs those
/// commands rather than copying their results.
const REFERENCE_SOURCES: [&str; 5] = [MANIFEST_TS, SCHEMA_TS, INDEX_TS, SHARED_ROWS, OWN_ROWS];

/// The fixed allowlist of the committed reference overlay, sorted.
pub fn reference_owned_files() -> Vec<String> {
    let mut files: Vec<String> = REFERENCE_OWNED
        .iter()
        .map(|file| (*file).to_owned())
        .collect();
    files.sort();
    files
}

/// The fixed allowlist of reference sources, sorted.
pub fn reference_source_files() -> Vec<String> {
    let mut files: Vec<String> = REFERENCE_SOURCES
        .iter()
        .map(|file| (*file).to_owned())
        .collect();
    files.sort();
    files
}

/// The folder of the committed reference project.
pub fn fixture_dir() -> PathBuf {
    manifest_dir().join(FIXTURE)
}

/// The folder of the committed reference project, failing the test with a
/// message that names it when it is not there.
pub fn require_fixture() -> PathBuf {
    let dir = fixture_dir();
    assert!(
        dir.is_dir(),
        "expected the committed reference Application at {} (CONTRACT.md, \"The reference Application: incident-board\")",
        dir.display()
    );
    dir
}

/// A file of the committed reference project, as text.
pub fn read_fixture(relative: &str) -> String {
    let path = require_fixture().join(relative);
    fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "cannot read {} of the reference Application: {e}",
            path.display()
        )
    })
}

/// Copies only the allowlisted reference-owned overlay files into
/// `project_dir`, creating their parent folders. `project_dir` is a project
/// already made by the real `vibe new incident-board`.
pub fn copy_reference_overlay(project_dir: &Path) {
    copy_reference_files(project_dir, &REFERENCE_OWNED);
}

/// Copies only the reference Application's sources and local test rows into
/// `project_dir`, a project already made by the real `vibe new incident-board`.
/// The pulled Resource output, `vibe.dev.json` and the generated migration are
/// left for the real `vibe pull` and `vibe generate` commands to write.
pub fn copy_reference_sources(project_dir: &Path) {
    copy_reference_files(project_dir, &REFERENCE_SOURCES);
}

fn copy_reference_files(project_dir: &Path, files: &[&str]) {
    let fixture = require_fixture();
    let mut sorted = files.to_vec();
    sorted.sort_unstable();
    for relative in sorted {
        let from = fixture.join(relative);
        let meta = fs::symlink_metadata(&from).unwrap_or_else(|e| {
            panic!("expected the reference-owned file {}: {e}", from.display())
        });
        assert!(
            meta.is_file(),
            "expected the reference-owned {relative} to be a regular file, got {}",
            from.display()
        );
        let to = project_dir.join(relative);
        if let Some(parent) = to.parent() {
            fs::create_dir_all(parent)
                .unwrap_or_else(|e| panic!("cannot make {}: {e}", parent.display()));
        }
        fs::copy(&from, &to).unwrap_or_else(|e| {
            panic!(
                "cannot copy the reference-owned {} to {}: {e}",
                from.display(),
                to.display()
            )
        });
    }
}

/// Materializes a complete reference project in a fresh directory under the
/// repository's `target/`: the real `vibe new incident-board` template,
/// with only the allowlisted reference-owned overlay copied over it. The
/// packages resolve from the repository's root `node_modules`.
pub fn materialize(machine: &Machine) -> TempProject {
    require_fixture();
    let project = new_project_in_repository(machine, APPLICATION);
    copy_reference_overlay(&project.dir);
    project
}

/// Fails unless the pulled Resource output and `vibe.dev.json` in `project_dir`
/// are byte for byte what the committed fixture holds, as the real `vibe pull
/// devops` wrote them.
pub fn assert_pulled_matches_fixture(project_dir: &Path) {
    let fixture = require_fixture();
    for relative in [PULLED_SCHEMA, PULLED_INDEX, PULLED_STANDIN, DEV_JSON] {
        let expected = fs::read(fixture.join(relative)).unwrap_or_else(|e| {
            panic!(
                "cannot read {} of the reference fixture: {e}",
                fixture.join(relative).display()
            )
        });
        let path = project_dir.join(relative);
        let made = fs::read(&path)
            .unwrap_or_else(|e| panic!("cannot read {} of the project: {e}", path.display()));
        assert_eq!(
            made, expected,
            "expected {relative} of the project to be what the real `vibe pull {RESOURCE}` wrote, as the committed fixture holds it"
        );
    }
}

/// Fails unless the generated migration, snapshot and journal in `project_dir`
/// are what `vibe generate --name notes` wrote, as the committed fixture holds
/// them; only drizzle-kit's random snapshot id and journal `when` are normalised.
pub fn assert_generated_migration_matches_fixture(project_dir: &Path) {
    let fixture = require_fixture();
    let fixture_sql = fs::read(fixture.join(MIGRATION_SQL)).unwrap_or_else(|e| {
        panic!(
            "cannot read {} of the reference fixture: {e}",
            MIGRATION_SQL
        )
    });
    let project_sql = fs::read(project_dir.join(MIGRATION_SQL))
        .unwrap_or_else(|e| panic!("cannot read {} of the project: {e}", MIGRATION_SQL));
    assert_eq!(
        project_sql, fixture_sql,
        "expected {MIGRATION_SQL} of the project to be what `vibe generate --name {MIGRATION_NAME}` wrote, as the committed fixture holds it"
    );
    let (fixture_snapshot, fixture_id) = normalized_snapshot(&fixture.join(MIGRATION_SNAPSHOT));
    let (project_snapshot, project_id) = normalized_snapshot(&project_dir.join(MIGRATION_SNAPSHOT));
    assert_eq!(
        fixture_snapshot["prevId"],
        json!("00000000-0000-0000-0000-000000000000"),
        "the harness's own check: expected the fixture's first snapshot prevId"
    );
    assert_ne!(
        fixture_id, project_id,
        "expected drizzle-kit to make a fresh random snapshot id on each generation"
    );
    assert_eq!(
        project_snapshot, fixture_snapshot,
        "expected {MIGRATION_SNAPSHOT} of the project to be what `vibe generate` wrote, as the committed fixture holds it"
    );
    assert_eq!(
        normalized_journal(&project_dir.join(MIGRATION_JOURNAL)),
        normalized_journal(&fixture.join(MIGRATION_JOURNAL)),
        "expected {MIGRATION_JOURNAL} of the project to be what `vibe generate` wrote, as the committed fixture holds it"
    );
}

fn assert_uuid(text: &str, context: &str) {
    let bytes = text.as_bytes();
    assert_eq!(bytes.len(), 36, "{context}: expected a UUID, got {text:?}");
    for (index, byte) in bytes.iter().enumerate() {
        if [8, 13, 18, 23].contains(&index) {
            assert_eq!(*byte, b'-', "{context}: expected a UUID, got {text:?}");
        } else {
            assert!(
                byte.is_ascii_hexdigit(),
                "{context}: expected a UUID, got {text:?}"
            );
        }
    }
}

fn normalized_snapshot(path: &Path) -> (Value, String) {
    let text =
        fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let mut value: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("{} is not JSON: {e}", path.display()));
    let object = value
        .as_object_mut()
        .unwrap_or_else(|| panic!("{} is not a JSON object", path.display()));
    let id = object
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("{} has no snapshot `id` string", path.display()))
        .to_owned();
    assert_uuid(&id, &format!("{} snapshot `id`", path.display()));
    let prev_id = object
        .get("prevId")
        .and_then(Value::as_str)
        .unwrap_or_else(|| panic!("{} has no snapshot `prevId` string", path.display()));
    assert_uuid(prev_id, &format!("{} snapshot `prevId`", path.display()));
    object.remove("id");
    (value, id)
}

fn normalized_journal(path: &Path) -> Value {
    let text =
        fs::read_to_string(path).unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
    let mut value: Value = serde_json::from_str(&text)
        .unwrap_or_else(|e| panic!("{} is not JSON: {e}", path.display()));
    let entries = value["entries"]
        .as_array_mut()
        .unwrap_or_else(|| panic!("{} has no journal `entries` array", path.display()));
    for entry in entries {
        let object = entry
            .as_object_mut()
            .unwrap_or_else(|| panic!("{} journal entry is not an object", path.display()));
        let when = object
            .remove("when")
            .unwrap_or_else(|| panic!("{} journal entry has no `when` field", path.display()));
        let millis = when.as_u64().unwrap_or_else(|| {
            panic!(
                "{} journal `when` is not whole Unix milliseconds: {when}",
                path.display()
            )
        });
        assert!(
            (1_000_000_000_000..10_000_000_000_000).contains(&millis),
            "{} journal `when` is not a Unix millisecond timestamp: {millis}",
            path.display()
        );
    }
    value
}

/// What `node sdk/tooling/main.js manifest <project>` prints: the Manifest
/// read without running it.
pub fn manifest(dir: &Path) -> Value {
    let run = run_tooling("manifest", dir);
    assert_eq!(
        run.code,
        Some(0),
        "expected the SDK's tooling to read the reference Manifest as a plain literal\n{}",
        run.describe()
    );
    run.json().unwrap_or_else(|| {
        panic!(
            "expected the SDK's tooling to print one JSON value for the Manifest\n{}",
            run.describe()
        )
    })
}

/// Fails unless the Manifest is the reference one: named `incident-board`,
/// with a description, declaring only `devops` as a Postgres Resource at
/// read.
pub fn assert_reference_manifest(manifest: &Value, context: &str) {
    assert_eq!(
        manifest["name"],
        json!(APPLICATION),
        "{context}: expected the Manifest's `name`\n{manifest}"
    );
    assert!(
        manifest["description"]
            .as_str()
            .is_some_and(|d| !d.trim().is_empty()),
        "{context}: expected a description\n{manifest}"
    );
    assert_eq!(
        manifest["declared_access"],
        json!({ "resources": { RESOURCE: { "kind": "postgres", "access": "read" } } }),
        "{context}: expected the Manifest to declare only `{RESOURCE}` at read\n{manifest}"
    );
}

/// Fails unless `vibe.dev.json` is the test Users file that `vibe pull
/// devops` writes into a project made by `vibe new incident-board`:
/// `outsider` in no Group and with no Grant, `builder` in its `builder`
/// Group, and the read Grant on `devops` for that Group.
pub fn assert_reference_dev_users(dir: &Path) {
    let file = crate::local::dev_json(dir);
    let users = file["users"]
        .as_array()
        .unwrap_or_else(|| panic!("expected `users` an array in vibe.dev.json: {file}"));
    let outsider = users
        .iter()
        .find(|user| user["id"].as_str() == Some(OUTSIDER))
        .unwrap_or_else(|| {
            panic!("expected vibe.dev.json to hold the test User `{OUTSIDER}`, got {file}")
        });
    assert_eq!(
        outsider["groups"],
        json!([]),
        "expected `{OUTSIDER}` to be in no Group, got {file}"
    );
    let builder = users
        .iter()
        .find(|user| user["id"].as_str() == Some(BUILDER))
        .unwrap_or_else(|| {
            panic!("expected vibe.dev.json to hold the test User `{BUILDER}`, got {file}")
        });
    assert_eq!(
        builder["groups"],
        json!([BUILDER]),
        "expected `{BUILDER}` in its `{BUILDER}` Group, got {file}"
    );
    let grants = file["grants"]
        .as_array()
        .unwrap_or_else(|| panic!("expected `grants` an array in vibe.dev.json: {file}"));
    let pulled_grant = json!({
        "group": BUILDER,
        "resource": RESOURCE,
        "access": "read"
    });
    assert!(
        grants.iter().any(|grant| grant == &pulled_grant),
        "expected the pulled read Grant {pulled_grant} for `{BUILDER}` on `{RESOURCE}`, got {file}"
    );
    assert!(
        grants
            .iter()
            .all(|grant| grant["group"].as_str() != Some(OUTSIDER)),
        "expected `{OUTSIDER}` to hold no Grant, got {file}"
    );
}

/// The reference Application run locally by `vibe request`.
pub struct LocalApp {
    pub local: Local,
    pub project: TempProject,
}

impl LocalApp {
    /// A freshly materialized reference project and a local machine for it.
    /// Fails unless `vibe.dev.json` is the pulled test Users file with
    /// `builder` holding its read Grant and `outsider` holding none.
    pub fn new() -> Self {
        let local = Local::new();
        let project = materialize(&local.machine);
        assert_reference_dev_users(&project.dir);
        Self { local, project }
    }

    pub fn dir(&self) -> &Path {
        &self.project.dir
    }

    /// `GET <path>` as `user`, ending with exit code `0`.
    pub fn get(&self, path: &str, user: &str) -> Requested {
        Requested::of(&self.local.request(&self.project.dir, path, user, &[]))
    }

    /// `<method> <path>` as `user` with `body` as its text body and a JSON
    /// content type, ending with exit code `0`.
    pub fn send_json(&self, method: &str, path: &str, user: &str, body: &str) -> Requested {
        let extra = [
            "--method",
            method,
            "--header",
            "content-type: application/json",
            "--data",
            body,
        ];
        Requested::of(&self.local.request(&self.project.dir, path, user, &extra))
    }

    /// `POST <path>` as `user` with `body` as its text body and a JSON
    /// content type, ending with exit code `0`.
    pub fn post_json(&self, path: &str, user: &str, body: &str) -> Requested {
        self.send_json("POST", path, user, body)
    }
}

impl Default for LocalApp {
    fn default() -> Self {
        Self::new()
    }
}

/// Fails unless `requested` has this status and a JSON content type.
pub fn assert_json_response(requested: &Requested, status: u64, context: &str) {
    assert_eq!(
        requested.status(),
        status,
        "{context}: expected status {status}\n{}",
        requested.describe()
    );
    let content_type = requested.body["headers"]["content-type"]
        .as_array()
        .map(|values| values.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    assert!(
        content_type
            .iter()
            .any(|value| value.to_ascii_lowercase().starts_with("application/json")),
        "{context}: expected a JSON content type, got {content_type:?}\n{}",
        requested.describe()
    );
}

/// Fails unless `response` has this status and a JSON content type.
pub fn assert_http_json_response(response: &Response, status: u16, context: &str) {
    assert_eq!(
        response.status,
        status,
        "{context}: expected status {status}\n{}",
        response.describe()
    );
    let content_type = response.headers_named("content-type");
    let json = content_type
        .iter()
        .any(|value| value.to_ascii_lowercase().starts_with("application/json"));
    assert!(
        json,
        "{context}: expected a JSON content type, got {content_type:?}\n{}",
        response.describe()
    );
}

/// Fails unless `response` has this status, a JSON content type and a body
/// that is `{ "incidents": [ ... ] }`; returns the incidents.
pub fn assert_http_incidents(response: &Response, status: u16, context: &str) -> Vec<Value> {
    assert_http_json_response(response, status, context);
    let body = response.json();
    assert_incidents_body(&body, context).to_vec()
}

/// Fails unless `body` is `{ "incidents": [ ... ] }` with each incident an
/// open incident `{ "id", "title", "notes" }` and each note `{ "id", "body" }`;
/// returns the incidents.
pub fn assert_incidents_body<'a>(body: &'a Value, context: &str) -> &'a [Value] {
    let object = body.as_object().unwrap_or_else(|| {
        panic!("{context}: expected a JSON object {{ \"incidents\": [...] }}, got {body}")
    });
    assert_eq!(
        object.len(),
        1,
        "{context}: expected only `incidents` in the answer, got {body}"
    );
    let incidents = object
        .get("incidents")
        .and_then(Value::as_array)
        .unwrap_or_else(|| panic!("{context}: expected `incidents` an array, got {body}"));
    for incident in incidents {
        let fields = incident.as_object().unwrap_or_else(|| {
            panic!("{context}: expected each incident an object, got {incident}")
        });
        let mut keys: Vec<&str> = fields.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["id", "notes", "title"],
            "{context}: expected an incident of id, title and notes, got {incident}"
        );
        assert!(
            incident["id"].as_u64().is_some_and(|id| id > 0),
            "{context}: expected an incident's id a positive number, got {incident}"
        );
        assert!(
            incident["title"].is_string(),
            "{context}: expected an incident's title a string, got {incident}"
        );
        let notes = incident["notes"].as_array().unwrap_or_else(|| {
            panic!("{context}: expected an incident's notes an array, got {incident}")
        });
        for note in notes {
            assert_note(note, context);
        }
    }
    incidents
}

/// Fails unless `note` (in an incident's `notes`) is `{ "id", "body" }`.
pub fn assert_note(note: &Value, context: &str) {
    let fields = note
        .as_object()
        .unwrap_or_else(|| panic!("{context}: expected a note an object, got {note}"));
    let mut keys: Vec<&str> = fields.keys().map(String::as_str).collect();
    keys.sort_unstable();
    assert_eq!(
        keys,
        ["body", "id"],
        "{context}: expected a note of id and body, got {note}"
    );
    assert!(
        note["id"].as_u64().is_some_and(|id| id > 0),
        "{context}: expected a note's id a positive number, got {note}"
    );
    assert!(
        note["body"].is_string(),
        "{context}: expected a note's body a string, got {note}"
    );
}

/// Fails unless a note returned by create or update has a positive numeric
/// `id` and `body` equal to `expected`; returns its id.
pub fn assert_returned_note(note: &Value, expected: &str, context: &str) -> u64 {
    assert!(
        note.is_object(),
        "{context}: expected the returned note an object, got {note}"
    );
    let id = note["id"].as_u64().unwrap_or_else(|| {
        panic!("{context}: expected the returned note's id a positive number, got {note}")
    });
    assert!(id > 0, "{context}: expected a positive note id, got {note}");
    assert_eq!(
        note["body"],
        json!(expected),
        "{context}: expected the returned note's body, got {note}"
    );
    id
}

/// Fails unless `status` and `body` are the SDK's `403` refusal for a User
/// whose Groups hold no Grant on `devops`: `refusal.reason` `no-grant` with
/// the Resource, User and `needed` read, `held` null, a contact and a fix.
pub fn assert_no_grant(status: u64, body: &Value, user: &str, context: &str) {
    assert_eq!(
        status, 403,
        "{context}: expected the SDK's 403 for a User without a Grant, got status {status} with body {body}"
    );
    let refusal = body["refusal"].as_object().unwrap_or_else(|| {
        panic!("{context}: expected a `refusal` object beside `fix`, got {body}")
    });
    assert_eq!(
        refusal.get("reason").and_then(Value::as_str),
        Some("no-grant"),
        "{context}: expected `refusal.reason` no-grant, got {body}"
    );
    assert_eq!(
        refusal.get("resource").and_then(Value::as_str),
        Some(RESOURCE),
        "{context}: expected the refusal to name `{RESOURCE}`, got {body}"
    );
    assert_eq!(
        refusal.get("user").and_then(Value::as_str),
        Some(user),
        "{context}: expected the refusal to name the User `{user}`, got {body}"
    );
    assert_eq!(
        refusal.get("needed").and_then(Value::as_str),
        Some("read"),
        "{context}: expected the refusal to need read, got {body}"
    );
    assert!(
        refusal.contains_key("held") && refusal["held"].is_null(),
        "{context}: expected `held` null for a User with no Grant, got {body}"
    );
    assert!(
        refusal
            .get("contact")
            .and_then(Value::as_str)
            .is_some_and(|contact| !contact.trim().is_empty()),
        "{context}: expected the refusal to name a contact, got {body}"
    );
    assert!(
        body.get("fix")
            .and_then(Value::as_str)
            .is_some_and(|fix| !fix.trim().is_empty()),
        "{context}: expected a `fix` beside the refusal, got {body}"
    );
}

/// Fails unless `body` is the SDK's Change history for a note that was
/// created with `original` and then updated to `updated` by `user`: newest
/// first, the update and then the insert, with the old and new values and
/// the responsible User.
pub fn assert_note_history(body: &Value, user: &str, original: &str, updated: &str, context: &str) {
    let changes = body.as_array().unwrap_or_else(|| {
        panic!("{context}: expected the SDK's Change history as a JSON array, got {body}")
    });
    assert_eq!(
        changes.len(),
        2,
        "{context}: expected the note's create and update, got {changes:#?}"
    );
    let update = &changes[0];
    let insert = &changes[1];
    assert_change_common(insert, "insert", user, context);
    assert!(
        insert["old"].is_null(),
        "{context}: expected an insert's old value null, got {insert}"
    );
    assert!(
        insert["changed"].is_null(),
        "{context}: expected an insert's changed list null, got {insert}"
    );
    assert_eq!(
        insert["new"]["body"],
        json!(original),
        "{context}: expected the insert's new body, got {insert}"
    );
    assert_change_common(update, "update", user, context);
    assert_eq!(
        update["old"]["body"],
        json!(original),
        "{context}: expected the update's old body, got {update}"
    );
    assert_eq!(
        update["new"]["body"],
        json!(updated),
        "{context}: expected the update's new body, got {update}"
    );
    let changed = update["changed"]
        .as_array()
        .unwrap_or_else(|| panic!("{context}: expected an update's changed list, got {update}"));
    assert!(
        changed.iter().any(|column| column.as_str() == Some("body")),
        "{context}: expected the update's changed list to name body, got {update}"
    );
}

/// As [`assert_note_history`], and also fails unless the insert and update
/// changes carry the exact originating request ids that created and updated
/// the note.
pub fn assert_note_history_with_requests(
    body: &Value,
    user: &str,
    original: &str,
    updated: &str,
    insert_request: &str,
    update_request: &str,
    context: &str,
) {
    assert_note_history(body, user, original, updated, context);
    let changes = body.as_array().unwrap_or_else(|| {
        panic!("{context}: expected the SDK's Change history as a JSON array, got {body}")
    });
    assert_eq!(
        changes[1]["request"].as_str(),
        Some(insert_request),
        "{context}: expected the insert change's request to be the create response's request id {insert_request:?}, got {changes:#?}"
    );
    assert_eq!(
        changes[0]["request"].as_str(),
        Some(update_request),
        "{context}: expected the update change's request to be the update response's request id {update_request:?}, got {changes:#?}"
    );
}

fn assert_change_common(change: &Value, kind: &str, user: &str, context: &str) {
    assert_eq!(
        change["kind"],
        json!(kind),
        "{context}: expected a {kind} change, got {change}"
    );
    assert!(
        change["id"]
            .as_str()
            .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit())),
        "{context}: expected the change's id decimal digits, got {change}"
    );
    assert!(
        change["at"].is_string(),
        "{context}: expected the change's time as JSON, got {change}"
    );
    assert_eq!(
        change["userId"],
        json!(user),
        "{context}: expected the responsible User, got {change}"
    );
    assert_eq!(
        change["application"],
        json!(APPLICATION),
        "{context}: expected the Application, got {change}"
    );
    assert_eq!(
        change["actor"],
        json!("user"),
        "{context}: expected the User as the actor, got {change}"
    );
    assert!(
        change["request"]
            .as_str()
            .is_some_and(|request| !request.is_empty()),
        "{context}: expected the change's request id, got {change}"
    );
    assert!(
        change["migration"].is_null(),
        "{context}: expected no migration on a request's change, got {change}"
    );
}
