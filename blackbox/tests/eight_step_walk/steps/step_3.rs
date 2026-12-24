//! Step 3: sign Dana in separately as a Builder in `devops`, discover the
//! Resource with `vibe resources`, create `incident-board` from the template,
//! copy only the reference sources and test rows, run the real `vibe pull
//! devops`, `vibe generate --name notes` and `vibe check`, and compare the
//! generated output with the committed fixture.

use blackbox::generate::{self, Generated};
use blackbox::http::keys_of;
use blackbox::project::{self, Report, Tree};
use blackbox::reference;
use blackbox::tool::Machine;
use serde_json::json;

use crate::steps::{AdminSetup, Builder};
use crate::world::{CONTACT, DANA, DESCRIPTION, OWNER, World, has_group};

pub fn step_3_builder_creates_pulls_generates_and_checks(
    world: &mut World,
    admin: &AdminSetup,
) -> Builder {
    let machine = Machine::new();
    let signed_in = world.at.sign_in_tool(&machine, DANA);
    assert_eq!(signed_in["user"], json!(DANA), "{signed_in}");
    assert!(
        has_group(&signed_in["groups"], reference::RESOURCE),
        "expected Dana in Group devops, got {signed_in}"
    );
    assert_eq!(
        signed_in["platform_administrator"],
        json!(false),
        "{signed_in}"
    );
    world.audit.keep_text(
        "vibe sign-in as Dana",
        &signed_in.to_string(),
        "Dana's sign-in output",
    );
    let credential = machine.kept_credential(&world.at.vm);
    world.audit.add_tool_credential("Dana", credential.clone());
    assert_eq!(
        machine.credential_files().len(),
        1,
        "expected Dana's machine to keep one credential file"
    );

    let run = machine.run(&["whoami", "--json"]);
    world.audit.keep_run(&run, "vibe whoami as Dana");
    let who = run.ok_json();
    assert_eq!(who["user"], json!(DANA), "{who}");
    assert!(
        has_group(&who["groups"], reference::RESOURCE),
        "expected Dana's whoami to name devops, got {who}"
    );

    let run = machine.run(&["resources", "--json"]);
    world.audit.keep_run(&run, "vibe resources as Dana");
    let listed = run.ok_json();
    let resources = listed["resources"]
        .as_array()
        .unwrap_or_else(|| panic!("expected `resources` an array, got {listed}"));
    assert_eq!(
        resources.len(),
        1,
        "expected only devops registered, got {listed}"
    );
    let devops = &resources[0];
    assert_eq!(
        keys_of(devops),
        [
            "contact",
            "description",
            "kind",
            "name",
            "owner",
            "your_access",
        ],
        "expected the Resource listing shape, got {devops}"
    );
    assert_eq!(devops["name"], json!(reference::RESOURCE), "{devops}");
    assert_eq!(devops["kind"], json!("postgres"), "{devops}");
    assert_eq!(devops["description"], json!(DESCRIPTION), "{devops}");
    assert_eq!(devops["owner"], json!(OWNER), "{devops}");
    assert_eq!(devops["contact"], json!(CONTACT), "{devops}");
    assert_eq!(devops["your_access"], json!("read"), "{devops}");

    let created = project::new_project(&machine, reference::APPLICATION, &world.project.dir);
    assert_eq!(created["name"], json!(reference::APPLICATION), "{created}");
    assert!(
        created["files"]
            .as_array()
            .is_some_and(|files| files.iter().any(|f| f.as_str() == Some("manifest.ts"))),
        "expected the real `vibe new` template, got {created}"
    );
    world.audit.keep_text(
        "vibe new incident-board",
        &created.to_string(),
        "the new project's output",
    );
    assert_eq!(
        Tree::of(&world.project.dir).files(),
        project::template_files(),
        "expected the real template's files before the reference sources are added"
    );

    reference::copy_reference_sources(&world.project.dir);
    for relative in reference::reference_source_files() {
        assert!(
            world.project.path(&relative).is_file(),
            "expected reference source {relative} copied into the template project"
        );
    }
    for generated in [reference::PULLED_SCHEMA, reference::MIGRATION_SQL] {
        assert!(
            !world.project.path(generated).exists(),
            "expected {generated} to be written by the real commands, not copied"
        );
    }

    let dir = world.project.dir.to_str().unwrap_or_else(|| {
        panic!(
            "expected the project directory as UTF-8: {:?}",
            world.project.dir
        )
    });
    let run = machine.run(&["pull", reference::RESOURCE, "--project", dir, "--json"]);
    world.audit.keep_run(&run, "vibe pull devops");
    let pulled = run.ok_json();
    assert_eq!(pulled["resource"], json!(reference::RESOURCE), "{pulled}");
    assert_eq!(pulled["your_access"], json!("read"), "{pulled}");
    blackbox::structure::assert_fingerprint(&pulled["fingerprint"], "the pull of devops");
    let fingerprint = pulled["fingerprint"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let files = pulled["files"]
        .as_array()
        .unwrap_or_else(|| panic!("expected `files` an array, got {pulled}"));
    assert_eq!(files.len(), 3, "{pulled}");
    assert!(
        files.iter().all(|file| file["changed"] == json!(true)),
        "expected all three pulled files written, got {pulled}"
    );
    assert_eq!(
        pulled["test_users"],
        json!({
            "file": reference::DEV_JSON,
            "changed": true,
            "grant": { "group": "builder", "resource": reference::RESOURCE, "access": "read" },
        }),
        "expected the Builder's read Grant copied into vibe.dev.json, got {pulled}"
    );
    reference::assert_reference_dev_users(&world.project.dir);
    reference::assert_pulled_matches_fixture(&world.project.dir);

    let run = generate::generate(
        &machine,
        &world.project.dir,
        &["--name", reference::MIGRATION_NAME],
    );
    world.audit.keep_run(&run, "vibe generate --name notes");
    let made = Generated::made(&run, &world.project.dir);
    assert_eq!(made.name, reference::MIGRATION_TAG);
    assert_eq!(made.file, reference::MIGRATION_SQL);
    reference::assert_generated_migration_matches_fixture(&world.project.dir);

    let before_check = Tree::of(&world.project.dir);
    let run = project::check(&machine, &world.project.dir);
    world.audit.keep_run(&run, "vibe check");
    let report = Report::clean(&run);
    assert_eq!(report.body["ok"], json!(true), "{}", run.describe());
    assert_eq!(
        before_check.differences(&Tree::of(&world.project.dir)),
        Vec::<String>::new(),
        "expected `vibe check` to write nothing in the project"
    );

    world
        .audit
        .assert_project_clear(&world.project.dir, "step 3 after pull, generate and check");
    world
        .audit
        .assert_machine_clear(&admin.machine, "step 3 Ada's machine");
    world
        .audit
        .assert_machine_clear(&machine, "step 3 Dana's machine");

    Builder {
        machine,
        tool_credential: credential,
        fingerprint,
    }
}
