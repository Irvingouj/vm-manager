//! An installation connected before the administrators' list keeps its
//! administrators (CONTRACT.md, "The administrators' list, and Group
//! information that is missing: Connecting OIDC names the first"): at the
//! first start of the program of this ticket the connection's Group is the
//! list's first entry, `{ "group": ... }`, with `added_by` `upgrade` and
//! `added_at` the time of the connection.
//!
//! "Connected before" is made by the program before the list
//! ([`BEFORE_THE_LIST`], built once and kept under `target/t62-earlier`):
//! it is started on a platform database, connected with
//! `administrators_group`, stopped, and the program under test is started
//! on the same platform database (`blackbox::history_earlier`, which runs
//! this test again in a process of its own with both programs at hand).
//! Nothing of the program's tables is read or written by the test.

use blackbox::administrators::{BEFORE_THE_LIST, BY_UPGRADE, PATH, keys};
use blackbox::api::parse_rfc3339;
use blackbox::connection::{Connection, put_oidc, setup_credential, shown};
use blackbox::history_earlier::with_programs;
use blackbox::oidc::Provider;
use blackbox::scenario::ADMINISTRATORS;
use blackbox::sessions::{ADA, GRACE, Installation, ada_administrator, grace, oidc_options};
use blackbox::sharing::expected;
use blackbox::tool::bearer;
use serde_json::Value;

fn get_json(at: &Installation, credential: &str, target: &str) -> Value {
    let answer = bearer(&at.vm, target, credential).send();
    assert_eq!(answer.status, 200, "{target}\n{}", shown(&answer, &[]));
    answer.json()
}

#[test]
fn a_platform_database_connected_before_the_list_keeps_its_group_as_the_first_entry() {
    // Red now: the program under test has no list (and the earlier program
    // is built the first time this runs, which takes a while).
    with_programs(
        "a_platform_database_connected_before_the_list_keeps_its_group_as_the_first_entry",
        &BEFORE_THE_LIST,
        |programs| {
            let at = Installation::unconnected(
                Provider::start(&[ada_administrator(), grace()]),
                &oidc_options(),
            );
            let setup = setup_credential(at.vm.platform());
            let connection = Connection::to(&at.provider);
            let secret = connection.secret().expose().to_owned();
            let connected = put_oidc(
                &at.vm,
                Some(setup.expose()),
                &connection.body_before_the_list(ADMINISTRATORS),
            );
            assert_eq!(
                connected.status,
                200,
                "the earlier program connects with administrators_group\n{}",
                shown(&connected, &[&secret])
            );
            let connected_at = connected.json()["connected_at"]
                .as_str()
                .and_then(parse_rfc3339)
                .unwrap_or_else(|| panic!("the earlier program's connected_at"));

            programs.use_current();
            let at = at.restarted();
            let ada = at.tool_credential_for(ADA);
            let me = get_json(&at, &ada, "/v1/me");
            assert_eq!(
                me["platform_administrator"], true,
                "a member of the Group is still a Platform administrator: {me}"
            );
            let list = get_json(&at, &ada, PATH)["administrators"].clone();
            assert_eq!(
                keys(&list),
                expected(&[&format!("group:{ADMINISTRATORS}")]),
                "{list}"
            );
            assert_eq!(list[0]["added_by"], BY_UPGRADE, "{list}");
            assert_eq!(
                list[0]["added_at"].as_str().and_then(parse_rfc3339),
                Some(connected_at),
                "added_at is the time of the connection: {list}"
            );
            let grace = at.tool_credential_for(GRACE);
            assert_eq!(
                get_json(&at, &grace, "/v1/me")["platform_administrator"],
                false
            );
            // Started again: nothing is added twice.
            let at = at.restarted();
            let ada = at.tool_credential_for(ADA);
            assert_eq!(get_json(&at, &ada, PATH)["administrators"], list);
        },
    );
}
