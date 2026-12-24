//! Step 2: the setup credential connects OIDC through the real tool; Ada
//! signs in as a Platform administrator, registers the shared database
//! `devops` through the tool and grants Group `devops` read access, and the
//! resulting Resource and Grant are verified with credentials kept out of
//! diagnostics and project files.

use blackbox::DOMAIN;
use blackbox::connection::{self, Connection};
use blackbox::http::keys_of;
use blackbox::reference;
use blackbox::scenario;
use blackbox::sessions;
use blackbox::tool::Machine;
use serde_json::json;

use crate::steps::{AdminSetup, StartEvidence};
use crate::world::{CONTACT, DESCRIPTION, OWNER, World, has_group};

const READ_PASSWORD: &str = "VIBE_RESOURCE_READ_PASSWORD";

pub fn step_2_setup_connects_oidc_and_registers(
    world: &mut World,
    start: &StartEvidence,
) -> AdminSetup {
    assert_eq!(
        start.sign_in, "none",
        "expected the walk to start with sign-in unconnected"
    );
    let connection = Connection::to(&world.at.provider);
    let setup = connection::setup_credential(world.at.vm.platform());
    world
        .audit
        .add_connection_marker("the setup credential", setup.expose().to_owned());
    let machine = Machine::new();
    let run = connection::connect_with_setup(&machine, &world.at.vm, &setup, &connection, true);
    world
        .audit
        .keep_run(&run, "vibe admin connect-oidc with the setup credential");
    let printed = run.ok_json();
    assert_eq!(
        printed["issuer"],
        json!(connection.issuer),
        "expected the connected issuer, got {printed}"
    );
    assert_eq!(
        printed["client_id"],
        json!(connection.client_id),
        "expected the connected client id, got {printed}"
    );
    assert_eq!(
        printed["connected_by"],
        json!("setup-credential"),
        "expected the connection made with the setup credential, got {printed}"
    );
    assert!(
        blackbox::administrators::keys(&printed["administrators"])
            .contains(&format!("group:{}", scenario::ADMINISTRATORS)),
        "expected the administrators' Group on the connection, got {printed}"
    );

    let after = connection::installation_of(&world.at.vm);
    world
        .audit
        .keep_response(&after, "GET /v1/installation after OIDC is connected");
    reference::assert_http_json_response(&after, 200, "GET /v1/installation after connect");
    assert_eq!(
        after.json(),
        json!({
            "domain": DOMAIN,
            "sign_in": "oidc",
            "sign_in_address": world.at.auth_origin(),
        }),
        "expected the installation to say OIDC is connected"
    );

    let signed_in = world.at.sign_in_tool(&machine, sessions::ADA);
    assert_eq!(signed_in["user"], json!(sessions::ADA), "{signed_in}");
    assert!(
        has_group(&signed_in["groups"], scenario::ADMINISTRATORS),
        "expected Ada in the administrators' Group, got {signed_in}"
    );
    assert_eq!(
        signed_in["platform_administrator"],
        json!(true),
        "{signed_in}"
    );
    world.audit.keep_text(
        "vibe sign-in as Ada",
        &signed_in.to_string(),
        "Ada's sign-in output",
    );
    let credential = machine.kept_credential(&world.at.vm);
    world.audit.add_tool_credential("Ada", credential);
    assert_eq!(
        machine.credential_files().len(),
        1,
        "expected Ada's machine to keep one credential file"
    );

    let run = machine.run(&["whoami", "--json"]);
    world.audit.keep_run(&run, "vibe whoami as Ada");
    let who = run.ok_json();
    assert_eq!(who["user"], json!(sessions::ADA), "{who}");
    assert_eq!(who["platform_administrator"], json!(true), "{who}");
    assert!(
        has_group(&who["groups"], scenario::ADMINISTRATORS),
        "expected Ada's whoami to name the administrators' Group, got {who}"
    );

    let host = world.db.host();
    let port = world.db.port().to_string();
    let database = world.db.name().to_owned();
    let role = world.db.reader.role.clone();
    let password = world.db.reader.password().to_owned();
    let env = [(READ_PASSWORD, password.as_str())];
    let run = machine.run_with_env(
        &[
            "admin",
            "resource",
            "register",
            reference::RESOURCE,
            "--kind",
            "postgres",
            "--description",
            DESCRIPTION,
            "--owner",
            OWNER,
            "--contact",
            CONTACT,
            "--host",
            host.as_str(),
            "--port",
            port.as_str(),
            "--database",
            database.as_str(),
            "--read-role",
            role.as_str(),
            "--json",
        ],
        &env,
    );
    world
        .audit
        .keep_run(&run, "vibe admin resource register devops");
    let registered = run.ok_json();
    assert_eq!(
        registered["name"],
        json!(reference::RESOURCE),
        "{registered}"
    );
    assert_eq!(registered["kind"], json!("postgres"), "{registered}");
    assert_eq!(
        registered["description"],
        json!(DESCRIPTION),
        "{registered}"
    );
    assert_eq!(registered["owner"], json!(OWNER), "{registered}");
    assert_eq!(registered["contact"], json!(CONTACT), "{registered}");
    assert_eq!(
        registered["created_by"],
        json!(sessions::ADA),
        "{registered}"
    );
    assert_eq!(registered["warnings"], json!([]), "{registered}");

    let run = machine.run(&[
        "admin",
        "grant",
        reference::RESOURCE,
        "--group",
        reference::RESOURCE,
        "--access",
        "read",
        "--json",
    ]);
    world
        .audit
        .keep_run(&run, "vibe admin grant devops --group devops --access read");
    let granted = run.ok_json();
    assert_eq!(granted["resource"], json!(reference::RESOURCE), "{granted}");
    assert_eq!(granted["group"], json!(reference::RESOURCE), "{granted}");
    assert_eq!(granted["source"], json!("directory"), "{granted}");
    assert_eq!(granted["access"], json!("read"), "{granted}");
    assert_eq!(granted["changed"], json!(true), "{granted}");
    assert!(granted["was"].is_null(), "{granted}");

    let run = machine.run(&["admin", "resources", reference::RESOURCE, "--json"]);
    world.audit.keep_run(&run, "vibe admin resources devops");
    let view = run.ok_json();
    assert_eq!(
        keys_of(&view),
        [
            "contact",
            "created_at",
            "created_by",
            "description",
            "grants",
            "grants_more",
            "kind",
            "location",
            "logins",
            "name",
            "owner",
            "problem",
            "usable",
        ],
        "expected the Resource as an administrator reads it, got {view}"
    );
    assert_eq!(view["name"], json!(reference::RESOURCE), "{view}");
    assert_eq!(view["kind"], json!("postgres"), "{view}");
    assert_eq!(view["description"], json!(DESCRIPTION), "{view}");
    assert_eq!(view["owner"], json!(OWNER), "{view}");
    assert_eq!(view["contact"], json!(CONTACT), "{view}");
    assert_eq!(view["created_by"], json!(sessions::ADA), "{view}");
    blackbox::api::assert_recent_rfc3339(&view["created_at"], 300, "the Resource's created_at");
    assert_eq!(view["usable"], json!(true), "{view}");
    assert!(view["problem"].is_null(), "{view}");
    assert_eq!(
        view["logins"],
        json!({ "read": true, "write": false, "structure": false }),
        "{view}"
    );
    assert!(view["location"].is_null(), "{view}");
    assert_eq!(view["grants_more"], json!(0), "{view}");
    let grants = view["grants"]
        .as_array()
        .unwrap_or_else(|| panic!("expected `grants` an array, got {view}"));
    assert_eq!(grants.len(), 1, "{view}");
    let grant = &grants[0];
    assert_eq!(grant["group"], json!(reference::RESOURCE), "{grant}");
    assert_eq!(grant["source"], json!("directory"), "{grant}");
    assert_eq!(grant["access"], json!("read"), "{grant}");
    assert_eq!(grant["granted_by"], json!(sessions::ADA), "{grant}");
    assert!(grant["granted_at"].is_string(), "{grant}");
    blackbox::api::assert_recent_rfc3339(&grant["granted_at"], 300, "the Grant's granted_at");

    let run = machine.run(&[
        "admin",
        "grants",
        "--resource",
        reference::RESOURCE,
        "--json",
    ]);
    world
        .audit
        .keep_run(&run, "vibe admin grants --resource devops");
    let listed = run.ok_json();
    assert_eq!(
        blackbox::resources::member_names(&listed),
        ["grants", "grants_more"],
        "expected the Grants listing, got {listed}"
    );
    assert_eq!(listed["grants_more"], json!(0), "{listed}");
    assert_eq!(
        blackbox::resources::without_who_and_when(&listed["grants"]),
        json!([{ "group": reference::RESOURCE, "access": "read" }]),
        "expected the read Grant for Group devops, got {listed}"
    );
    let entry = &listed["grants"][0];
    assert_eq!(entry["granted_by"], json!(sessions::ADA), "{entry}");
    blackbox::api::assert_recent_rfc3339(&entry["granted_at"], 300, "the listed Grant");

    // Credentials out of diagnostics and the platform database's clear
    // columns in step 2.
    world.audit.assert_diagnostics_clear("step 2 diagnostics");
    world
        .audit
        .assert_machine_clear(&machine, "step 2 Ada's machine");
    world
        .audit
        .assert_platform_db_clear(world.at.vm.platform(), "step 2");
    world
        .audit
        .assert_program_log_clear(&world.at, "step 2 credentials");

    AdminSetup { machine }
}
