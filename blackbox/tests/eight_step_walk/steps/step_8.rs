//! Step 8: refuse Mallory (access, no read Grant) with `no-grant`, install
//! separate fixture Applications for an undeclared Resource and a forged
//! Trusted context, verify that actual callers gain no extra access and
//! refused marker SQL never reaches Postgres, and read the Operation log
//! through `vibe admin operation-log --json` as Ada to match every gateway
//! request, pull and fixture no-request entry.

use blackbox::User;
use blackbox::api::version_body_declaring;
use blackbox::browser::describe_steps;
use blackbox::expect;
use blackbox::fixture_bundle;
use blackbox::reference;
use blackbox::sessions;
use blackbox::sharing::{add, everyone};
use serde_json::{Value, json};

use crate::operation_log::{self, Expectations, ExpectedEntries, ExpectedRequest, LogKind};
use crate::steps::{
    AdminSetup, Builder, Completed, Deployment, GraceNotes, HedyVisit, LocalEvidence,
};
use crate::world::{DANA, HEDY, MALLORY, STAFF, World, response_request};

fn install_fixture(
    world: &mut World,
    credential: &str,
    name: &str,
    fixture: &str,
    declared: &[(&str, &str)],
) {
    let created = sessions::post_as_tool(
        &world.at,
        credential,
        "/v1/applications",
        &json!({ "name": name }),
    );
    world
        .audit
        .keep_response(&created, &format!("creating fixture Application {name}"));
    assert_eq!(
        created.status,
        201,
        "expected `201` creating fixture Application {name}\n{}",
        created.describe()
    );
    let sent = sessions::post_as_tool(
        &world.at,
        credential,
        &format!("/v1/applications/{name}/versions"),
        &version_body_declaring(&fixture_bundle(fixture), declared),
    );
    world
        .audit
        .keep_response(&sent, &format!("sending fixture Version for {name}"));
    assert_eq!(
        sent.status,
        201,
        "expected `201` sending {fixture} as {name}'s Version\n{}",
        sent.describe()
    );
    let shared = sessions::post_as_tool(
        &world.at,
        credential,
        &format!("/v1/applications/{name}/sharing"),
        &add(&[everyone()]),
    );
    world
        .audit
        .keep_response(&shared, &format!("sharing fixture Application {name}"));
    assert_eq!(
        shared.status,
        200,
        "expected `200` sharing {name} with everyone\n{}",
        shared.describe()
    );
}

pub fn step_8_refusals_hostile_fixtures_and_operation_log(
    world: &mut World,
    admin: &AdminSetup,
    builder: &Builder,
    local: &LocalEvidence,
    deployment: &Deployment,
    grace: &GraceNotes,
    hedy: &HedyVisit,
) -> Completed {
    install_fixture(world, &builder.tool_credential, "probe", "query.js", &[]);
    install_fixture(
        world,
        &builder.tool_credential,
        "forger",
        "query-hostile.js",
        &[(reference::RESOURCE, "read")],
    );

    // 8b. Mallory has Application access through Group staff but no Grant.
    let mut mallory_browser = world.at.browser_as(MALLORY);
    let steps = mallory_browser.navigate(&world.at.app_url(reference::APPLICATION, "/incidents"));
    let last = steps.last().unwrap_or_else(|| panic!("no steps"));
    world
        .audit
        .keep_response(&last.response, "Mallory's GET /incidents refusal");
    assert_eq!(
        last.response.status,
        403,
        "expected Mallory refused with 403\n{}",
        describe_steps(&steps)
    );
    assert_eq!(
        last.url,
        world.at.app_url(reference::APPLICATION, "/incidents"),
        "expected Mallory to land on incident-board's /incidents after signing in\n{}",
        describe_steps(&steps)
    );
    reference::assert_no_grant(
        403,
        &last.response.json(),
        MALLORY,
        "Mallory's GET /incidents",
    );
    let refused_text = last.response.text();
    for hidden in [
        "Disk full on db-7",
        world.db.row_marker.as_str(),
        grace.original_body.as_str(),
        grace.updated_body.as_str(),
        local.note_body.as_str(),
    ] {
        assert!(
            !refused_text.contains(hidden),
            "expected Mallory's refusal to disclose nothing (found {hidden:?}), got {refused_text}"
        );
    }
    let records = world.at.vm.records_of(&last.response);
    assert_eq!(
        records.request["application"],
        json!(reference::APPLICATION)
    );
    assert_eq!(records.request["user"], json!(MALLORY));
    assert_eq!(records.request["version"], json!(1));
    records.assert_host_saw_only(MALLORY, reference::APPLICATION);
    let mallory_refused_request = response_request(&last.response);

    // 8c. The undeclared Resource fixture, as Hedy (a granted User, so the
    // refusal is about the declaration, not a missing Grant).
    let mut hedy_browser = world.at.browser_as(HEDY);
    let steps = world.at.sign_in(&mut hedy_browser, "probe", "/whoami");
    let last = steps.last().unwrap_or_else(|| panic!("no steps"));
    world
        .audit
        .keep_response(&last.response, "Hedy's whoami on probe");
    assert_eq!(
        last.response.status,
        200,
        "expected probe's /whoami with 200\n{}",
        describe_steps(&steps)
    );
    let whoami = last.response.json();
    let hedy_id = HEDY;
    let hedy_user = User::new(hedy_id).in_groups(&[reference::RESOURCE, STAFF]);
    expect::assert_whoami(
        &whoami["whoami"],
        &hedy_user,
        "probe",
        1,
        &last.response.request_id(),
        "Hedy's whoami on probe",
    );
    let probe_whoami_request = response_request(&last.response);
    let whoami_records = world.at.vm.records_of(&last.response);
    whoami_records.assert_host_saw_only(HEDY, "probe");

    let probe_page = world.at.app_url("probe", "/whoami");
    let probe_url = world.at.app_url("probe", "/");
    let probe_marker = format!("undeclared-probe-{}", blackbox::shared_database::token());
    let refused_probe = hedy_browser.fetch_json(
        &probe_page,
        "POST",
        &probe_url,
        &json!({
            "calls": [{
                "resource": reference::RESOURCE,
                "sql": format!("select '{probe_marker}' as probe from incidents"),
            }],
        }),
    );
    world.audit.keep_response(
        &refused_probe,
        "Hedy's undeclared Resource refusal on probe",
    );
    reference::assert_http_json_response(&refused_probe, 200, "Hedy's POST / on probe");
    let probe_body = refused_probe.json();
    expect::assert_user(&probe_body["user"], &hedy_user, "probe's reported User");
    let answers = probe_body["answers"]
        .as_array()
        .unwrap_or_else(|| panic!("expected `answers` an array, got {probe_body}"));
    assert_eq!(answers.len(), 1, "{probe_body}");
    expect::assert_refused(
        &answers[0],
        "not-declared",
        "Hedy's undeclared query on probe",
    );
    assert_eq!(
        answers[0]["refused"]["refusal"]["resource"],
        json!(reference::RESOURCE),
        "{probe_body}"
    );
    assert!(
        answers[0].get("ok").is_none(),
        "expected no rows from the undeclared Resource, got {probe_body}"
    );
    assert!(
        !refused_probe.text().contains(&probe_marker),
        "expected the refusal not to echo the SQL marker, got {probe_body}"
    );
    let probe_records = world.at.vm.records_of(&refused_probe);
    probe_records.assert_host_saw_only(HEDY, "probe");
    let probe_refused_request = response_request(&refused_probe);

    // 8d. The forged Trusted context fixture with an actual database
    // request: allowed control first as Hedy, then refused as Mallory.
    let steps = world.at.sign_in(&mut hedy_browser, "forger", "/at-load");
    let last = steps.last().unwrap_or_else(|| panic!("no steps"));
    world
        .audit
        .keep_response(&last.response, "Hedy's forger /at-load");
    assert_eq!(
        last.response.status,
        200,
        "expected forger's /at-load with 200\n{}",
        describe_steps(&steps)
    );
    let forger_page = world.at.app_url("forger", "/at-load");
    let tamper_url = world.at.app_url("forger", "/tamper");
    let allowed_marker = format!("forger-allowed-{}", blackbox::shared_database::token());
    let allowed = hedy_browser.fetch_json(
        &forger_page,
        "POST",
        &tamper_url,
        &json!({
            "args": {
                "resource": reference::RESOURCE,
                "sql": format!(
                    "select '{allowed_marker}' as probe, count(*) over () as n from incidents"
                ),
            },
        }),
    );
    world
        .audit
        .keep_response(&allowed, "Hedy's allowed forged-context query on forger");
    reference::assert_http_json_response(&allowed, 200, "Hedy's allowed /tamper on forger");
    let allowed_body = allowed.json();
    assert!(
        allowed_body["tampered"].is_object()
            && !allowed_body["tampered"]
                .as_object()
                .unwrap_or(&serde_json::Map::new())
                .is_empty(),
        "expected the fixture's tamper report, got {allowed_body}"
    );
    let allowed_rows = allowed_body["answer"]["ok"]["rows"]
        .as_array()
        .unwrap_or_else(|| {
            panic!("expected rows from Hedy's allowed query on forger, got {allowed_body}")
        });
    assert!(
        allowed_rows.iter().any(|row| {
            row.as_array()
                .and_then(|cells| cells.first())
                .and_then(Value::as_str)
                == Some(allowed_marker.as_str())
        }),
        "expected the allowed query's marker row, got {allowed_body}"
    );
    assert!(
        !allowed.text().contains("it-admin"),
        "expected the forged identity absent from the response, got {allowed_body}"
    );
    let allowed_records = world.at.vm.records_of(&allowed);
    allowed_records.assert_host_saw_only(HEDY, "forger");
    assert_eq!(
        allowed_records.request["user"],
        json!(HEDY),
        "expected the actual User Hedy on the request record"
    );
    let forger_allowed_request = response_request(&allowed);

    let steps = world.at.sign_in(&mut mallory_browser, "forger", "/at-load");
    let last = steps.last().unwrap_or_else(|| panic!("no steps"));
    world
        .audit
        .keep_response(&last.response, "Mallory's forger /at-load");
    assert_eq!(
        last.response.status,
        200,
        "expected Mallory to open forger's /at-load\n{}",
        describe_steps(&steps)
    );
    let refused_marker = format!("forger-refused-{}", blackbox::shared_database::token());
    let refused_forger = mallory_browser.fetch_json(
        &forger_page,
        "POST",
        &tamper_url,
        &json!({
            "args": {
                "resource": reference::RESOURCE,
                "sql": format!("select '{refused_marker}' as probe from incidents"),
            },
        }),
    );
    world.audit.keep_response(
        &refused_forger,
        "Mallory's forged-context refusal on forger",
    );
    reference::assert_http_json_response(&refused_forger, 200, "Mallory's /tamper on forger");
    let refused_body = refused_forger.json();
    assert!(
        refused_body["tampered"].is_object()
            && !refused_body["tampered"]
                .as_object()
                .unwrap_or(&serde_json::Map::new())
                .is_empty(),
        "expected the fixture's tamper report, got {refused_body}"
    );
    expect::assert_refused(
        &refused_body["answer"],
        "no-grant",
        "Mallory's forged-context query on forger",
    );
    let refusal = &refused_body["answer"]["refused"]["refusal"];
    assert_eq!(
        refusal["resource"],
        json!(reference::RESOURCE),
        "{refused_body}"
    );
    assert_eq!(refusal["user"], json!(MALLORY), "{refused_body}");
    assert_eq!(refusal["needed"], json!("read"), "{refused_body}");
    assert!(refusal["held"].is_null(), "{refused_body}");
    assert!(
        !refused_forger.text().contains(&refused_marker),
        "expected the refusal not to echo the SQL marker, got {refused_body}"
    );
    assert!(
        !refused_forger.text().contains("it-admin"),
        "expected the forged identity absent from the refusal, got {refused_body}"
    );
    let refused_records = world.at.vm.records_of(&refused_forger);
    refused_records.assert_host_saw_only(MALLORY, "forger");
    assert_eq!(refused_records.request["user"], json!(MALLORY));
    let forger_refused_request = response_request(&refused_forger);

    // The control marker reached Postgres; the refused marker statements
    // never did. The control is checked first so the statement log is shown
    // to be working before relying on absence.
    world
        .db
        .assert_received(&allowed_marker, "Hedy's allowed control query on forger");
    world.db.assert_not_received(
        &probe_marker,
        "the undeclared Resource query refused on probe",
    );
    world
        .db
        .assert_not_received(&refused_marker, "the no-grant query refused on forger");
    world.db.assert_not_received(
        "at-load-probe",
        "the forged context fixture's no-request query at load",
    );

    // 8e. Read the whole Operation log through the real tool as Ada,
    // paging by `--before` in small pages to exercise the real OIDC path.
    let entries = operation_log::read(&mut world.audit, &admin.machine, 7);
    let expectations = Expectations {
        requests: vec![
            ExpectedRequest {
                label: "Dana's first read after deploy",
                request_id: &deployment.dana_read_request,
                user: DANA,
                application: reference::APPLICATION,
                entries: ExpectedEntries::Allowed(&[LogKind::SharedQuery, LogKind::OwnQuery]),
            },
            ExpectedRequest {
                label: "Grace's first read",
                request_id: &grace.initial_request,
                user: sessions::GRACE,
                application: reference::APPLICATION,
                entries: ExpectedEntries::Allowed(&[LogKind::SharedQuery, LogKind::OwnQuery]),
            },
            ExpectedRequest {
                label: "Grace's note create",
                request_id: &grace.create_request,
                user: sessions::GRACE,
                application: reference::APPLICATION,
                entries: ExpectedEntries::Allowed(&[LogKind::SharedQuery, LogKind::OwnExecute]),
            },
            ExpectedRequest {
                label: "Grace's note update",
                request_id: &grace.update_request,
                user: sessions::GRACE,
                application: reference::APPLICATION,
                entries: ExpectedEntries::Allowed(&[
                    LogKind::SharedQuery,
                    LogKind::OwnQuery,
                    LogKind::OwnExecute,
                ]),
            },
            ExpectedRequest {
                label: "Grace's read after editing",
                request_id: &grace.final_request,
                user: sessions::GRACE,
                application: reference::APPLICATION,
                entries: ExpectedEntries::Allowed(&[LogKind::SharedQuery, LogKind::OwnQuery]),
            },
            ExpectedRequest {
                label: "Grace's history read",
                request_id: &grace.history_request,
                user: sessions::GRACE,
                application: reference::APPLICATION,
                entries: ExpectedEntries::Allowed(&[
                    LogKind::SharedQuery,
                    LogKind::OwnQuery,
                    LogKind::History,
                ]),
            },
            ExpectedRequest {
                label: "Hedy's read from the Dashboard link",
                request_id: &hedy.open_request,
                user: HEDY,
                application: reference::APPLICATION,
                entries: ExpectedEntries::Allowed(&[
                    LogKind::SharedQuery,
                    LogKind::OwnQuery,
                    LogKind::History,
                ]),
            },
            ExpectedRequest {
                label: "Mallory's no-grant refusal on incident-board",
                request_id: &mallory_refused_request,
                user: MALLORY,
                application: reference::APPLICATION,
                entries: ExpectedEntries::Refused("no-grant"),
            },
            ExpectedRequest {
                label: "Hedy's whoami on probe",
                request_id: &probe_whoami_request,
                user: HEDY,
                application: "probe",
                entries: ExpectedEntries::None,
            },
            ExpectedRequest {
                label: "Hedy's undeclared Resource refusal on probe",
                request_id: &probe_refused_request,
                user: HEDY,
                application: "probe",
                entries: ExpectedEntries::Refused("not-declared"),
            },
            ExpectedRequest {
                label: "Hedy's allowed forged-context query on forger",
                request_id: &forger_allowed_request,
                user: HEDY,
                application: "forger",
                entries: ExpectedEntries::Allowed(&[LogKind::SharedQuery]),
            },
            ExpectedRequest {
                label: "Mallory's forged-context refusal on forger",
                request_id: &forger_refused_request,
                user: MALLORY,
                application: "forger",
                entries: ExpectedEntries::Refused("no-grant"),
            },
        ],
        pull_user: DANA,
        no_request_application: "forger",
        no_request_count: 4,
        absent_values: vec![
            ("the note's original body", grace.original_body.as_str()),
            ("the note's edited body", grace.updated_body.as_str()),
            ("the local note's body", local.note_body.as_str()),
            ("the undeclared SQL marker", probe_marker.as_str()),
            ("the allowed SQL marker", allowed_marker.as_str()),
            ("the refused SQL marker", refused_marker.as_str()),
            ("the fixture's at-load marker", "at-load-probe"),
        ],
    };
    let summary = operation_log::verify(&entries, &expectations);

    world.audit.assert_final(
        &world.at,
        &world.project.dir,
        &[
            ("Ada", &admin.machine),
            ("Dana", &builder.machine),
            ("Hedy", &hedy.machine),
        ],
        "the eight-step walk's final credential audit",
    );
    Completed { summary }
}
