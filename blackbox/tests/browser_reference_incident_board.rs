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

use blackbox::firefox::{self, no_wider_than};
use blackbox::oidc::Person;
use blackbox::reference;
use blackbox::scenario::resource_body;
use blackbox::sdk;
use blackbox::sessions::{ADA, GRACE, ada_administrator, grace};
use blackbox::shared_database::{SharedDatabase, token};
use blackbox::tool::{Machine, bearer};
use blackbox::walks::{
    Site, authorizations, choose_at_provider, click_to_another_page, on_site, page_json,
    submit_button_of,
};
use serde_json::json;

const HEDY: &str = "00u-hedy-1914";
const NARROW: u32 = 320;

#[test]
fn the_deployed_reference_incident_board_serves_a_safe_editable_page_and_refuses_an_unshared_user()
{
    firefox::required();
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
    let sent = bearer(
        &site.at.vm,
        &format!("/v1/applications/{}/versions", reference::APPLICATION),
        &admin,
    )
    .method("POST")
    .json(&sdk::version_body_of(&built))
    .send();
    sent.expect_status(201);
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

    let mut browser = site.browser(&[reference::APPLICATION]);
    browser.navigate(&site.application(reference::APPLICATION, "/"));
    choose_at_provider(&mut browser, site.provider(), GRACE);
    let landed = browser.wait_for_page("incident-board's page after Grace signs in", |url| {
        on_site(url, &site, reference::APPLICATION)
    });
    assert_eq!(
        landed,
        site.application(reference::APPLICATION, "/"),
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
    for wanted in ["Disk full on db-7", db.row_marker.as_str()] {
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
    let one_section = browser.the("[data-vm-incident=\"1\"]");
    let three_section = browser.the("[data-vm-incident=\"3\"]");
    assert!(
        browser.text_of(&one_section).contains("Disk full on db-7"),
        "expected incident 1's section to name its title\n{}",
        browser.describe()
    );
    assert!(
        browser.text_of(&three_section).contains(&db.row_marker),
        "expected incident 3's section to name its title\n{}",
        browser.describe()
    );
    assert!(
        browser.find("[data-vm-incident=\"2\"]").is_none(),
        "expected the closed incident absent from the reference page\n{}",
        browser.describe()
    );

    let add_form_css = "[data-vm-incident=\"1\"] form[data-vm-form=\"add-note\"]";
    let add_form = browser.the(add_form_css);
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
    let add_button = submit_button_of(&mut browser, add_form_css);
    click_to_another_page(&mut browser, &add_button);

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
    let one_section = browser.the("[data-vm-incident=\"1\"]");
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
    let three_section = browser.the("[data-vm-incident=\"3\"]");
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
    let reloaded = browser.the(&format!(
        "[data-vm-incident=\"1\"] [data-vm-note=\"{note_id}\"]"
    ));
    assert!(
        browser.text_of(&reloaded).contains(&add_body),
        "expected the reloaded page to show the persisted note\n{}",
        browser.describe()
    );
    let reloaded_author = browser.the(&format!(
        "[data-vm-incident=\"1\"] [data-vm-note=\"{note_id}\"] [data-vm-note-author]"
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
    let after_restart = browser.the(&format!(
        "[data-vm-incident=\"1\"] [data-vm-note=\"{note_id}\"]"
    ));
    assert!(
        browser.text_of(&after_restart).contains(&add_body),
        "expected the persisted note after the installation restarts\n{}",
        browser.describe()
    );

    // Edit through the note's prefilled form.
    let edit_form_css = format!(
        "[data-vm-incident=\"1\"] [data-vm-note=\"{note_id}\"] form[data-vm-form=\"edit-note\"]"
    );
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
    let edit_field_selector = format!(
        "[data-vm-incident=\"1\"] [data-vm-note=\"{note_id}\"] form[data-vm-form=\"edit-note\"] textarea[name=\"body\"], [data-vm-incident=\"1\"] [data-vm-note=\"{note_id}\"] form[data-vm-form=\"edit-note\"] input[name=\"body\"]"
    );
    let prefilled = browser.script(
        "const f = document.querySelector(arguments[0]); return f ? f.value : null;",
        &[json!(edit_field_selector)],
    );
    assert_eq!(
        prefilled,
        json!(add_body),
        "expected the edit-note field prefilled with the current body\n{}",
        browser.describe()
    );
    browser.click(&edit_field);
    browser.press_key('\u{E010}');
    browser.type_into(&edit_field, &suffix);
    let typed = browser.script(
        "const f = document.querySelector(arguments[0]); return f ? f.value : null;",
        &[json!(edit_field_selector)],
    );
    assert_eq!(
        typed,
        json!(updated_body),
        "the harness's own check: expected the edit-note field to hold the appended body\n{}",
        browser.describe()
    );
    let edit_button = submit_button_of(&mut browser, &edit_form_css);
    click_to_another_page(&mut browser, &edit_button);

    assert_eq!(
        browser.url(),
        site.application(reference::APPLICATION, "/"),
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
    let one_section = browser.the("[data-vm-incident=\"1\"]");
    let edited_notes = browser.find_within(&one_section, &format!("[data-vm-note=\"{note_id}\"]"));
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
        Some(note_id_text.as_str()),
        "expected the note id to remain the same after editing\n{}",
        browser.describe()
    );
    assert!(
        browser.text_of(&edited_note).contains(&updated_body),
        "expected the edited note to show the updated body\n{}",
        browser.describe()
    );
    let edited_author = browser.the(&format!(
        "[data-vm-incident=\"1\"] [data-vm-note=\"{note_id}\"] [data-vm-note-author]"
    ));
    assert_eq!(
        browser.text_of(&edited_author).trim(),
        GRACE,
        "expected the edited note's author to be Grace\n{}",
        browser.describe()
    );

    let details_css =
        format!("[data-vm-incident=\"1\"] [data-vm-note=\"{note_id}\"] details[data-vm-history]");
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
    for wanted in [GRACE, add_body.as_str(), updated_body.as_str()] {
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
    if let Err(problem) = no_wider_than(&mut browser, u64::from(NARROW)) {
        panic!(
            "incident-board's page with a note and its open history: {problem}\n{}",
            browser.describe()
        );
    }

    // The note appears in `/incidents` and has its two changes in history.
    browser.navigate(&site.application(reference::APPLICATION, "/incidents"));
    assert_eq!(
        browser.status(),
        Some(200),
        "expected `/incidents` with `200`\n{}",
        browser.describe()
    );
    let listed = page_json(&mut browser);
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
        json!([{ "id": note_id, "body": updated_body }]),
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

    browser
        .navigate(&site.application(reference::APPLICATION, &format!("/notes/{note_id}/history")));
    assert_eq!(
        browser.status(),
        Some(200),
        "expected the note history route with `200`\n{}",
        browser.describe()
    );
    let history = page_json(&mut browser);
    reference::assert_note_history(
        &history,
        GRACE,
        &add_body,
        &updated_body,
        "deployed note Change history",
    );
    assert!(
        !history.to_string().contains("Check the printer queue"),
        "expected no local note row in the deployed note's history, got {history}"
    );

    drop(browser);

    // Hedy is in `staff` only: the Application is not shared with her, so
    // the platform refuses her before the reference page or its code runs.
    let mut hedy_browser = site.browser(&[reference::APPLICATION]);
    hedy_browser.navigate(&site.application(reference::APPLICATION, "/"));
    choose_at_provider(&mut hedy_browser, site.provider(), HEDY);
    let landed = hedy_browser.wait_for_page("the platform's refusal for Hedy", |url| {
        on_site(url, &site, reference::APPLICATION)
    });
    assert_eq!(
        landed,
        site.application(reference::APPLICATION, "/"),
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
        db.row_marker.as_str(),
        "Login page slow",
        "Printer on fire",
        "Mail server down",
        "Check the printer queue",
        add_body.as_str(),
        updated_body.as_str(),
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
    let record = site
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
    site.at
        .vm
        .records_of_id(request_id)
        .assert_no_application_code_ran();
}
