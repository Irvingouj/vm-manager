//! Step 7: a different colleague, Hedy, finds `incident-board` through
//! Group `staff` sharing on the Dashboard, opens the Dashboard's actual link
//! with the same browser session without a second provider authorization,
//! observes Grace's edited note, and lists the same shared Application and
//! address with Hedy's own tool.

use blackbox::DOMAIN;
use blackbox::browser::{self, describe_steps};
use blackbox::dashboard;
use blackbox::reference;
use blackbox::sessions::GRACE;
use blackbox::tool::Machine;
use serde_json::json;

use crate::steps::{AdminSetup, Builder, GraceNotes, HedyVisit, LocalEvidence};
use crate::world::{HEDY, STAFF, World, has_group, response_request};

pub fn step_7_hedy_finds_app_on_dashboard_and_with_her_tool(
    world: &mut World,
    admin: &AdminSetup,
    builder: &Builder,
    grace: &GraceNotes,
    local: &LocalEvidence,
) -> HedyVisit {
    let mut hedy_browser = world.at.browser_as(HEDY);
    let (steps, page) = dashboard::oidc_sign_in(&world.at, &mut hedy_browser);
    let last = steps.last().unwrap_or_else(|| panic!("no Dashboard steps"));
    world
        .audit
        .keep_response(&last.response, "Hedy's Dashboard after signing in");
    assert_eq!(
        page.user().0,
        HEDY,
        "expected Hedy signed in to the Dashboard, got\n{}",
        describe_steps(&steps)
    );
    let listed = page.listed(reference::APPLICATION);
    assert_eq!(
        listed.relation.as_deref(),
        Some("shared"),
        "expected incident-board found through Group sharing, got {listed:?}\n{}",
        page.describe()
    );
    assert_eq!(listed.serving.as_deref(), Some("1"), "{listed:?}");
    let description = listed
        .description()
        .unwrap_or_else(|| panic!("expected incident-board's description, got {listed:?}"));
    assert!(
        !description.trim().is_empty(),
        "expected a non-empty description, got {listed:?}"
    );
    let href = listed.open_href().unwrap_or_else(|| {
        panic!(
            "expected an `a[data-vm-open]` for incident-board, got\n{}",
            page.describe()
        )
    });
    assert_eq!(
        href,
        format!("{}/", world.at.app_origin(reference::APPLICATION)),
        "expected the Dashboard's link to the Application address"
    );
    assert_eq!(last.response.status, 200, "{}", page.describe());

    let asked = world.at.provider.requests().len();
    let steps = hedy_browser.navigate(&browser::url(&href));
    let last = steps.last().unwrap_or_else(|| panic!("no steps"));
    world.audit.keep_response(
        &last.response,
        "Hedy opening incident-board from the Dashboard",
    );
    assert!(
        last.response.status == 200 && last.url == world.at.app_url(reference::APPLICATION, "/"),
        "expected Hedy's Dashboard link to land on incident-board's `/` with 200\n{}",
        describe_steps(&steps)
    );
    let provider = world.at.provider.address();
    let provider_ip = provider.ip().to_string();
    assert!(
        steps.iter().all(|step| {
            step.url.host_str() != Some(provider_ip.as_str())
                || step.url.port() != Some(provider.port())
        }),
        "expected no step to visit the identity provider\n{}",
        describe_steps(&steps)
    );
    assert_eq!(
        world.at.provider.requests().len(),
        asked,
        "expected the Dashboard's link to need no second provider authorization\n{}",
        describe_steps(&steps)
    );
    let content_type = last.response.headers_named("content-type");
    assert!(
        content_type
            .iter()
            .any(|value| value.to_ascii_lowercase().starts_with("text/html")),
        "expected Hedy's Dashboard link to show incident-board's HTML page, got content type {content_type:?}\n{}",
        last.response.describe()
    );
    let html = last.response.text();
    assert!(
        serde_json::from_str::<serde_json::Value>(&html).is_err(),
        "expected Hedy's Dashboard link to show a complete HTML page, not JSON\n{html}"
    );
    assert!(
        html.to_ascii_lowercase().contains("<html"),
        "expected Hedy's Dashboard link to show a complete HTML page\n{html}"
    );
    let note_hook = format!("data-vm-note=\"{}\"", grace.note_id);
    for expected in [
        "Disk full on db-7",
        world.db.row_marker.as_str(),
        grace.updated_body.as_str(),
        GRACE,
        "data-vm-incident=\"1\"",
        "data-vm-incident=\"3\"",
        "data-vm-note-author",
        note_hook.as_str(),
    ] {
        assert!(
            html.contains(expected),
            "expected Hedy's page to show {expected:?}\n{html}"
        );
    }
    for hidden in ["Login page slow", local.note_body.as_str()] {
        assert!(
            !html.contains(hidden),
            "expected Hedy's page not to show the closed incident or local note {hidden:?}\n{html}"
        );
    }
    for title in &local.local_incident_titles {
        assert!(
            !html.contains(title.as_str()),
            "expected Hedy's page not to show the local incident title {title:?}\n{html}"
        );
    }
    let records = world.at.vm.records_of(&last.response);
    assert_eq!(
        records.request["application"],
        json!(reference::APPLICATION)
    );
    assert_eq!(records.request["user"], json!(HEDY));
    assert_eq!(records.request["version"], json!(1));
    records.assert_host_saw_only(HEDY, reference::APPLICATION);
    let open_request = response_request(&last.response);

    let machine = Machine::new();
    let signed_in = world.at.sign_in_tool(&machine, HEDY);
    assert_eq!(signed_in["user"], json!(HEDY), "{signed_in}");
    assert!(
        has_group(&signed_in["groups"], reference::RESOURCE)
            && has_group(&signed_in["groups"], STAFF),
        "expected Hedy in devops and staff, got {signed_in}"
    );
    assert_eq!(
        signed_in["platform_administrator"],
        json!(false),
        "{signed_in}"
    );
    world.audit.keep_text(
        "vibe sign-in as Hedy",
        &signed_in.to_string(),
        "Hedy's sign-in output",
    );
    let credential = machine.kept_credential(&world.at.vm);
    world.audit.add_tool_credential("Hedy", credential);
    assert_eq!(
        machine.credential_files().len(),
        1,
        "expected Hedy's machine to keep one credential file"
    );
    let run = machine.run(&["applications", "--json"]);
    world.audit.keep_run(&run, "vibe applications as Hedy");
    let applications = run.ok_json();
    let apps = applications["applications"]
        .as_array()
        .unwrap_or_else(|| panic!("expected `applications` an array, got {applications}"));
    assert_eq!(
        apps.len(),
        1,
        "expected only incident-board, got {applications}"
    );
    let app = &apps[0];
    assert_eq!(app["name"], json!(reference::APPLICATION), "{app}");
    assert_eq!(
        app["address"],
        json!(format!("{}.{}", reference::APPLICATION, DOMAIN)),
        "{app}"
    );
    assert_eq!(app["contributor"], json!(false), "{app}");
    assert_eq!(app["serving_version"], json!(1), "{app}");
    assert_eq!(app["disabled"], json!(false), "{app}");
    assert_eq!(app["description"], json!(description), "{app}");

    world
        .audit
        .assert_machine_clear(&machine, "step 7 Hedy's machine");
    world
        .audit
        .assert_machine_clear(&admin.machine, "step 7 Ada's machine");
    world
        .audit
        .assert_machine_clear(&builder.machine, "step 7 Dana's machine");

    HedyVisit {
        open_request,
        machine,
    }
}
