//! The per-command supervisor for MCP-managed commands (ADR 0048).
//!
//! On Linux every MCP-managed command except sign-in runs as
//! `MCP -> supervisor -> CLI`: the supervisor is this executable under the
//! hidden `--vibe-process-supervisor` entry, owns only that command's tree as
//! a child subreaper, reaps the CLI and every adopted descendant, and reports
//! one bounded terminal record over a private control connection. The CLI
//! asks the kernel for a parent-death signal when it starts, so a supervisor
//! that dies does not leave the CLI running unowned. On platforms without
//! the Linux child-subreaper primitive the MCP keeps its direct CLI child
//! path; no timeout or fixed delay is reported as confirmed completion there,
//! and a forced non-Linux direct stop reports an explicit failure because it
//! cannot prove detached descendants ended.
//!
//! The Linux implementation is split into the child-side supervisor
//! (`linux/child.rs`), the MCP parent-side owner (`linux/parent.rs`), and the
//! shared control-record codec and accumulator (`record.rs`). Non-Linux
//! builds use `unsupported.rs` for the same entry points.

use std::time::Duration;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod record;
#[cfg(not(target_os = "linux"))]
mod unsupported;

pub const SUPERVISOR_FLAG: &str = "vibe-process-supervisor";
pub const SUPERVISOR_GRACE_FLAG: &str = "vibe-supervisor-grace";
pub const SUPERVISED_CHILD_FLAG: &str = "vibe-supervised-child";
pub const SUPERVISED_PARENT_FLAG: &str = "vibe-supervised-parent";

/// One shared deadline helper: an instant `limit` from now.
pub(crate) fn within(limit: Duration) -> tokio::time::Instant {
    tokio::time::Instant::now() + limit
}

const CLEANUP_UNCONFIRMED: &str =
    "The command's process cleanup could not be confirmed. Check its outcome before retrying.";

/// A completion failure with whatever CLI outcome was observed, preserved
/// separately for the Linux failure message and never reported as success.
#[derive(Debug, thiserror::Error)]
#[error("the command's process cleanup could not be confirmed")]
pub(crate) struct CleanupFailure {
    #[cfg(target_os = "linux")]
    status: Option<record::CliCompletion>,
}

impl CleanupFailure {
    pub(crate) fn unconfirmed() -> Self {
        Self {
            #[cfg(target_os = "linux")]
            status: None,
        }
    }

    #[cfg(target_os = "linux")]
    pub(crate) fn with_status(status: Option<record::CliCompletion>) -> Self {
        Self { status }
    }

    /// The failure's words for the tool response; Linux includes any known
    /// CLI outcome without changing the generic non-Linux capability text.
    pub(crate) fn words(&self) -> String {
        #[cfg(target_os = "linux")]
        {
            match self.status {
                Some(record::CliCompletion::Exited { code }) => format!(
                    "The command ended with exit code {code}, but its process cleanup could not be confirmed. Check its outcome before retrying."
                ),
                Some(record::CliCompletion::Signaled { signal }) => format!(
                    "The command ended by signal {signal}, but its process cleanup could not be confirmed. Check its outcome before retrying."
                ),
                Some(record::CliCompletion::StartFailed | record::CliCompletion::StatusLost)
                | None => CLEANUP_UNCONFIRMED.to_owned(),
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            CLEANUP_UNCONFIRMED.to_owned()
        }
    }
}

#[cfg(target_os = "linux")]
pub(crate) use linux::{Supervised, stop_limit};
#[cfg(target_os = "linux")]
pub use linux::{install_supervised_child, run_process_supervisor};
#[cfg(target_os = "linux")]
pub(crate) use record::CliCompletion;
#[cfg(not(target_os = "linux"))]
pub use unsupported::{install_supervised_child, run_process_supervisor};
