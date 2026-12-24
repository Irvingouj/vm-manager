//! The eight steps of the walk. Each step returns the named evidence the
//! later steps need, rather than filling a mutable bag of defaults.

use blackbox::tool::Machine;

use crate::operation_log::LogSummary;

pub mod step_1;
pub mod step_2;
pub mod step_3;
pub mod step_4;
pub mod step_5;
pub mod step_6;
pub mod step_7;
pub mod step_8;

pub use step_1::step_1_observe_unconnected;
pub use step_2::step_2_setup_connects_oidc_and_registers;
pub use step_3::step_3_builder_creates_pulls_generates_and_checks;
pub use step_4::step_4_local_stand_in_run_preserves_local_note;
pub use step_5::step_5_commit_deploy_and_verify_first_version;
pub use step_6::step_6_grace_writes_edits_and_reads_history;
pub use step_7::step_7_hedy_finds_app_on_dashboard_and_with_her_tool;
pub use step_8::step_8_refusals_hostile_fixtures_and_operation_log;

/// What step 1 observed: the installation's sign-in state.
pub struct StartEvidence {
    pub sign_in: String,
}

/// Ada's administrator machine.
pub struct AdminSetup {
    pub machine: Machine,
}

/// Dana's Builder machine, its real tool credential and the pulled
/// structure's fingerprint.
pub struct Builder {
    pub machine: Machine,
    pub tool_credential: String,
    pub fingerprint: String,
}

/// What the local stand-in run added and preserved as evidence.
pub struct LocalEvidence {
    pub note_body: String,
    pub local_incident_ids: Vec<u64>,
    pub local_incident_titles: Vec<String>,
}

/// The deployed Application's first request after deploy, used to match the
/// Operation log.
pub struct Deployment {
    pub dana_read_request: String,
}

/// Grace's shared-incident writes and observed Change history evidence.
pub struct GraceNotes {
    pub initial_request: String,
    pub create_request: String,
    pub update_request: String,
    pub final_request: String,
    pub history_request: String,
    pub note_id: u64,
    pub original_body: String,
    pub updated_body: String,
}

/// Hedy's separate tool machine, and the actual request that opened the
/// Application from the Dashboard link.
pub struct HedyVisit {
    pub open_request: String,
    pub machine: Machine,
}

/// The completed walk's Operation log counts, after every entry was checked.
pub struct Completed {
    pub summary: LogSummary,
}
