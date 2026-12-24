//! The single-installation eight-step demonstration (`blackbox/CONTRACT.md`,
//! "One installation, from setup to the Operation log"), as one black-box test
//! on a fresh installation: the real `vibe` program, the real Postgres and a
//! local OIDC provider throughout, with no stand-in sign-in and no platform
//! database records inserted directly.
//!
//! The eight steps run in order on the same installation:
//! 1. start with sign-in unconnected and observe `/v1/installation`;
//! 2. connect OIDC with the setup credential, sign Ada in as a Platform
//!    administrator, register `devops` and grant Group `devops` read;
//! 3. sign Dana in separately, discover `devops`, create `incident-board` from
//!    the real template, copy the reference sources, pull `devops`, generate
//!    the own migration and pass `vibe check`;
//! 4. run that project against local stand-ins, let `builder` add a distinct
//!    local note and see `outsider` refused `no-grant`;
//! 5. commit and deploy that same project as Dana, verify Version 1 serving,
//!    its commit, migration and address, and that no local note was deployed;
//! 6. sign Grace in separately, read the shared open incidents, add and edit a
//!    note, and read its Change history with the exact originating requests;
//! 7. sign Hedy in separately to the Dashboard, find `incident-board` through
//!    Group sharing, open the Dashboard's link without a second provider
//!    authorization, see Grace's edited note, and list the same Application
//!    with Hedy's own tool;
//! 8. refuse Mallory (access, no read Grant) with `no-grant`, install separate
//!    fixture Applications for an undeclared Resource and a forged Trusted
//!    context, verify no extra access and that refused marker SQL never
//!    reaches Postgres, and read the Operation log through `vibe admin
//!    operation-log --json` as Ada to match every gateway request.
//!
//! The support modules under `eight_step_walk/` hold the credential audit,
//! the Operation log expectations and assertions, and the eight step
//! functions. Each step returns named evidence passed to the later steps.

#[path = "eight_step_walk/audit.rs"]
mod audit;
#[path = "eight_step_walk/operation_log.rs"]
mod operation_log;
#[path = "eight_step_walk/steps/mod.rs"]
mod steps;
#[path = "eight_step_walk/world.rs"]
mod world;

use world::World;

#[test]
fn one_installation_from_setup_to_the_operation_log() {
    let mut world = World::start();
    let start = steps::step_1_observe_unconnected(&mut world);
    let admin = steps::step_2_setup_connects_oidc_and_registers(&mut world, &start);
    let builder = steps::step_3_builder_creates_pulls_generates_and_checks(&mut world, &admin);
    let local = steps::step_4_local_stand_in_run_preserves_local_note(&mut world, &builder);
    let deployment =
        steps::step_5_commit_deploy_and_verify_first_version(&mut world, &builder, &local);
    let grace = steps::step_6_grace_writes_edits_and_reads_history(&mut world, &deployment, &local);
    let hedy = steps::step_7_hedy_finds_app_on_dashboard_and_with_her_tool(
        &mut world, &admin, &builder, &grace, &local,
    );
    let completed = steps::step_8_refusals_hostile_fixtures_and_operation_log(
        &mut world,
        &admin,
        &builder,
        &local,
        &deployment,
        &grace,
        &hedy,
    );
    assert_eq!(
        completed.summary.gateway_requests, 12,
        "expected all twelve actual gateway response request ids to be checked"
    );
    assert_eq!(
        completed.summary.gateway_entries, 20,
        "expected the exact gateway Operation log entries to be checked"
    );
    assert_eq!(
        completed.summary.pull_entries, 3,
        "expected all three structure pull entries to be checked"
    );
    assert_eq!(
        completed.summary.no_request_entries, 4,
        "expected the fixture's four no-request entries to be checked"
    );
}
