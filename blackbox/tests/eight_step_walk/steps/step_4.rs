//! Step 4: run the same project against local stand-ins; the granted
//! `builder` sees local open incidents and adds a distinct local note, and
//! `outsider` gets `no-grant`. The note marker is preserved so step 5 can
//! verify the deployment carries no local rows or notes.

use blackbox::local::{BUILDER, Local, OUTSIDER, Requested};
use blackbox::reference;
use blackbox::shared_database;
use serde_json::json;

use crate::steps::{Builder, LocalEvidence};
use crate::world::{World, incident_of, notes_of};

fn local_request(
    world: &mut World,
    local: &Local,
    path: &str,
    user: &str,
    extra: &[&str],
    context: &str,
) -> Requested {
    let dir = world.project.dir.clone();
    let run = local.request(&dir, path, user, extra);
    world.audit.keep_run(&run, context);
    Requested::of(&run)
}

pub fn step_4_local_stand_in_run_preserves_local_note(
    world: &mut World,
    _builder: &Builder,
) -> LocalEvidence {
    let note_body = format!("local-evidence-{}", shared_database::token());
    let local = Local::new();
    let dir = world.project.dir.clone();
    let run = local.request(&dir, "/incidents", BUILDER, &[]);
    world
        .audit
        .keep_run(&run, "vibe request /incidents as builder");
    let listed = Requested::of(&run);
    reference::assert_json_response(&listed, 200, "local GET /incidents as builder");
    let body = listed.json();
    let incidents = reference::assert_incidents_body(&body, "local GET /incidents as builder");
    assert!(
        !incidents.is_empty(),
        "expected the granted local test User to see local open incidents, got {body}"
    );
    let text = body.to_string();
    for shared in [
        "Disk full on db-7",
        world.db.row_marker.as_str(),
        "Login page slow",
    ] {
        assert!(
            !text.contains(shared),
            "expected local test rows distinct from the shared database's row {shared:?}, got {text}"
        );
    }
    let loaded = listed.test_rows();
    let loaded = loaded
        .as_array()
        .unwrap_or_else(|| panic!("expected `test_rows` an array, got {loaded}"));
    for file in [reference::SHARED_ROWS, reference::OWN_ROWS] {
        let rows = loaded
            .iter()
            .find(|row| row["file"].as_str() == Some(file))
            .unwrap_or_else(|| panic!("expected the local run to load {file}, got {loaded:?}"));
        assert!(
            rows["rows"].as_u64().is_some_and(|n| n > 0),
            "expected {file} to load rows, got {rows}"
        );
    }
    let local_incident_ids: Vec<u64> = incidents
        .iter()
        .map(|incident| incident["id"].as_u64().unwrap_or_default())
        .collect();
    let local_incident_titles: Vec<String> = incidents
        .iter()
        .map(|incident| incident["title"].as_str().unwrap_or_default().to_owned())
        .collect();
    let target_id = incidents
        .iter()
        .find(|incident| notes_of(incident).is_empty())
        .or_else(|| incidents.first())
        .and_then(|incident| incident["id"].as_u64())
        .unwrap_or_else(|| panic!("expected a local open incident id, got {body}"));
    let target_notes_before = notes_of(incident_of(incidents, target_id)).len();

    let post_body = json!({ "incidentId": target_id, "body": note_body }).to_string();
    let wrote = local_request(
        world,
        &local,
        "/notes",
        BUILDER,
        &[
            "--method",
            "POST",
            "--header",
            "content-type: application/json",
            "--data",
            post_body.as_str(),
        ],
        "vibe request POST /notes as builder",
    );
    reference::assert_json_response(&wrote, 201, "local POST /notes as builder");
    let note_id =
        reference::assert_returned_note(&wrote.json(), &note_body, "local POST /notes as builder");
    let operations = wrote.operations();
    assert!(
        operations.iter().any(|entry| {
            entry["resource"].as_str() == Some(reference::RESOURCE)
                && entry["outcome"].as_str() == Some("allowed")
                && entry["operation"].as_str() == Some("query")
        }),
        "expected the builder's allowed devops read in the local Operation log, got {operations:?}"
    );
    assert!(
        operations.iter().any(|entry| {
            entry["own_database"] == json!(true)
                && entry["actor"].as_str() == Some("user")
                && entry["operation"].as_str() == Some("execute")
                && entry["outcome"].as_str() == Some("allowed")
        }),
        "expected the builder's own write in the local Operation log, got {operations:?}"
    );

    let run = local.request(&dir, "/incidents", BUILDER, &[]);
    world
        .audit
        .keep_run(&run, "vibe request /incidents as builder after the note");
    let after = Requested::of(&run);
    reference::assert_json_response(&after, 200, "local GET /incidents after the note");
    let after_body = after.json();
    let after_incidents =
        reference::assert_incidents_body(&after_body, "local GET /incidents after the note");
    let target_notes = notes_of(incident_of(after_incidents, target_id));
    assert!(
        target_notes
            .iter()
            .any(|note| note["id"] == json!(note_id) && note["body"] == json!(note_body)),
        "expected the distinct local note on incident {target_id}, got {after_body}"
    );
    assert_eq!(
        target_notes.len(),
        target_notes_before + 1,
        "expected the local note added to incident {target_id} without changing its earlier notes, got {after_body}"
    );
    for incident in after_incidents {
        if incident["id"].as_u64() != Some(target_id) {
            assert!(
                notes_of(incident)
                    .iter()
                    .all(|note| note["body"] != json!(note_body)),
                "expected the local note only on incident {target_id}, got {after_body}"
            );
        }
    }

    let change_run = local.change_history(&dir, &[]);
    world
        .audit
        .keep_run(&change_run, "vibe local change-history");
    let changes = change_run.ok_json();
    let changes = changes["changes"]
        .as_array()
        .cloned()
        .unwrap_or_else(|| panic!("expected `changes` an array, got {}", change_run.describe()));
    assert!(
        changes.iter().any(|change| {
            change["kind"] == json!("insert")
                && change["new"]["body"] == json!(note_body)
                && change["user_id"] == json!(BUILDER)
                && change["actor"] == json!("user")
                && change["request"] == json!(wrote.request_id())
        }),
        "expected the local note in the local Change history under builder's request {}, got {changes:?}",
        wrote.request_id()
    );

    let refused = local_request(
        world,
        &local,
        "/incidents",
        OUTSIDER,
        &[],
        "vibe request /incidents as outsider",
    );
    reference::assert_no_grant(
        refused.status(),
        &refused.json(),
        OUTSIDER,
        "local GET /incidents as outsider",
    );
    let refused_text = refused.text();
    for hidden in [
        note_body.as_str(),
        "Disk full on db-7",
        world.db.row_marker.as_str(),
    ] {
        assert!(
            !refused_text.contains(hidden),
            "expected the outsider's refusal to disclose nothing (found {hidden:?})"
        );
    }
    for title in &local_incident_titles {
        assert!(
            !refused_text.contains(title.as_str()),
            "expected the outsider's refusal not to disclose local incident {title:?}"
        );
    }

    LocalEvidence {
        note_body,
        local_incident_ids,
        local_incident_titles,
    }
}
