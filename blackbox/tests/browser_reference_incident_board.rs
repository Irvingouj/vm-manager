//! The deployed reference Application's browser page and forms, walked in a
//! real browser over HTTPS with OIDC connected to the harness's
//! installation (`blackbox/CONTRACT.md`, "The reference Application:
//! incident-board").
//!
//! Grace, in `devops`, opens `incident-board`, sees only the shared
//! database's open incidents, adds a note through the visible form with
//! HTML-significant text that must stay literal, reloads, survives a
//! restart, edits the note through its prefilled form, opens its history in
//! a narrow window, and sees the same note in `/incidents` and in the note's
//! Change history. Hedy, in `staff` only, is refused at the platform before
//! the Application page runs.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use blackbox::Response;
use blackbox::browser::Browser as HarnessBrowser;
use blackbox::dashboard::form_body;
use blackbox::firefox::{self, Firefox, no_wider_than};
use blackbox::oidc::Person;
use blackbox::own_database::{OwnDatabase, literal};
use blackbox::reference::{self, assert_http_json_response};
use blackbox::scenario::resource_body;
use blackbox::sdk;
use blackbox::sessions::{ADA, GRACE, ada_administrator, grace, send_tool_version_verified};
use blackbox::shared_database::{SharedDatabase, token};
use blackbox::tool::{Machine, bearer};
use blackbox::walks::{
    Site, authorizations, choose_at_provider, click_to_another_page, on_site, page_json,
    submit_button_of,
};
use serde_json::{Value, json};
use url::Url;

const HEDY: &str = "00u-hedy-1914";
const NARROW: u32 = 320;
const INCIDENT_ONE: &str = "[data-vm-incident=\"1\"]";
const INCIDENT_THREE: &str = "[data-vm-incident=\"3\"]";

struct Setup {
    site: Site,
    db: SharedDatabase,
    suffix: String,
    add_body: String,
    updated_body: String,
}

struct AddedNote {
    id: u64,
    id_text: String,
}

fn note_selector(id_text: &str) -> String {
    format!("{INCIDENT_ONE} [data-vm-note=\"{id_text}\"]")
}

fn application_url(site: &Site, path: &str) -> Url {
    let text = site.application(reference::APPLICATION, path);
    Url::parse(&text).unwrap_or_else(|e| panic!("{text:?} is not a URL: {e}"))
}

fn get_application_json(
    site: &Site,
    browser: &mut HarnessBrowser,
    path: &str,
    context: &str,
) -> Value {
    let url = application_url(site, path);
    let request = browser
        .request("GET", &url)
        .header("accept", "application/json");
    let response = browser.send(&url, &request);
    assert_http_json_response(&response, 200, context);
    response.json()
}

fn submit_application_form(
    site: &Site,
    browser: &mut HarnessBrowser,
    page_url: &Url,
    page_response: &Response,
    path: &str,
    body: &str,
) -> Response {
    let action = application_url(site, path);
    let request = browser.submit_form(page_url, page_response, &action, body);
    browser.send(&action, &request)
}

fn assert_malformed_form_page(response: &Response, context: &str) {
    assert_eq!(
        response.status,
        400,
        "{context}: expected a duplicate form field to be refused with `400`\n{}",
        response.describe()
    );
    let content_type = response.headers_named("content-type");
    assert!(
        content_type
            .iter()
            .any(|value| value.to_ascii_lowercase().starts_with("text/html")),
        "{context}: expected an HTML page, got content type {content_type:?}\n{}",
        response.describe()
    );
    let text = response.text();
    assert!(
        text.to_ascii_lowercase().contains("<html"),
        "{context}: expected a complete HTML page, got {text}"
    );
}

fn incident_notes(listed: &Value, incident_id: u64, context: &str) -> Vec<Value> {
    let incidents = reference::assert_incidents_body(listed, context);
    let incident = incidents
        .iter()
        .find(|incident| incident["id"].as_u64() == Some(incident_id))
        .unwrap_or_else(|| panic!("{context}: expected incident {incident_id} in {listed}"));
    incident["notes"]
        .as_array()
        .unwrap_or_else(|| {
            panic!("{context}: expected incident {incident_id}'s notes an array, got {incident}")
        })
        .clone()
}

fn post_application_json(
    site: &Site,
    browser: &mut HarnessBrowser,
    path: &str,
    body: &Value,
    expected_status: u16,
    context: &str,
) -> Value {
    let url = application_url(site, path);
    let request = browser
        .request("POST", &url)
        .header("accept", "application/json")
        .json(body);
    let response = browser.send(&url, &request);
    assert_http_json_response(&response, expected_status, context);
    response.json()
}

struct SeededNote {
    incident: u64,
    id: u64,
    body: String,
}

fn create_seeded_note(
    site: &Site,
    browser: &mut HarnessBrowser,
    incident: u64,
    body: &str,
    context: &str,
) -> SeededNote {
    let answer = post_application_json(
        site,
        browser,
        "/notes",
        &json!({ "incidentId": incident, "body": body }),
        201,
        context,
    );
    let id = reference::assert_returned_note(&answer, body, context);
    SeededNote {
        incident,
        id,
        body: body.to_owned(),
    }
}

fn deploy_reference_application() -> Setup {
    let hedy = Person::new(HEDY)
        .named("Hedy Lamarr")
        .email("hedy@example.test")
        .in_groups(&["staff"]);
    let site = Site::start_restartable(&[ada_administrator(), grace(), hedy], &[]);

    let db = SharedDatabase::create();
    let admin = site.credential_for(ADA);
    let registered = bearer(&site.at.vm, "/v1/resources", &admin)
        .method("POST")
        .json(&resource_body(reference::RESOURCE, &db, &db.reader))
        .send();
    registered.expect_status(201);
    let granted = bearer(
        &site.at.vm,
        &format!("/v1/resources/{}/grants", reference::RESOURCE),
        &admin,
    )
    .method("POST")
    .json(&json!({ "group": reference::RESOURCE, "access": "read" }))
    .send();
    granted.expect_status(200);

    let project = reference::materialize(&Machine::new());
    let built = match sdk::build(&project.dir) {
        Ok(built) => built,
        Err(problem) => {
            panic!("expected the reference project to build as a deployable Version: {problem}")
        }
    };
    assert_eq!(
        built.name,
        reference::APPLICATION,
        "expected the materialized reference project's name"
    );
    let created = bearer(&site.at.vm, "/v1/applications", &admin)
        .method("POST")
        .json(&json!({
            "name": reference::APPLICATION,
            "description": "The DevOps incident board",
        }))
        .send();
    created.expect_status(201);
    send_tool_version_verified(
        &site.at,
        &admin,
        reference::APPLICATION,
        &sdk::version_body_of(&built),
    )
    .expect_status(201);
    let shared = bearer(
        &site.at.vm,
        &format!("/v1/applications/{}/sharing", reference::APPLICATION),
        &admin,
    )
    .method("POST")
    .json(&json!({ "add": [{ "group": reference::RESOURCE }] }))
    .send();
    shared.expect_status(200);

    let add_body = format!(
        "Check <b>literal</b> & \"quotes\" <img src=x onerror=\"window.__vmInjected=1\"> {}",
        token()
    );
    let suffix = format!(" edited & verified {}", token());
    let updated_body = format!("{add_body}{suffix}");
    Setup {
        site,
        db,
        suffix,
        add_body,
        updated_body,
    }
}

fn open_reference_page_as_grace(setup: &Setup, browser: &mut Firefox) {
    browser.navigate(&setup.site.application(reference::APPLICATION, "/"));
    choose_at_provider(browser, setup.site.provider(), GRACE);
    let landed = browser.wait_for_page("incident-board's page after Grace signs in", |url| {
        on_site(url, &setup.site, reference::APPLICATION)
    });
    assert_eq!(
        landed,
        setup.site.application(reference::APPLICATION, "/"),
        "expected Grace to land on incident-board's `/`\n{}",
        browser.describe()
    );
    assert_eq!(
        browser.status(),
        Some(200),
        "expected the reference page with `200`\n{}",
        browser.describe()
    );
    assert_eq!(
        browser.find_all("h1").len(),
        1,
        "expected the reference page to hold exactly one `<h1>`\n{}",
        browser.describe()
    );
    let initial_text = browser.text();
    for wanted in ["Disk full on db-7", setup.db.row_marker.as_str()] {
        assert!(
            initial_text.contains(wanted),
            "expected the reference page to show the open incident title {wanted:?}\n{}",
            browser.describe()
        );
    }
    for hidden in [
        "Login page slow",
        "Printer on fire",
        "Mail server down",
        "Check the printer queue",
    ] {
        assert!(
            !initial_text.contains(hidden),
            "expected the reference page not to show the closed or local row {hidden:?}\n{}",
            browser.describe()
        );
    }
    assert!(
        browser.find_all("[data-vm-note]").is_empty(),
        "expected the deployed reference page to start with no notes\n{}",
        browser.describe()
    );
    assert_eq!(
        browser.find_all("[data-vm-incident]").len(),
        2,
        "expected exactly the two open incidents as sections\n{}",
        browser.describe()
    );
    let one_section = browser.the(INCIDENT_ONE);
    let three_section = browser.the(INCIDENT_THREE);
    assert!(
        browser.text_of(&one_section).contains("Disk full on db-7"),
        "expected incident 1's section to name its title\n{}",
        browser.describe()
    );
    assert!(
        browser
            .text_of(&three_section)
            .contains(&setup.db.row_marker),
        "expected incident 3's section to name its title\n{}",
        browser.describe()
    );
    assert!(
        browser.find("[data-vm-incident=\"2\"]").is_none(),
        "expected the closed incident absent from the reference page\n{}",
        browser.describe()
    );
}

fn grace_adds_note_reloads_and_restarts(setup: Setup, browser: &mut Firefox) -> (Setup, AddedNote) {
    let Setup {
        site,
        db,
        suffix,
        add_body,
        updated_body,
    } = setup;
    let add_form_css = format!("{INCIDENT_ONE} form[data-vm-form=\"add-note\"]");
    let add_form = browser.the(&add_form_css);
    assert!(
        !browser.find_within(&add_form, "label").is_empty(),
        "expected the add-note form to have a visible label\n{}",
        browser.describe()
    );
    let add_fields =
        browser.find_within(&add_form, "textarea[name=\"body\"], input[name=\"body\"]");
    assert_eq!(
        add_fields.len(),
        1,
        "expected one body field in the add-note form\n{}",
        browser.describe()
    );
    let add_field = add_fields
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("expected the add-note body field"));
    browser.type_into(&add_field, &add_body);
    let add_button = submit_button_of(browser, &add_form_css);
    click_to_another_page(browser, &add_button);

    assert_eq!(
        browser.url(),
        site.application(reference::APPLICATION, "/"),
        "expected a valid add-note submission to land on `/`\n{}",
        browser.describe()
    );
    assert_eq!(
        browser.status(),
        Some(200),
        "expected the page after adding a note with `200`\n{}",
        browser.describe()
    );
    assert_eq!(
        browser.script("return document.contentType;", &[]),
        json!("text/html"),
        "expected the add-note submission to land on an HTML page, not JSON\n{}",
        browser.describe()
    );
    assert_eq!(
        browser.script("return window.__harnessMarked === undefined;", &[]),
        json!(true),
        "expected the add-note submission to load a new document\n{}",
        browser.describe()
    );
    assert_eq!(
        browser.find_all("h1").len(),
        1,
        "expected the page after adding a note to hold exactly one `<h1>`\n{}",
        browser.describe()
    );
    let one_section = browser.the(INCIDENT_ONE);
    let notes = browser.find_within(&one_section, "[data-vm-note]");
    assert_eq!(
        notes.len(),
        1,
        "expected the added note in incident 1's section only\n{}",
        browser.describe()
    );
    let note = notes
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("expected the added note article"));
    let note_id_text = browser.attribute(&note, "data-vm-note").unwrap_or_else(|| {
        panic!(
            "expected the note's `data-vm-note` id\n{}",
            browser.describe()
        )
    });
    let note_id: u64 = note_id_text.parse().unwrap_or_else(|_| {
        panic!(
            "expected a numeric note id, got {note_id_text:?}\n{}",
            browser.describe()
        )
    });
    assert!(note_id > 0, "expected a positive note id, got {note_id}");
    assert!(
        browser.text_of(&note).contains(&add_body),
        "expected the note article to show the note body\n{}",
        browser.describe()
    );
    let authors = browser.find_within(&note, "[data-vm-note-author]");
    assert_eq!(
        authors.len(),
        1,
        "expected one author element under the note\n{}",
        browser.describe()
    );
    assert_eq!(
        browser.text_of(&authors[0]).trim(),
        GRACE,
        "expected the note's author to be Grace\n{}",
        browser.describe()
    );
    let three_section = browser.the(INCIDENT_THREE);
    assert!(
        browser
            .find_within(&three_section, "[data-vm-note]")
            .is_empty(),
        "expected the note only under incident 1\n{}",
        browser.describe()
    );

    // The note body holds HTML-significant text: it shows as literal text,
    // injects no element and runs no script.
    assert!(
        browser.text().contains(&add_body),
        "expected the note's HTML-significant body as literal rendered text\n{}",
        browser.describe()
    );
    let source = browser.source();
    assert!(
        !source.contains("<img src=x") && !source.contains("<b>literal</b>"),
        "expected the page's HTML not to contain raw tags from the note body\n{source}"
    );
    assert_eq!(
        browser.script("return window.__vmInjected === true;", &[]),
        json!(false),
        "expected no script from the note body to run\n{}",
        browser.describe()
    );
    assert!(
        browser.find("img[src=\"x\"]").is_none(),
        "expected the note body not to inject an image element\n{}",
        browser.describe()
    );
    assert_eq!(
        browser.script(
            "return Array.from(document.querySelectorAll('b')).some((e) => e.textContent === 'literal');",
            &[],
        ),
        json!(false),
        "expected the note body not to inject a `<b>` element\n{}",
        browser.describe()
    );

    // A reload shows the persisted note and author.
    browser.navigate(&site.application(reference::APPLICATION, "/"));
    assert_eq!(
        browser.status(),
        Some(200),
        "expected the reloaded reference page with `200`\n{}",
        browser.describe()
    );
    let reloaded = browser.the(&note_selector(&note_id_text));
    assert!(
        browser.text_of(&reloaded).contains(&add_body),
        "expected the reloaded page to show the persisted note\n{}",
        browser.describe()
    );
    let reloaded_author = browser.the(&format!(
        "{} [data-vm-note-author]",
        note_selector(&note_id_text)
    ));
    assert_eq!(
        browser.text_of(&reloaded_author).trim(),
        GRACE,
        "expected the reloaded page to show Grace as the note's author\n{}",
        browser.describe()
    );

    // A restart of the installation keeps the browser session and the note.
    let asked = authorizations(site.provider());
    let site = site.restarted();
    browser.navigate(&site.application(reference::APPLICATION, "/"));
    assert_eq!(
        browser.status(),
        Some(200),
        "expected the note's page after the installation restarts\n{}",
        browser.describe()
    );
    assert_eq!(
        authorizations(site.provider()),
        asked,
        "expected the existing browser session to need no provider authorization after the restart\n{}",
        browser.describe()
    );
    let after_restart = browser.the(&note_selector(&note_id_text));
    assert!(
        browser.text_of(&after_restart).contains(&add_body),
        "expected the persisted note after the installation restarts\n{}",
        browser.describe()
    );

    let added = AddedNote {
        id: note_id,
        id_text: note_id_text,
    };
    (
        Setup {
            site,
            db,
            suffix,
            add_body,
            updated_body,
        },
        added,
    )
}

fn grace_edits_note_views_history_and_narrows(
    setup: &Setup,
    browser: &mut Firefox,
    added: &AddedNote,
) {
    let note_css = note_selector(&added.id_text);
    // Edit through the note's prefilled form.
    let edit_form_css = format!("{note_css} form[data-vm-form=\"edit-note\"]");
    let edit_form = browser.the(&edit_form_css);
    assert!(
        !browser.find_within(&edit_form, "label").is_empty(),
        "expected the edit-note form to have a visible label\n{}",
        browser.describe()
    );
    let edit_fields =
        browser.find_within(&edit_form, "textarea[name=\"body\"], input[name=\"body\"]");
    assert_eq!(
        edit_fields.len(),
        1,
        "expected one body field in the edit-note form\n{}",
        browser.describe()
    );
    let edit_field = edit_fields
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("expected the edit-note body field"));
    let edit_field_selector =
        format!("{edit_form_css} textarea[name=\"body\"], {edit_form_css} input[name=\"body\"]");
    let prefilled = browser.script(
        "const f = document.querySelector(arguments[0]); return f ? f.value : null;",
        &[json!(edit_field_selector)],
    );
    assert_eq!(
        prefilled,
        json!(setup.add_body),
        "expected the edit-note field prefilled with the current body\n{}",
        browser.describe()
    );
    browser.click(&edit_field);
    browser.press_key('\u{E010}');
    browser.type_into(&edit_field, &setup.suffix);
    let typed = browser.script(
        "const f = document.querySelector(arguments[0]); return f ? f.value : null;",
        &[json!(edit_field_selector)],
    );
    assert_eq!(
        typed,
        json!(setup.updated_body),
        "the harness's own check: expected the edit-note field to hold the appended body\n{}",
        browser.describe()
    );
    let edit_button = submit_button_of(browser, &edit_form_css);
    click_to_another_page(browser, &edit_button);

    assert_eq!(
        browser.url(),
        setup.site.application(reference::APPLICATION, "/"),
        "expected a valid edit-note submission to land on `/`\n{}",
        browser.describe()
    );
    assert_eq!(
        browser.status(),
        Some(200),
        "expected the page after editing a note with `200`\n{}",
        browser.describe()
    );
    assert_eq!(
        browser.script("return document.contentType;", &[]),
        json!("text/html"),
        "expected the edit-note submission to land on an HTML page, not JSON\n{}",
        browser.describe()
    );
    assert_eq!(
        browser.script("return window.__harnessMarked === undefined;", &[]),
        json!(true),
        "expected the edit-note submission to load a new document\n{}",
        browser.describe()
    );
    assert_eq!(
        browser.find_all("h1").len(),
        1,
        "expected the page after editing to hold exactly one `<h1>`\n{}",
        browser.describe()
    );
    let one_section = browser.the(INCIDENT_ONE);
    let edited_notes = browser.find_within(
        &one_section,
        &format!("[data-vm-note=\"{}\"]", added.id_text),
    );
    assert_eq!(
        edited_notes.len(),
        1,
        "expected the edited note to keep the same `data-vm-note` id\n{}",
        browser.describe()
    );
    let edited_note = edited_notes
        .into_iter()
        .next()
        .unwrap_or_else(|| panic!("expected the edited note article"));
    assert_eq!(
        browser.attribute(&edited_note, "data-vm-note").as_deref(),
        Some(added.id_text.as_str()),
        "expected the note id to remain the same after editing\n{}",
        browser.describe()
    );
    assert!(
        browser.text_of(&edited_note).contains(&setup.updated_body),
        "expected the edited note to show the updated body\n{}",
        browser.describe()
    );
    let edited_author = browser.the(&format!("{note_css} [data-vm-note-author]"));
    assert_eq!(
        browser.text_of(&edited_author).trim(),
        GRACE,
        "expected the edited note's author to be Grace\n{}",
        browser.describe()
    );

    let details_css = format!("{note_css} details[data-vm-history]");
    let details = browser.the(&details_css);
    let summaries = browser.find_within(&details, "summary");
    assert_eq!(
        summaries.len(),
        1,
        "expected the note history details to have one summary\n{}",
        browser.describe()
    );
    if browser.attribute(&details, "open").is_none() {
        browser.click(&summaries[0]);
    }
    let history_text = browser.text_of(&details);
    let history_lower = history_text.to_lowercase();
    assert!(
        history_lower.contains("insert") && history_lower.contains("update"),
        "expected the note history to show the insert and the update\n{history_text}\n{}",
        browser.describe()
    );
    for wanted in [GRACE, setup.add_body.as_str(), setup.updated_body.as_str()] {
        assert!(
            history_text.contains(wanted),
            "expected the note history to show {wanted:?}\n{history_text}\n{}",
            browser.describe()
        );
    }
    assert_eq!(
        browser.script("return window.__vmInjected === true;", &[]),
        json!(false),
        "expected no script from the note or its history to run\n{}",
        browser.describe()
    );
    assert!(
        browser.find("img[src=\"x\"]").is_none(),
        "expected the note or its history not to inject an image element\n{}",
        browser.describe()
    );
    assert!(
        !browser.source().contains("<img src=x"),
        "expected the rendered page source not to hold raw tags from the note body"
    );

    // With the note and its open history rendered, the page fits 320 CSS
    // pixels with no horizontal overflow.
    browser.narrow(NARROW);
    if let Err(problem) = no_wider_than(browser, u64::from(NARROW)) {
        panic!(
            "incident-board's page with a note and its open history: {problem}\n{}",
            browser.describe()
        );
    }
}

fn grace_reads_observable_api(setup: &Setup, browser: &mut Firefox, added: &AddedNote) {
    // The note appears in `/incidents` and has its two changes in history.
    browser.navigate(&setup.site.application(reference::APPLICATION, "/incidents"));
    assert_eq!(
        browser.status(),
        Some(200),
        "expected `/incidents` with `200`\n{}",
        browser.describe()
    );
    let listed = page_json(browser);
    let incidents = reference::assert_incidents_body(&listed, "deployed GET /incidents");
    let ids: Vec<u64> = incidents
        .iter()
        .filter_map(|incident| incident["id"].as_u64())
        .collect();
    assert_eq!(
        ids,
        [1, 3],
        "expected the deployed shared database's open incidents only, got {listed}"
    );
    let incident_one = incidents
        .iter()
        .find(|incident| incident["id"].as_u64() == Some(1))
        .unwrap_or_else(|| panic!("expected incident 1 in {listed}"));
    let incident_three = incidents
        .iter()
        .find(|incident| incident["id"].as_u64() == Some(3))
        .unwrap_or_else(|| panic!("expected incident 3 in {listed}"));
    assert_eq!(
        incident_one["notes"],
        json!([{ "id": added.id, "body": setup.updated_body }]),
        "expected incident 1 to hold exactly the edited note, got {incident_one}"
    );
    assert_eq!(
        incident_three["notes"],
        json!([]),
        "expected incident 3 to hold no notes, got {incident_three}"
    );
    let listed_text = listed.to_string();
    for hidden in [
        "Login page slow",
        "Printer on fire",
        "Mail server down",
        "Check the printer queue",
    ] {
        assert!(
            !listed_text.contains(hidden),
            "expected `/incidents` not to show the closed or local row {hidden:?}, got {listed}"
        );
    }

    browser.navigate(&setup.site.application(
        reference::APPLICATION,
        &format!("/notes/{}/history", added.id),
    ));
    assert_eq!(
        browser.status(),
        Some(200),
        "expected the note history route with `200`\n{}",
        browser.describe()
    );
    let history = page_json(browser);
    reference::assert_note_history(
        &history,
        GRACE,
        &setup.add_body,
        &setup.updated_body,
        "deployed note Change history",
    );
    assert!(
        !history.to_string().contains("Check the printer queue"),
        "expected no local note row in the deployed note's history, got {history}"
    );
}

fn grace_sees_unknown_author_after_outside_body_change(
    setup: &Setup,
    browser: &mut Firefox,
    added: &AddedNote,
) {
    let changed_body = format!("changed outside capture {}", token());
    let own = OwnDatabase::find(setup.site.at.vm.platform(), reference::APPLICATION)
        .unwrap_or_else(|| panic!("expected incident-board's own database"));
    own.superuser().batch(&format!(
        "BEGIN;
         ALTER TABLE public.notes DISABLE TRIGGER USER;
         UPDATE public.notes SET body = {} WHERE id = {};
         ALTER TABLE public.notes ENABLE TRIGGER USER;
         COMMIT;",
        literal(&changed_body),
        added.id
    ));
    assert_eq!(
        own.superuser().value(&format!(
            "SELECT body FROM public.notes WHERE id = {}",
            added.id
        )),
        Some(changed_body.clone()),
        "expected the outside update to land in the note's current row"
    );
    assert_eq!(
        own.superuser()
            .value(
                "SELECT count(*) FROM pg_trigger
                  WHERE tgrelid = 'public.notes'::regclass
                    AND NOT tgisinternal
                    AND tgenabled = 'D'"
            )
            .as_deref(),
        Some("0"),
        "expected the note table's capture triggers to be restored"
    );

    browser.navigate(&setup.site.application(reference::APPLICATION, "/incidents"));
    assert_eq!(
        browser.status(),
        Some(200),
        "expected `/incidents` after the outside body change with `200`\n{}",
        browser.describe()
    );
    let listed = page_json(browser);
    assert_eq!(
        incident_notes(&listed, 1, "after the outside body change"),
        vec![json!({ "id": added.id, "body": changed_body })],
        "expected `/incidents` to show the note's changed current body, got {listed}"
    );

    browser.navigate(&setup.site.application(
        reference::APPLICATION,
        &format!("/notes/{}/history", added.id),
    ));
    assert_eq!(
        browser.status(),
        Some(200),
        "expected the note history route after the outside body change with `200`\n{}",
        browser.describe()
    );
    let history = page_json(browser);
    reference::assert_note_history(
        &history,
        GRACE,
        &setup.add_body,
        &setup.updated_body,
        "the note's history after the outside body change",
    );

    browser.navigate(&setup.site.application(reference::APPLICATION, "/"));
    assert_eq!(
        browser.status(),
        Some(200),
        "expected the reference page after the outside body change with `200`\n{}",
        browser.describe()
    );
    let note = browser.the(&note_selector(&added.id_text));
    assert!(
        browser.text_of(&note).contains(&changed_body),
        "expected the reference page to show the note's changed current body\n{}",
        browser.describe()
    );
    let author = browser.the(&format!(
        "{} [data-vm-note-author]",
        note_selector(&added.id_text)
    ));
    let author_text = browser.text_of(&author);
    assert_eq!(
        author_text.trim(),
        "Unknown",
        "expected a current body that differs from the newest recorded change to show `Unknown` as the note's author, got {author_text:?}\n{}",
        browser.describe()
    );
    assert!(
        !author_text.contains(GRACE),
        "expected the mismatching note not to name the old author {GRACE:?}, got {author_text:?}\n{}",
        browser.describe()
    );
}

fn hedy_is_refused_before_the_page_runs(setup: &Setup) {
    // Hedy is in `staff` only: the Application is not shared with her, so
    // the platform refuses her before the reference page or its code runs.
    let mut hedy_browser = setup.site.browser(&[reference::APPLICATION]);
    hedy_browser.navigate(&setup.site.application(reference::APPLICATION, "/"));
    choose_at_provider(&mut hedy_browser, setup.site.provider(), HEDY);
    let landed = hedy_browser.wait_for_page("the platform's refusal for Hedy", |url| {
        on_site(url, &setup.site, reference::APPLICATION)
    });
    assert_eq!(
        landed,
        setup.site.application(reference::APPLICATION, "/"),
        "expected Hedy to land on the Application address with the platform's refusal\n{}",
        hedy_browser.describe()
    );
    assert_eq!(
        hedy_browser.status(),
        Some(403),
        "expected the platform's `403` refusal for Hedy\n{}",
        hedy_browser.describe()
    );
    let said = hedy_browser.text();
    assert!(
        said.contains(reference::APPLICATION) && said.to_lowercase().contains("not shared"),
        "expected the refusal to name the Application and say it is not shared\n{}",
        hedy_browser.describe()
    );
    for hidden in [
        "Disk full on db-7",
        setup.db.row_marker.as_str(),
        "Login page slow",
        "Printer on fire",
        "Mail server down",
        "Check the printer queue",
        setup.add_body.as_str(),
        setup.updated_body.as_str(),
        GRACE,
    ] {
        assert!(
            !said.contains(hidden),
            "expected Hedy's refusal not to disclose {hidden:?}\n{}",
            hedy_browser.describe()
        );
    }
    assert!(
        hedy_browser.find("[data-vm-incident]").is_none()
            && hedy_browser.find("[data-vm-note]").is_none()
            && hedy_browser.find("[data-vm-history]").is_none(),
        "expected Hedy not to reach the reference page's incident, note or history elements\n{}",
        hedy_browser.describe()
    );
    let record = setup
        .site
        .at
        .vm
        .wait_for_record("Hedy's not-shared request record", |record| {
            record["event"] == "request"
                && record["application"] == json!(reference::APPLICATION)
                && record["user"] == json!(HEDY)
                && record["status"] == json!(403)
        });
    let request_id = record["request"]
        .as_str()
        .unwrap_or_else(|| panic!("expected Hedy's request id in {record}"));
    setup
        .site
        .at
        .vm
        .records_of_id(request_id)
        .assert_no_application_code_ran();
}

#[test]
fn the_deployed_reference_incident_board_serves_a_safe_editable_page_and_refuses_an_unshared_user()
{
    firefox::required();
    let setup = deploy_reference_application();
    let mut browser = setup.site.browser(&[reference::APPLICATION]);
    open_reference_page_as_grace(&setup, &mut browser);
    let (setup, added) = grace_adds_note_reloads_and_restarts(setup, &mut browser);
    grace_edits_note_views_history_and_narrows(&setup, &mut browser, &added);
    grace_reads_observable_api(&setup, &mut browser, &added);
    grace_sees_unknown_author_after_outside_body_change(&setup, &mut browser, &added);
    drop(browser);
    hedy_is_refused_before_the_page_runs(&setup);
}

#[test]
fn duplicate_form_fields_are_refused_before_writing() {
    let setup = deploy_reference_application();
    let mut browser = setup.site.at.browser_as(GRACE);
    let steps = browser.navigate(&application_url(&setup.site, "/"));
    let page = steps
        .last()
        .unwrap_or_else(|| panic!("expected Grace's navigation to the reference page"));
    assert_eq!(
        page.response.status,
        200,
        "expected Grace's reference page with `200`\n{}",
        page.response.describe()
    );
    let page_url = page.url.clone();
    let page_response = page.response.clone();

    let original_body = format!("original note {}", token());
    let added = submit_application_form(
        &setup.site,
        &mut browser,
        &page_url,
        &page_response,
        "/board/notes",
        &form_body(&[("incidentId", "1"), ("body", &original_body)]),
    );
    assert_eq!(
        added.status,
        303,
        "expected a valid add-note form submission to answer `303`\n{}",
        added.describe()
    );
    let before_incidents = get_application_json(
        &setup.site,
        &mut browser,
        "/incidents",
        "the notes before the duplicate form fields",
    );
    let before_incident_one =
        incident_notes(&before_incidents, 1, "before the duplicate form fields");
    assert_eq!(
        before_incident_one.len(),
        1,
        "expected the valid form to add one note, got {before_incidents}"
    );
    assert_eq!(
        before_incident_one[0]["body"],
        json!(original_body),
        "expected the valid form's note body, got {before_incidents}"
    );
    let note_id = before_incident_one[0]["id"]
        .as_u64()
        .unwrap_or_else(|| panic!("expected the added note's id, got {before_incidents}"));
    let history_path = format!("/notes/{note_id}/history");
    let before_history = get_application_json(
        &setup.site,
        &mut browser,
        &history_path,
        "the history before duplicates",
    );
    let changes = before_history
        .as_array()
        .unwrap_or_else(|| panic!("expected the history as an array, got {before_history}"));
    assert_eq!(
        changes.len(),
        1,
        "expected the note's insert change before duplicates, got {before_history}"
    );

    for (context, path, body) in [
        (
            "a duplicated note body on add",
            "/board/notes",
            form_body(&[("incidentId", "1"), ("body", "first"), ("body", "second")]),
        ),
        (
            "a duplicated incident id on add",
            "/board/notes",
            form_body(&[("incidentId", "1"), ("incidentId", "3"), ("body", "x")]),
        ),
        (
            "a duplicated note body on edit",
            &format!("/board/notes/{note_id}"),
            form_body(&[("body", "one"), ("body", "two")]),
        ),
    ] {
        let response = submit_application_form(
            &setup.site,
            &mut browser,
            &page_url,
            &page_response,
            path,
            &body,
        );
        assert_malformed_form_page(&response, context);
        let incidents = get_application_json(&setup.site, &mut browser, "/incidents", context);
        assert_eq!(
            incidents, before_incidents,
            "{context}: expected the refused form to change no note"
        );
        let history = get_application_json(&setup.site, &mut browser, &history_path, context);
        assert_eq!(
            history, before_history,
            "{context}: expected the refused form to change no note history"
        );
    }
}

/// The notes seeded for the bounded board test, the browser that seeded
/// them (used again for the JSON routes), and the long note's history bodies.
struct SeededBoard {
    seeder: HarnessBrowser,
    seeded: Vec<SeededNote>,
    history_note_id: u64,
    history_bodies: Vec<String>,
}

/// Grace's browser on the bounded board page and that page request's id.
struct BoundedBoardPage {
    browser: Firefox,
    page_request_id: String,
}

fn seed_board_notes(setup: &Setup) -> SeededBoard {
    // Seed through the Application's real JSON routes with an OIDC-signed
    // browser. Incident 3's notes are created first, so note id order alone
    // would put them ahead of incident 1's; the page must order incident
    // then note id.
    let seed_started = Instant::now();
    let mut seeder = setup.site.at.browser_as(GRACE);
    let landing = seeder.navigate(&application_url(&setup.site, "/incidents"));
    let landed = landing
        .last()
        .unwrap_or_else(|| panic!("expected the seeding browser to land on /incidents"));
    assert_eq!(
        landed.url,
        application_url(&setup.site, "/incidents"),
        "expected the seeding browser to sign in and land on /incidents\n{}",
        landed.response.describe()
    );
    assert_http_json_response(
        &landed.response,
        200,
        "the seeding browser's sign-in to incident-board",
    );

    let seed_token = token();
    let mut seeded: Vec<SeededNote> = Vec::with_capacity(101);
    for index in 0..50 {
        let body = format!("incident 3 note {index:02} {seed_token}");
        let note = create_seeded_note(
            &setup.site,
            &mut seeder,
            3,
            &body,
            "creating an incident 3 note",
        );
        seeded.push(note);
    }
    for index in 0..51 {
        let body = format!("incident 1 note {index:02} {seed_token}");
        let note = create_seeded_note(
            &setup.site,
            &mut seeder,
            1,
            &body,
            "creating an incident 1 note",
        );
        seeded.push(note);
    }
    assert_eq!(seeded.len(), 101, "expected 101 seeded notes");
    assert_eq!(
        seeded.iter().filter(|note| note.incident == 1).count(),
        51,
        "expected 51 seeded notes on incident 1"
    );
    assert_eq!(
        seeded.iter().filter(|note| note.incident == 3).count(),
        50,
        "expected 50 seeded notes on incident 3"
    );

    let history_note_id = seeded
        .iter()
        .find(|note| note.incident == 1)
        .unwrap_or_else(|| panic!("expected an incident 1 note to hold the long history"))
        .id;
    let initial_history_body = seeded
        .iter()
        .find(|note| note.id == history_note_id)
        .unwrap_or_else(|| panic!("expected the history note among the seeded notes"))
        .body
        .clone();
    let mut history_bodies = vec![initial_history_body];
    for step in 1..=11 {
        let body = format!("incident 1 note history edit {step:02} {seed_token}");
        let updated = post_application_json(
            &setup.site,
            &mut seeder,
            &format!("/notes/{history_note_id}"),
            &json!({ "body": body.as_str() }),
            200,
            "updating the note with more than ten changes",
        );
        assert_eq!(
            updated["id"],
            json!(history_note_id),
            "expected the updated note to keep its id, got {updated}"
        );
        assert_eq!(
            updated["body"],
            json!(body),
            "expected the updated note body, got {updated}"
        );
        history_bodies.push(body.clone());
        let note = seeded
            .iter_mut()
            .find(|note| note.id == history_note_id)
            .unwrap_or_else(|| panic!("expected the history note among the seeded notes"));
        note.body = body;
    }
    assert_eq!(
        history_bodies.len(),
        12,
        "expected the history note to have an insert and eleven updates"
    );
    let seed_duration = seed_started.elapsed();
    eprintln!(
        "reference-board bounds seed: 101 notes (51 incident 1, 50 incident 3) and 11 updates in {seed_duration:?}"
    );
    SeededBoard {
        seeder,
        seeded,
        history_note_id,
        history_bodies,
    }
}

fn open_bounded_board_page(setup: &Setup) -> BoundedBoardPage {
    // Load the real rendered board as Grace in Firefox.
    let page_started = Instant::now();
    let mut browser = setup.site.browser(&[reference::APPLICATION]);
    browser.navigate(&setup.site.application(reference::APPLICATION, "/"));
    choose_at_provider(&mut browser, setup.site.provider(), GRACE);
    let landed = browser.wait_for_page("incident-board's page after Grace signs in", |url| {
        on_site(url, &setup.site, reference::APPLICATION)
    });
    assert_eq!(
        landed,
        setup.site.application(reference::APPLICATION, "/"),
        "expected Grace to land on incident-board's `/`\n{}",
        browser.describe()
    );
    assert_eq!(
        browser.status(),
        Some(200),
        "expected the bounded board with `200`\n{}",
        browser.describe()
    );
    assert_eq!(
        browser.script("return document.contentType;", &[]),
        json!("text/html"),
        "expected the bounded board to be an HTML page\n{}",
        browser.describe()
    );

    // Identify this page request from the program's `request` record.
    let page_record =
        setup
            .site
            .at
            .vm
            .wait_for_record("the incident-board page request record", |record| {
                record["event"] == "request"
                    && record["application"] == json!(reference::APPLICATION)
                    && record["method"] == json!("GET")
                    && record["path"] == json!("/")
                    && record["user"] == json!(GRACE)
                    && record["status"] == json!(200)
            });
    let page_request_id = page_record["request"]
        .as_str()
        .unwrap_or_else(|| panic!("expected the page request id in {page_record}"))
        .to_owned();
    let page_duration = page_started.elapsed();
    eprintln!("reference-board bounds page: loaded request {page_request_id} in {page_duration:?}");
    BoundedBoardPage {
        browser,
        page_request_id,
    }
}

fn assert_bounded_board_notes(browser: &mut Firefox, seeded: &[SeededNote]) {
    let mut ordered: Vec<&SeededNote> = seeded.iter().collect();
    ordered.sort_by_key(|note| (note.incident, note.id));
    assert_eq!(ordered.len(), 101, "expected 101 notes in page order");
    let displayed = &ordered[..100];
    let omitted = ordered[100];
    assert_eq!(
        omitted.incident, 3,
        "expected the omitted 101st note to be incident 3's last note"
    );

    // Exactly 100 notes shown, in incident then note id order; the 101st is omitted.
    let shown = browser.script(
        r#"return Array.from(document.querySelectorAll('[data-vm-note]')).map((note) => {
            const section = note.closest('[data-vm-incident]');
            return {
                incident: section ? Number(section.getAttribute('data-vm-incident')) : null,
                id: Number(note.getAttribute('data-vm-note')),
                text: note.innerText
            };
        });"#,
        &[],
    );
    let shown = shown
        .as_array()
        .unwrap_or_else(|| panic!("expected the page's shown notes as an array, got {shown}"));
    assert_eq!(
        shown.len(),
        100,
        "expected exactly 100 displayed notes, got {}\n{}",
        shown.len(),
        browser.describe()
    );
    for (index, expected) in displayed.iter().enumerate() {
        let item = shown
            .get(index)
            .unwrap_or_else(|| panic!("expected a displayed note at index {index}"));
        assert_eq!(
            item["incident"].as_u64(),
            Some(expected.incident),
            "expected note {index} to be on incident {}, got {item}",
            expected.incident
        );
        assert_eq!(
            item["id"].as_u64(),
            Some(expected.id),
            "expected note {index} to be note {}, got {item}",
            expected.id
        );
        let visible = item["text"].as_str().unwrap_or_default();
        assert!(
            visible.contains(&expected.body),
            "expected displayed note {} on incident {} to show its body {:?}, got {visible:?}",
            expected.id,
            expected.incident,
            expected.body
        );
    }
    assert_eq!(
        browser
            .find_all(&format!("{INCIDENT_ONE} [data-vm-note]"))
            .len(),
        51,
        "expected all 51 incident 1 notes shown\n{}",
        browser.describe()
    );
    assert_eq!(
        browser
            .find_all(&format!("{INCIDENT_THREE} [data-vm-note]"))
            .len(),
        49,
        "expected 49 of incident 3's 50 notes shown\n{}",
        browser.describe()
    );
    let omitted_selector = format!("[data-vm-note=\"{}\"]", omitted.id);
    assert!(
        browser.find(&omitted_selector).is_none(),
        "expected the omitted 101st note {} absent from the DOM\n{}",
        omitted.id,
        browser.describe()
    );
    let page_text = browser.text();
    assert!(
        !page_text.contains(&omitted.body),
        "expected the omitted 101st note's body absent from the rendered page\n{}",
        browser.describe()
    );
    assert!(
        !browser.source().contains(&omitted.body),
        "expected the omitted 101st note not to reach the page source"
    );
    assert!(
        page_text
            .to_lowercase()
            .contains("further notes are omitted"),
        "expected the rendered page to disclose that further notes are omitted\n--- page text ---\n{page_text}"
    );
}

fn assert_long_note_history(
    browser: &mut Firefox,
    history_note_id: u64,
    history_bodies: &[String],
) {
    // The long note shows its 10 newest changes newest first, discloses
    // older changes omitted, and attributes its author to Grace.
    let history_note_css = note_selector(&history_note_id.to_string());
    let author = browser.the(&format!("{history_note_css} [data-vm-note-author]"));
    let author_text = browser.text_of(&author);
    assert_eq!(
        author_text.trim(),
        GRACE,
        "expected the edited note's author to be Grace\n{}",
        browser.describe()
    );
    assert_ne!(
        author_text.trim(),
        "Unknown",
        "expected the edited note's author not to be Unknown\n{}",
        browser.describe()
    );
    let history_note = browser.the(&history_note_css);
    assert!(
        browser.text_of(&history_note).contains(
            history_bodies
                .last()
                .unwrap_or_else(|| panic!("expected a newest history body"))
        ),
        "expected the edited note to show its newest body\n{}",
        browser.describe()
    );
    let details_selector = format!("{history_note_css} details[data-vm-history]");
    let details = browser.the(&details_selector);
    let summaries = browser.find_within(&details, "summary");
    assert_eq!(
        summaries.len(),
        1,
        "expected the note history details to have one summary\n{}",
        browser.describe()
    );
    if browser.attribute(&details, "open").is_none() {
        browser.click(&summaries[0]);
    }
    browser.wait_for("the note history details to open", Duration::from_secs(10), |browser| {
        browser
            .script(
                "const d = document.querySelector(arguments[0]); return d ? d.open === true : false;",
                &[json!(details_selector)],
            )
            .as_bool()
            .filter(|open| *open)
    });
    let history_items = browser.script(
        "const d = document.querySelector(arguments[0]); return d ? Array.from(d.querySelectorAll('li')).map((item) => item.innerText) : null;",
        &[json!(details_selector)],
    );
    let history_items = history_items
        .as_array()
        .unwrap_or_else(|| panic!("expected the opened note history items, got {history_items}"));
    assert_eq!(
        history_items.len(),
        10,
        "expected at most the 10 newest changes rendered for the long note, got {}\n{}",
        history_items.len(),
        browser.describe()
    );
    for (index, item) in history_items.iter().enumerate() {
        let text = item.as_str().unwrap_or_default();
        let newest = &history_bodies[11 - index];
        let previous = &history_bodies[10 - index];
        assert!(
            text.contains(newest),
            "expected history item {index} to show the new body {newest:?}, got {text:?}"
        );
        assert!(
            text.contains(previous),
            "expected history item {index} to show the previous body {previous:?}, got {text:?}"
        );
    }
    let history_text = history_items
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        !history_text.to_lowercase().contains("insert"),
        "expected the oldest insert change to be omitted from the rendered history, got {history_text:?}"
    );
    assert!(
        !history_text.contains(&history_bodies[0]),
        "expected the oldest body only in an omitted change not to show in the rendered history, got {history_text:?}"
    );
    let open_text = browser.text();
    assert!(
        open_text
            .to_lowercase()
            .contains("older changes are omitted"),
        "expected the opened history to disclose that older changes are omitted\n--- page text ---\n{open_text}"
    );
    assert!(
        !open_text.contains(&history_bodies[0]),
        "expected the omitted oldest change's body absent from the rendered page, got it in\n{open_text}"
    );
}

fn assert_page_operation_log(setup: &Setup, page_request_id: &str) {
    // The Operation log attributes exactly 100 own-database `history` reads
    // to this page request: one per displayed note, one row each except
    // the long note's sentinel-bounded 11 rows; none for the omitted note.
    let admin = setup.site.credential_for(ADA);
    let log_response = bearer(
        &setup.site.at.vm,
        &format!(
            "/v1/operation-log?application={}&limit=1000",
            reference::APPLICATION
        ),
        &admin,
    )
    .send();
    assert_eq!(
        log_response.status,
        200,
        "expected Ada to read the Operation log with `200`\n{}",
        log_response.describe()
    );
    let log = log_response.json();
    assert!(
        log["earlier"].is_null(),
        "expected one Operation log page to hold the whole incident-board log: {log}"
    );
    let entries = log["entries"]
        .as_array()
        .unwrap_or_else(|| panic!("expected Operation log entries an array, got {log}"));
    let page_entries: Vec<&Value> = entries
        .iter()
        .filter(|entry| entry["request"].as_str() == Some(page_request_id))
        .collect();
    assert_eq!(
        page_entries.len(),
        102,
        "expected the page request to log one shared read, one own notes read and 100 history reads, got {}:\n{}",
        page_entries.len(),
        page_entries
            .iter()
            .map(|entry| entry.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    );
    let history_entries: Vec<&Value> = entries
        .iter()
        .filter(|entry| entry["operation"].as_str() == Some("history"))
        .collect();
    assert_eq!(
        history_entries.len(),
        100,
        "expected exactly 100 history operations in the whole Operation log, got {}:\n{}",
        history_entries.len(),
        history_entries
            .iter()
            .map(|entry| entry.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    );
    for entry in &history_entries {
        assert_eq!(
            entry["request"].as_str(),
            Some(page_request_id),
            "expected the history read attributed to the page request {page_request_id:?}, got {entry}"
        );
        assert_eq!(
            entry["operation"],
            json!("history"),
            "expected operation `history`, got {entry}"
        );
        assert!(
            entry["resource"].is_null(),
            "expected `resource` null for an own-database read, got {entry}"
        );
        assert_eq!(
            entry["own_database"],
            json!(true),
            "expected `own_database` true, got {entry}"
        );
        assert_eq!(
            entry["actor"],
            json!("user"),
            "expected `actor` user, got {entry}"
        );
        assert_eq!(
            entry["user"],
            json!(GRACE),
            "expected the read attributed to Grace, got {entry}"
        );
        assert_eq!(
            entry["application"],
            json!(reference::APPLICATION),
            "expected the read attributed to incident-board, got {entry}"
        );
        assert_eq!(
            entry["outcome"],
            json!("allowed"),
            "expected an allowed history read, got {entry}"
        );
        assert!(
            entry["reason"].is_null() && entry["error"].is_null(),
            "expected no refusal reason or error on an allowed history read, got {entry}"
        );
        assert_eq!(
            entry["statement"],
            json!("history \"public\".\"notes\""),
            "expected the history statement of the notes table, got {entry}"
        );
    }
    let mut rows: Vec<u64> = history_entries
        .iter()
        .map(|entry| {
            entry["rows"].as_u64().unwrap_or_else(|| {
                panic!("expected the history read's number of rows, got {entry}")
            })
        })
        .collect();
    rows.sort_unstable();
    let mut expected_rows = vec![1_u64; 99];
    expected_rows.push(11);
    assert_eq!(
        rows, expected_rows,
        "expected one row for each of the 99 single-change notes and 11 rows (10 + sentinel) for the long note, proving the omitted 101st note got no history read"
    );
}

fn assert_json_routes_unchanged(
    setup: &Setup,
    seeder: &mut HarnessBrowser,
    seeded: &[SeededNote],
    history_note_id: u64,
    history_bodies: &[String],
) {
    // The JSON routes remain unbounded: all 101 notes and all 12 changes.
    let listed = get_application_json(
        &setup.site,
        seeder,
        "/incidents",
        "GET /incidents after seeding 101 notes",
    );
    let incidents =
        reference::assert_incidents_body(&listed, "GET /incidents after seeding 101 notes");
    let ids: Vec<u64> = incidents
        .iter()
        .filter_map(|incident| incident["id"].as_u64())
        .collect();
    assert_eq!(
        ids,
        [1, 3],
        "expected the two open incidents in JSON order, got {listed}"
    );
    let incident_one_notes = incident_notes(&listed, 1, "GET /incidents after seeding");
    let incident_three_notes = incident_notes(&listed, 3, "GET /incidents after seeding");
    assert_eq!(
        incident_one_notes.len(),
        51,
        "expected JSON /incidents to list all 51 incident 1 notes, got {listed}"
    );
    assert_eq!(
        incident_three_notes.len(),
        50,
        "expected JSON /incidents to list all 50 incident 3 notes, got {listed}"
    );
    for (incident, notes) in [(1, &incident_one_notes), (3, &incident_three_notes)] {
        let mut listed_notes = BTreeMap::new();
        for note in notes {
            reference::assert_note(note, "GET /incidents after seeding");
            let id = note["id"]
                .as_u64()
                .unwrap_or_else(|| panic!("expected a note id in {note}"));
            let body = note["body"]
                .as_str()
                .unwrap_or_else(|| panic!("expected a note body in {note}"))
                .to_owned();
            assert!(
                listed_notes.insert(id, body).is_none(),
                "expected note id {id} once on incident {incident}, got {listed}"
            );
        }
        let expected: BTreeMap<u64, String> = seeded
            .iter()
            .filter(|note| note.incident == incident)
            .map(|note| (note.id, note.body.clone()))
            .collect();
        assert_eq!(
            listed_notes, expected,
            "expected JSON /incidents to hold every incident {incident} note and body, got {listed}"
        );
    }

    let history = get_application_json(
        &setup.site,
        seeder,
        &format!("/notes/{history_note_id}/history"),
        "GET /notes/<id>/history for the long note",
    );
    let changes = history
        .as_array()
        .unwrap_or_else(|| panic!("expected the note history as an array, got {history}"));
    assert_eq!(
        changes.len(),
        12,
        "expected JSON note history to keep all 12 changes, got {changes:#?}"
    );
    for (index, change) in changes.iter().enumerate() {
        let chronological = 11 - index;
        let kind = if chronological == 0 {
            "insert"
        } else {
            "update"
        };
        assert_eq!(
            change["kind"],
            json!(kind),
            "expected change {index} to be {kind}, got {change}"
        );
        assert_eq!(
            change["userId"],
            json!(GRACE),
            "expected change {index} attributed to Grace, got {change}"
        );
        assert_eq!(
            change["application"],
            json!(reference::APPLICATION),
            "expected change {index} of incident-board, got {change}"
        );
        assert_eq!(
            change["actor"],
            json!("user"),
            "expected change {index} made by the user actor, got {change}"
        );
        assert_eq!(
            change["new"]["body"],
            json!(history_bodies[chronological]),
            "expected change {index} to record new body {:?}, got {change}",
            history_bodies[chronological]
        );
        if chronological == 0 {
            assert!(
                change["old"].is_null(),
                "expected the insert change to have no old row, got {change}"
            );
        } else {
            assert_eq!(
                change["old"]["body"],
                json!(history_bodies[chronological - 1]),
                "expected change {index} to record old body {:?}, got {change}",
                history_bodies[chronological - 1]
            );
        }
    }
}

#[test]
fn the_reference_board_bounds_notes_and_history_reads_and_attributes_them() {
    firefox::required();
    let setup = deploy_reference_application();

    let mut seeded = seed_board_notes(&setup);
    let mut page = open_bounded_board_page(&setup);
    assert_bounded_board_notes(&mut page.browser, &seeded.seeded);
    assert_long_note_history(
        &mut page.browser,
        seeded.history_note_id,
        &seeded.history_bodies,
    );
    assert_page_operation_log(&setup, &page.page_request_id);
    assert_json_routes_unchanged(
        &setup,
        &mut seeded.seeder,
        &seeded.seeded,
        seeded.history_note_id,
        &seeded.history_bodies,
    );
}
