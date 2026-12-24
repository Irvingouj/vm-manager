//! Step 5: commit the same project and deploy it as Dana; verify the
//! unapproved attempt is refused without creating an Application and offers
//! the current creation target's confirmation, then deploy with that
//! explicit approval and verify Version 1 serving, its Git commit, applied
//! migration and Application address, and that the deployed database starts
//! with no local rows or notes. Then share the Application with Group `staff`
//! for the later steps.

use blackbox::DOMAIN;
use blackbox::deploy::{self, Deployed};
use blackbox::http::keys_of;
use blackbox::reference;
use blackbox::sharing;
use serde_json::json;

use crate::steps::{Builder, Deployment, LocalEvidence};
use crate::world::{DANA, STAFF, World, response_request};

pub fn step_5_commit_deploy_and_verify_first_version(
    world: &mut World,
    builder: &Builder,
    local: &LocalEvidence,
) -> Deployment {
    let dir = world.project.dir.clone();
    deploy::init_repository(&dir);
    let commit = deploy::commit_all(&dir, "The incident board");
    assert_eq!(
        deploy::status(&dir).trim(),
        "",
        "expected a clean working tree after committing the project"
    );
    let tracked = deploy::git_ok(&dir, &["ls-files"]);
    assert!(
        tracked.lines().all(|path| !path.starts_with(".vibe/local")),
        "expected the local stand-in state not committed, got:\n{tracked}"
    );
    world
        .audit
        .assert_project_clear(&dir, "step 5 before commit");

    let before_deploy = deploy::project_tree(&dir);

    let unapproved = deploy::deploy(&builder.machine, &dir, &[]);
    world
        .audit
        .keep_run(&unapproved, "vibe deploy without source approval");
    unapproved.json_error(3, "source-upload-confirmation-required");
    let refusal = unapproved.json();
    let confirmation = refusal["error"]["confirmation"]
        .as_str()
        .unwrap_or_else(|| {
            panic!(
                "expected the refusal to carry `error.confirmation`, got {}",
                unapproved.describe()
            )
        });
    assert!(
        !confirmation.trim().is_empty(),
        "expected a non-empty `error.confirmation`, got {}",
        unapproved.describe()
    );
    assert!(
        confirmation.starts_with("create-"),
        "expected a create-only confirmation for the missing Application, got {confirmation:?}"
    );

    let run = builder.machine.run(&["applications", "--json"]);
    world
        .audit
        .keep_run(&run, "vibe applications after the refused deploy as Dana");
    let applications = run.ok_json();
    let apps = applications["applications"]
        .as_array()
        .unwrap_or_else(|| panic!("expected `applications` an array, got {applications}"));
    assert!(
        apps.is_empty(),
        "expected the refused deploy not to create an Application, got {applications}"
    );

    let target = deploy::source_target(&builder.machine, &dir, None, &[]);
    assert_eq!(
        confirmation, target,
        "expected the refused deploy to offer the current source target's confirmation"
    );

    let flags = deploy::source_flags(&confirmation);
    let run = deploy::deploy(&builder.machine, &dir, &flags);
    world.audit.keep_run(&run, "vibe deploy");
    let deployed = Deployed::of(&run);
    assert_eq!(deployed.application, reference::APPLICATION);
    assert_eq!(
        deployed.body["address"],
        json!(format!("{}.{}", reference::APPLICATION, DOMAIN)),
        "expected the Application address, got {}",
        run.describe()
    );
    assert!(
        deployed.created,
        "expected the first deploy to create the Application"
    );
    assert_eq!(deployed.version, 1);
    assert_eq!(deployed.git_commit, commit);
    assert_eq!(
        deployed.migrations_applied,
        vec![reference::MIGRATION_TAG.to_owned()],
        "expected the generated own migration applied, got {}",
        run.describe()
    );
    assert_eq!(
        deployed.structures,
        json!({ reference::RESOURCE: builder.fingerprint }),
        "expected the pulled structure's fingerprint recorded, got {}",
        run.describe()
    );
    assert_eq!(
        deployed.pulled_of(reference::RESOURCE),
        json!({ "resource": reference::RESOURCE, "changed": false, "files": [] }),
        "expected the unchanged structure pulled again with no file written, got {}",
        run.describe()
    );
    assert_eq!(
        sharing::keys(&json!(deployed.contributors)),
        vec![format!("user:{DANA}")],
        "expected Dana as the Contributor, got {}",
        run.describe()
    );
    assert!(
        deployed.shared_with.is_empty(),
        "expected the new Application shared with nobody, got {}",
        run.describe()
    );
    assert!(
        deployed.warnings.is_empty() && deployed.notes.is_empty(),
        "expected no warnings or notes from the deploy, got {}",
        run.describe()
    );
    assert!(deployed.body["disabled"].is_null(), "{}", run.describe());
    assert_eq!(
        before_deploy.differences(&deploy::project_tree(&dir)),
        Vec::<String>::new(),
        "expected an unchanged structure's deploy to write nothing in the project"
    );

    let run = builder
        .machine
        .run(&["versions", reference::APPLICATION, "--json"]);
    world.audit.keep_run(&run, "vibe versions incident-board");
    let versions = run.ok_json();
    assert_eq!(
        keys_of(&versions),
        [
            "address",
            "application",
            "latest_version",
            "serving_version",
            "versions",
        ],
        "expected the Versions listing shape, got {versions}"
    );
    assert_eq!(
        versions["application"],
        json!(reference::APPLICATION),
        "{versions}"
    );
    assert_eq!(
        versions["address"],
        json!(format!("{}.{}", reference::APPLICATION, DOMAIN)),
        "{versions}"
    );
    assert_eq!(versions["serving_version"], json!(1), "{versions}");
    assert_eq!(versions["latest_version"], json!(1), "{versions}");
    let listed = versions["versions"]
        .as_array()
        .unwrap_or_else(|| panic!("expected `versions` an array, got {versions}"));
    assert_eq!(listed.len(), 1, "{versions}");
    let one = &listed[0];
    assert_eq!(one["number"], json!(1), "{one}");
    assert_eq!(one["git_commit"], json!(commit), "{one}");
    assert_eq!(one["deployed_by"], json!(DANA), "{one}");
    assert_eq!(one["serving"], json!(true), "{one}");
    assert!(one["deployed_at"].is_string(), "{one}");

    // The deployed address serves Version 1, and the deployed own database
    // has no local note or local test row.
    let mut dana_browser = world.at.browser_as(DANA);
    let steps = world
        .at
        .sign_in(&mut dana_browser, reference::APPLICATION, "/incidents");
    let last = steps.last().unwrap_or_else(|| panic!("no steps"));
    world.audit.keep_response(
        &last.response,
        "Dana's GET /incidents on the first serving Version",
    );
    let incidents = reference::assert_http_incidents(
        &last.response,
        200,
        "Dana's GET /incidents on the first serving Version",
    );
    world.assert_no_notes(
        &incidents,
        local,
        "the deployed database after the first deploy",
    );
    let records = world.at.vm.records_of(&last.response);
    assert_eq!(
        records.request["application"],
        json!(reference::APPLICATION)
    );
    assert_eq!(records.request["user"], json!(DANA));
    assert_eq!(records.request["version"], json!(1));
    records.assert_host_saw_only(DANA, reference::APPLICATION);
    let dana_read_request = response_request(&last.response);

    let run = sharing::tool_json(
        &builder.machine,
        &["share", reference::APPLICATION, "--group", STAFF],
    );
    world
        .audit
        .keep_run(&run, "vibe share incident-board --group staff");
    let shared = sharing::assert_change_printed(&run, reference::APPLICATION);
    assert_eq!(
        sharing::keys(&shared["added"]),
        vec![format!("group:{STAFF}")],
        "expected Group staff added to sharing, got {shared}"
    );
    assert_eq!(shared["removed"], json!([]), "{shared}");
    assert_eq!(
        sharing::keys(&shared["visible_to"]["contributors"]),
        vec![format!("user:{DANA}")],
        "{shared}"
    );
    assert_eq!(
        sharing::keys(&shared["visible_to"]["shared_with"]),
        vec![format!("group:{STAFF}")],
        "{shared}"
    );
    world
        .audit
        .assert_project_clear(&dir, "step 5 after commit and deploy");
    world
        .audit
        .assert_machine_clear(&builder.machine, "step 5 Dana's machine");
    Deployment { dana_read_request }
}
