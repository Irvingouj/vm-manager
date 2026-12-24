//! The reference Application in a local stand-in run (`blackbox/CONTRACT.md`,
//! "The reference Application: incident-board"; the local loop's stand-ins,
//! test rows and Change history): `GET /` and `GET /incidents` list only
//! open incidents, notes are created and updated on one incident, their
//! Change history names the User, and refusals, 404s and 400s leave the
//! notes unchanged.

use std::fs;

use blackbox::local::{OUTSIDER, Requested};
use blackbox::reference::{self, LocalApp};
use serde_json::{Value, json};

const CONTROLLED_ROWS: &str = "INSERT INTO incidents (id, title, open, severity, reported_at) VALUES\n  (101, 'Printer on fire', true, 2, '2026-12-01 09:00:00+00'),\n  (102, 'Closed old incident', false, 1, '2026-12-01 10:00:00+00'),\n  (103, 'Mail server down', true, 3, '2026-12-01 11:00:00+00');\n";

const OPEN_ONE: u64 = 101;
const CLOSED_ONE: u64 = 102;
const OPEN_TWO: u64 = 103;

/// A local copy of the reference Application whose `devops` stand-in has
/// these distinct test rows (one closed among the open ones) and, if the
/// fixture ships own-database rows, whose own database starts empty so the
/// tests know every note they see.
fn controlled_app(label: &str) -> LocalApp {
    let app = LocalApp::new(label);
    app.project.write(reference::SHARED_ROWS, CONTROLLED_ROWS);
    let own_rows = app.project.path(reference::OWN_ROWS);
    if own_rows.exists() {
        fs::remove_file(&own_rows)
            .unwrap_or_else(|e| panic!("cannot remove {}: {e}", own_rows.display()));
    }
    app
}

fn incidents_of(requested: &Requested, context: &str) -> Vec<Value> {
    reference::assert_json_response(requested, 200, context);
    reference::assert_incidents_body(&requested.json(), context).to_vec()
}

fn note_ids(incident: &Value, context: &str) -> Vec<u64> {
    incident["notes"]
        .as_array()
        .unwrap_or_else(|| panic!("{context}: expected notes an array, got {incident}"))
        .iter()
        .map(|note| {
            reference::assert_note(note, context);
            note["id"].as_u64().unwrap()
        })
        .collect()
}

fn incident_by_id(incidents: &[Value], id: u64) -> Option<&Value> {
    incidents
        .iter()
        .find(|incident| incident["id"].as_u64() == Some(id))
}

#[test]
fn the_local_run_uses_the_fixtures_test_rows_a_granted_user_and_outsider() {
    let app = LocalApp::new("reference-fixture-rows");
    reference::assert_outsider_without_grant(app.dir());
    let granted = app.granted().to_owned();
    let root = app.get("/", &granted);
    reference::assert_json_response(&root, 200, "GET / with the fixture's test rows");
    let body = root.json();
    let incidents = reference::assert_incidents_body(&body, "GET / with the fixture's test rows");
    assert!(
        !incidents.is_empty(),
        "expected the reference Application's local test rows to give at least one open incident\n{}",
        root.describe()
    );
    assert!(
        incidents.iter().any(|incident| incident["notes"]
            .as_array()
            .is_some_and(|notes| !notes.is_empty())),
        "expected the reference Application's local test rows to give at least one open incident a note\n{}",
        root.describe()
    );
    let rows = root.test_rows();
    let rows = rows
        .as_array()
        .unwrap_or_else(|| panic!("expected `test_rows` an array: {rows}"));
    for file in [reference::SHARED_ROWS, reference::OWN_ROWS] {
        let loaded = rows
            .iter()
            .find(|row| row["file"].as_str() == Some(file))
            .unwrap_or_else(|| {
                panic!(
                    "expected the local run to load the reference project's test rows file {file}; got {rows:?}\n{}",
                    root.describe()
                )
            });
        assert!(
            loaded["rows"].as_u64().is_some_and(|n| n > 0),
            "expected {file} to change at least one row, got {loaded}\n{}",
            root.describe()
        );
    }
    let text = body.to_string();
    for shared in ["Disk full on db-7", "Login page slow"] {
        assert!(
            !text.contains(shared),
            "expected the local run to use distinct test rows, not the shared database's row {shared:?}: {text}"
        );
    }
    let outsider = app.get("/", OUTSIDER);
    reference::assert_no_grant(
        outsider.status(),
        &outsider.json(),
        OUTSIDER,
        "GET / as the outsider",
    );
}

#[test]
fn root_and_incidents_answer_the_same_json_of_open_incidents_only() {
    let app = controlled_app("reference-open-only");
    let granted = app.granted().to_owned();
    let root = app.get("/", &granted);
    reference::assert_json_response(&root, 200, "GET /");
    let body = root.json();
    let incidents = reference::assert_incidents_body(&body, "GET /");
    let mut ids: Vec<u64> = incidents
        .iter()
        .map(|incident| incident["id"].as_u64().unwrap())
        .collect();
    ids.sort_unstable();
    assert_eq!(
        ids,
        [OPEN_ONE, OPEN_TWO],
        "expected only the open incidents, not the closed one ({CLOSED_ONE}), got {body}"
    );
    let first = incident_by_id(incidents, OPEN_ONE).unwrap();
    let second = incident_by_id(incidents, OPEN_TWO).unwrap();
    assert_eq!(first["title"], json!("Printer on fire"), "{body}");
    assert_eq!(second["title"], json!("Mail server down"), "{body}");
    assert!(note_ids(first, "GET /").is_empty(), "{first}");
    assert!(note_ids(second, "GET /").is_empty(), "{second}");
    assert!(
        incident_by_id(incidents, CLOSED_ONE).is_none(),
        "expected the closed incident to be absent, got {body}"
    );

    let listed = app.get("/incidents", &granted);
    reference::assert_json_response(&listed, 200, "GET /incidents");
    assert_eq!(
        listed.json(),
        body,
        "expected GET / and GET /incidents to answer the same JSON"
    );
}

#[test]
fn a_note_is_created_and_updated_on_its_incident_and_its_history_names_the_user() {
    let app = controlled_app("reference-notes");
    let granted = app.granted().to_owned();
    let before = incidents_of(&app.get("/incidents", &granted), "before creating notes");

    let created = app.post_json(
        "/notes",
        &granted,
        &json!({ "incidentId": OPEN_ONE, "body": "Check the printer queue" }).to_string(),
    );
    reference::assert_json_response(&created, 201, "POST /notes");
    let first_id =
        reference::assert_returned_note(&created.json(), "Check the printer queue", "POST /notes");

    let after_create = incidents_of(&app.get("/", &granted), "after creating the first note");
    let first = incident_by_id(&after_create, OPEN_ONE).unwrap();
    let second = incident_by_id(&after_create, OPEN_TWO).unwrap();
    assert_eq!(
        first["notes"],
        json!([{ "id": first_id, "body": "Check the printer queue" }]),
        "expected the note on its incident, got {first}"
    );
    assert_eq!(
        second["notes"],
        json!([]),
        "expected the other incident without the note, got {second}"
    );

    let other = app.post_json(
        "/notes",
        &granted,
        &json!({ "incidentId": OPEN_TWO, "body": "Other incident note" }).to_string(),
    );
    reference::assert_json_response(&other, 201, "POST /notes on the other incident");
    let second_id = reference::assert_returned_note(
        &other.json(),
        "Other incident note",
        "POST /notes on the other incident",
    );
    assert_ne!(second_id, first_id, "expected distinct generated note ids");

    let updated = app.post_json(
        &format!("/notes/{first_id}"),
        &granted,
        &json!({ "body": "Check the printer queue and paper" }).to_string(),
    );
    reference::assert_json_response(&updated, 200, "POST /notes/<id>");
    let updated_body = updated.json();
    assert_eq!(updated_body["id"], json!(first_id), "{updated_body}");
    assert_eq!(
        updated_body["body"],
        json!("Check the printer queue and paper"),
        "{updated_body}"
    );

    let after = incidents_of(&app.get("/incidents", &granted), "after updating the note");
    let first = incident_by_id(&after, OPEN_ONE).unwrap();
    let second = incident_by_id(&after, OPEN_TWO).unwrap();
    assert_eq!(
        first["notes"],
        json!([{ "id": first_id, "body": "Check the printer queue and paper" }]),
        "expected the updated note on its own incident, got {first}"
    );
    assert_eq!(
        second["notes"],
        json!([{ "id": second_id, "body": "Other incident note" }]),
        "expected the other incident's note unchanged, got {second}"
    );

    let history = app.get(&format!("/notes/{first_id}/history"), &granted);
    reference::assert_json_response(&history, 200, "GET /notes/<id>/history");
    reference::assert_note_history(
        &history.json(),
        &granted,
        "Check the printer queue",
        "Check the printer queue and paper",
        "GET /notes/<id>/history",
    );

    // Both databases are used as the signed-in User, through the request.
    let operations = created.operations();
    assert!(
        !operations.is_empty(),
        "expected the request's Operation log entries\n{}",
        created.describe()
    );
    for operation in &operations {
        assert_eq!(
            operation["user"],
            json!(granted),
            "expected every operation as the signed-in User, got {operation}\n{}",
            created.describe()
        );
        assert_eq!(
            operation["application"],
            json!(reference::APPLICATION),
            "got {operation}\n{}",
            created.describe()
        );
        assert_eq!(
            operation["actor"],
            json!("user"),
            "got {operation}\n{}",
            created.describe()
        );
        assert_eq!(
            operation["request"],
            json!(created.request_id()),
            "got {operation}\n{}",
            created.describe()
        );
    }
    assert!(
        operations.iter().any(|operation| {
            operation["resource"].as_str() == Some(reference::RESOURCE)
                && operation["operation"].as_str() == Some("query")
        }),
        "expected the access check on `{}` in the operation log, got {operations:?}\n{}",
        reference::RESOURCE,
        created.describe()
    );
    assert!(
        operations.iter().any(|operation| {
            operation["own_database"] == json!(true)
                && operation["operation"].as_str() == Some("execute")
        }),
        "expected the own database write in the operation log, got {operations:?}\n{}",
        created.describe()
    );
    assert_eq!(
        before.len(),
        2,
        "the harness's own check: two open incidents before the notes"
    );
}

#[test]
fn without_a_grant_every_route_is_refused_and_nothing_is_written_or_disclosed() {
    let app = controlled_app("reference-refusal");
    let granted = app.granted().to_owned();
    let created = app.post_json(
        "/notes",
        &granted,
        &json!({ "incidentId": OPEN_ONE, "body": "Secret existing note" }).to_string(),
    );
    reference::assert_json_response(&created, 201, "POST /notes as the granted User");
    let existing_id = reference::assert_returned_note(
        &created.json(),
        "Secret existing note",
        "POST /notes as the granted User",
    );
    let before = app.get("/incidents", &granted).json();

    let paths = [
        ("GET /", app.get("/", OUTSIDER)),
        ("GET /incidents", app.get("/incidents", OUTSIDER)),
        (
            "POST /notes",
            app.post_json(
                "/notes",
                OUTSIDER,
                &json!({ "incidentId": OPEN_ONE, "body": "Outsider written note" }).to_string(),
            ),
        ),
        (
            "POST /notes/<id>",
            app.post_json(
                &format!("/notes/{existing_id}"),
                OUTSIDER,
                &json!({ "body": "Outsider edited note" }).to_string(),
            ),
        ),
        (
            "GET /notes/<id>/history",
            app.get(&format!("/notes/{existing_id}/history"), OUTSIDER),
        ),
    ];
    for (what, response) in paths {
        reference::assert_no_grant(response.status(), &response.json(), OUTSIDER, what);
        let text = response.body["body"].as_str().unwrap_or_default();
        for secret in [
            "Secret existing note",
            "Printer on fire",
            "Mail server down",
        ] {
            assert!(
                !text.contains(secret),
                "{what}: expected a refusal to disclose nothing of the incidents or notes, got {text:?}"
            );
        }
        let operations = response.operations();
        assert!(
            !operations.is_empty(),
            "{what}: expected the refusal's Operation log entry\n{}",
            response.describe()
        );
        assert!(
            operations.iter().any(|operation| {
                operation["resource"].as_str() == Some(reference::RESOURCE)
                    && operation["outcome"].as_str() == Some("refused")
                    && operation["reason"].as_str() == Some("no-grant")
            }),
            "{what}: expected the `{}` refusal in the operation log, got {operations:?}\n{}",
            reference::RESOURCE,
            response.describe()
        );
    }

    let after = app.get("/incidents", &granted).json();
    assert_eq!(
        after, before,
        "expected refused requests to write nothing and change no incident or note"
    );
    let history = app
        .get(&format!("/notes/{existing_id}/history"), &granted)
        .json();
    let changes = history
        .as_array()
        .unwrap_or_else(|| panic!("expected the note's history an array, got {history}"));
    assert_eq!(
        changes.len(),
        1,
        "expected the refused update to leave one insert in the Change history, got {changes:#?}"
    );
}

#[test]
fn an_authorized_user_gets_404_for_missing_or_closed_incidents_and_unavailable_notes() {
    let app = controlled_app("reference-not-found");
    let granted = app.granted().to_owned();
    let before = app.get("/incidents", &granted).json();

    let closed = app.post_json(
        "/notes",
        &granted,
        &json!({ "incidentId": CLOSED_ONE, "body": "Not for a closed incident" }).to_string(),
    );
    assert_eq!(
        closed.status(),
        404,
        "expected 404 for a note on a closed incident\n{}",
        closed.describe()
    );
    let missing_incident = app.post_json(
        "/notes",
        &granted,
        &json!({ "incidentId": 999, "body": "Not for a missing incident" }).to_string(),
    );
    assert_eq!(
        missing_incident.status(),
        404,
        "expected 404 for a note on a missing incident\n{}",
        missing_incident.describe()
    );
    let missing_note = app.post_json(
        "/notes/999999",
        &granted,
        &json!({ "body": "Not an existing note" }).to_string(),
    );
    assert_eq!(
        missing_note.status(),
        404,
        "expected 404 updating an unavailable note\n{}",
        missing_note.describe()
    );
    let missing_history = app.get("/notes/999999/history", &granted);
    assert_eq!(
        missing_history.status(),
        404,
        "expected 404 reading the history of an unavailable note\n{}",
        missing_history.describe()
    );

    let after = app.get("/incidents", &granted).json();
    assert_eq!(
        after, before,
        "expected 404 requests to leave every incident and note unchanged"
    );
}

#[test]
fn an_authorized_user_gets_400_for_malformed_input_and_notes_stay_unchanged() {
    let app = controlled_app("reference-bad-input");
    let granted = app.granted().to_owned();
    let before_create = app.get("/incidents", &granted).json();

    let create_cases = [
        "{".to_owned(),
        "not json".to_owned(),
        "[]".to_owned(),
        "{}".to_owned(),
        json!({ "incidentId": OPEN_ONE }).to_string(),
        json!({ "body": "missing incident id" }).to_string(),
        json!({ "incidentId": 0, "body": "zero" }).to_string(),
        json!({ "incidentId": -1, "body": "negative" }).to_string(),
        json!({ "incidentId": 1.5, "body": "fraction" }).to_string(),
        json!({ "incidentId": "101", "body": "string id" }).to_string(),
        json!({ "incidentId": null, "body": "null id" }).to_string(),
        json!({ "incidentId": OPEN_ONE, "body": "" }).to_string(),
        json!({ "incidentId": OPEN_ONE, "body": "  \t\n " }).to_string(),
        json!({ "incidentId": OPEN_ONE, "body": 42 }).to_string(),
        json!({ "incidentId": OPEN_ONE, "body": null }).to_string(),
        json!({ "incidentId": OPEN_ONE, "body": ["text"] }).to_string(),
    ];
    for body in create_cases {
        let response = app.post_json("/notes", &granted, &body);
        assert_eq!(
            response.status(),
            400,
            "expected 400 for POST /notes with body {body:?}\n{}",
            response.describe()
        );
    }
    let after_create = app.get("/incidents", &granted).json();
    assert_eq!(
        after_create, before_create,
        "expected malformed creates to leave the notes unchanged"
    );

    let created = app.post_json(
        "/notes",
        &granted,
        &json!({ "incidentId": OPEN_ONE, "body": "Kept note" }).to_string(),
    );
    reference::assert_json_response(&created, 201, "POST /notes as the granted User");
    let note_id = reference::assert_returned_note(&created.json(), "Kept note", "POST /notes");
    let before_update = app.get("/incidents", &granted).json();

    let update_cases = [
        "{".to_owned(),
        "not json".to_owned(),
        "[]".to_owned(),
        "{}".to_owned(),
        json!({ "body": "" }).to_string(),
        json!({ "body": " \n\t " }).to_string(),
        json!({ "body": 42 }).to_string(),
        json!({ "body": null }).to_string(),
        json!({ "body": ["text"] }).to_string(),
    ];
    for body in update_cases {
        let response = app.post_json(&format!("/notes/{note_id}"), &granted, &body);
        assert_eq!(
            response.status(),
            400,
            "expected 400 for POST /notes/{note_id} with body {body:?}\n{}",
            response.describe()
        );
    }
    let after_update = app.get("/incidents", &granted).json();
    assert_eq!(
        after_update, before_update,
        "expected malformed updates to leave the notes unchanged"
    );
    let history = app
        .get(&format!("/notes/{note_id}/history"), &granted)
        .json();
    let changes = history
        .as_array()
        .unwrap_or_else(|| panic!("expected the note's history an array, got {history}"));
    assert_eq!(
        changes.len(),
        1,
        "expected malformed updates to leave one insert in the Change history, got {changes:#?}"
    );
}

#[test]
fn an_authorized_user_gets_404_for_a_note_id_above_the_int4_range() {
    let app = controlled_app("reference-large-note-id");
    let granted = app.granted().to_owned();
    let created = app.post_json(
        "/notes",
        &granted,
        &json!({ "incidentId": OPEN_ONE, "body": "Existing note" }).to_string(),
    );
    reference::assert_json_response(&created, 201, "POST /notes");
    let existing_id =
        reference::assert_returned_note(&created.json(), "Existing note", "POST /notes");
    let before = app.get("/incidents", &granted).json();
    let before_changes = app.local.change_history(app.dir(), &[]).ok_json()["changes"].clone();

    let large_id: u64 = 2_147_483_648;
    let update = app.post_json(
        &format!("/notes/{large_id}"),
        &granted,
        &json!({ "body": "Too large for the note id" }).to_string(),
    );
    assert_eq!(
        update.status(),
        404,
        "expected 404 for POST /notes/{large_id}, not a database range error\n{}",
        update.describe()
    );
    let history = app.get(&format!("/notes/{large_id}/history"), &granted);
    assert_eq!(
        history.status(),
        404,
        "expected 404 for GET /notes/{large_id}/history, not a database range error\n{}",
        history.describe()
    );

    assert_eq!(
        app.get("/incidents", &granted).json(),
        before,
        "expected the oversized note id requests to leave the incidents and notes unchanged"
    );
    assert_eq!(
        app.local.change_history(app.dir(), &[]).ok_json()["changes"],
        before_changes,
        "expected the oversized note id requests to leave the Change history unchanged"
    );
    let existing_history = app
        .get(&format!("/notes/{existing_id}/history"), &granted)
        .json();
    let changes = existing_history
        .as_array()
        .unwrap_or_else(|| panic!("expected the note's history an array, got {existing_history}"));
    assert_eq!(
        changes.len(),
        1,
        "expected the existing note to have only its insert, got {changes:#?}"
    );
}

#[test]
fn a_note_on_a_closed_incident_is_hidden_and_not_found() {
    let app = controlled_app("reference-closed-note");
    app.project.write(
        reference::OWN_ROWS,
        "INSERT INTO notes (id, incident_id, body) VALUES (7001, 102, 'Hidden note on a closed incident');\n",
    );
    let granted = app.granted().to_owned();
    let root = app.get("/", &granted);
    reference::assert_json_response(&root, 200, "GET / with a note on a closed incident");
    let body = root.json();
    let incidents =
        reference::assert_incidents_body(&body, "GET / with a note on a closed incident");
    assert!(
        incidents
            .iter()
            .all(|incident| incident["id"].as_u64() != Some(CLOSED_ONE)),
        "expected the closed incident absent, got {body}"
    );
    let text = body.to_string();
    for hidden in ["Closed old incident", "Hidden note on a closed incident"] {
        assert!(
            !text.contains(hidden),
            "expected GET / not to disclose {hidden:?} from the closed incident, got {text}"
        );
    }
    let listed = app.get("/incidents", &granted);
    reference::assert_json_response(
        &listed,
        200,
        "GET /incidents with a note on a closed incident",
    );
    assert_eq!(
        listed.json(),
        body,
        "expected GET /incidents not to disclose the closed incident or its note"
    );

    let before_changes = app.local.change_history(app.dir(), &[]).ok_json()["changes"].clone();
    let update = app.post_json(
        "/notes/7001",
        &granted,
        &json!({ "body": "Trying to edit a note on a closed incident" }).to_string(),
    );
    assert_eq!(
        update.status(),
        404,
        "expected 404 for POST /notes/7001 on a note of a closed incident\n{}",
        update.describe()
    );
    assert!(
        !update.text().contains("Hidden note on a closed incident"),
        "expected the refusal not to disclose the note, got\n{}",
        update.describe()
    );
    let history = app.get("/notes/7001/history", &granted);
    assert_eq!(
        history.status(),
        404,
        "expected 404 for GET /notes/7001/history on a note of a closed incident\n{}",
        history.describe()
    );
    assert!(
        !history.text().contains("Hidden note on a closed incident"),
        "expected the refusal not to disclose the note's history, got\n{}",
        history.describe()
    );

    let after = app.get("/incidents", &granted).json();
    assert_eq!(
        after, body,
        "expected the refused requests to leave the open incidents and notes unchanged"
    );
    assert_eq!(
        app.local.change_history(app.dir(), &[]).ok_json()["changes"],
        before_changes,
        "expected the refused requests to leave the closed incident's note and its Change history unchanged"
    );
}
