//! Non-Linux capability boundary: the child-subreaper primitive and its
//! parent-death companion are Linux-only, so the hidden supervisor entry
//! refuses without starting a command and the MCP keeps its direct CLI path.

use std::process::ExitCode;
use std::time::Duration;

/// The parent-death signal is not available here; a supervised CLI refuses
/// rather than running without the guarantee.
pub fn install_supervised_child(_expected_parent: Option<u32>) -> bool {
    false
}

/// The hidden Linux-only supervisor entry refuses on other platforms; it
/// never reports a cleanup timeout or fixed delay as confirmed completion.
pub fn run_process_supervisor(_grace: Duration, _command: Vec<String>) -> ExitCode {
    ExitCode::FAILURE
}
