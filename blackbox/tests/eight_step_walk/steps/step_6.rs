//! Step 6: Grace, signed in separately with Application access through
//! Group `staff` sharing and a read Grant through Group `devops`, sees the
//! shared open incidents, creates and edits a note, reads the incidents
//! again, and reads the note's Change history with the exact originating
//! request ids.

use blackbox::reference;
use blackbox::sessions;
use blackbox::shared_database;
use serde_json::json;

use crate::steps::{Deployment, GraceNotes, LocalEvidence};
use crate::world::{World, response_request};

pub fn step_6_grace_writes_edits_and_reads_history(
    world: &mut World,
    _deployment: &Deployment,
    local: &LocalEvidence,
) -> GraceNotes {
    let original_body = format!("shared-before-edit-{}", shared_database::token());
    let updated_body = format!("shared-after-edit-{}", shared_database::token());
    let mut grace_browser = world.at.browser_as(sessions::GRACE);
    let steps = world
        .at
        .sign_in(&mut grace_browser, reference::APPLICATION, "/incidents");
    let last = steps.last().unwrap_or_else(|| panic!("no steps"));
    world
        .audit
        .keep_response(&last.response, "Grace's GET /incidents before writing");
    let incidents = reference::assert_http_incidents(
        &last.response,
        200,
        "Grace's GET /incidents before writing",
    );
    world.assert_no_notes(&incidents, local, "Grace's first read before any note");
    let initial_request = response_request(&last.response);

    let page = world.at.app_url(reference::APPLICATION, "/incidents");
    let notes_url = world.at.app_url(reference::APPLICATION, "/notes");
    let created = grace_browser.fetch_json(
        &page,
        "POST",
        &notes_url,
        &json!({ "incidentId": 1, "body": original_body }),
    );
    world.audit.keep_response(&created, "Grace's POST /notes");
    reference::assert_http_json_response(&created, 201, "Grace's POST /notes");
    let note_id =
        reference::assert_returned_note(&created.json(), &original_body, "Grace's POST /notes");
    let create_request = response_request(&created);

    let update_url = world
        .at
        .app_url(reference::APPLICATION, &format!("/notes/{note_id}"));
    let updated =
        grace_browser.fetch_json(&page, "POST", &update_url, &json!({ "body": updated_body }));
    world
        .audit
        .keep_response(&updated, "Grace's POST /notes/<id>");
    reference::assert_http_json_response(&updated, 200, "Grace's POST /notes/<id>");
    let updated_id =
        reference::assert_returned_note(&updated.json(), &updated_body, "Grace's POST /notes/<id>");
    assert_eq!(updated_id, note_id, "expected the same note updated");
    let update_request = response_request(&updated);

    let after = world
        .at
        .get_json(&mut grace_browser, reference::APPLICATION, "/incidents");
    world
        .audit
        .keep_response(&after, "Grace's GET /incidents after editing");
    let after_incidents =
        reference::assert_http_incidents(&after, 200, "Grace's GET /incidents after editing");
    world.assert_note_on_incident_one(
        &after_incidents,
        note_id,
        &updated_body,
        local,
        "Grace's read after editing",
    );
    let after_text = serde_json::to_string(&after_incidents).unwrap_or_default();
    assert!(
        !after_text.contains(&original_body),
        "expected the edited note's old body absent from the later read, got {after_text}"
    );
    let final_request = response_request(&after);

    let history = world.at.get_json(
        &mut grace_browser,
        reference::APPLICATION,
        &format!("/notes/{note_id}/history"),
    );
    world
        .audit
        .keep_response(&history, "Grace's GET /notes/<id>/history");
    reference::assert_http_json_response(&history, 200, "Grace's GET /notes/<id>/history");
    reference::assert_note_history_with_requests(
        &history.json(),
        sessions::GRACE,
        &original_body,
        &updated_body,
        &create_request,
        &update_request,
        "Grace's note Change history",
    );
    let history_request = response_request(&history);

    GraceNotes {
        initial_request,
        create_request,
        update_request,
        final_request,
        history_request,
        note_id,
        original_body,
        updated_body,
    }
}
