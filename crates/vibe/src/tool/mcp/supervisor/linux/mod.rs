//! Linux-only supervisor pieces: the child-side process supervisor and the
//! MCP parent-side owner of one supervisor process.

mod child;
mod control;
mod parent;

use std::time::Duration;

pub(crate) const SUPERVISOR_ARGUMENT: &str = "--vibe-process-supervisor";
pub(crate) const SUPERVISOR_GRACE_ARGUMENT: &str = "--vibe-supervisor-grace";
pub(crate) const SUPERVISED_CHILD_ARGUMENT: &str = "--vibe-supervised-child";
pub(crate) const SUPERVISED_PARENT_ARGUMENT: &str = "--vibe-supervised-parent";

/// The supervisor's cleanup bound after the CLI is reaped or forced.
pub(crate) const CLEANUP_WAIT: Duration = Duration::from_secs(10);
/// Extra time the parent MCP gives the supervisor to report and exit. The
/// parent deadline including this margin is authoritative over the child-side
/// bounded record send, which is only a standalone backstop.
pub(crate) const REPORT_MARGIN: Duration = Duration::from_secs(2);
/// Parent-side bound for collecting a terminal record after the output pipe
/// closed; authoritative over the child-side bounded record send backstop.
pub(crate) const FINISH_WAIT: Duration = Duration::from_secs(5);
/// Bound for forcing and reaping a failed supervisor process.
pub(crate) const FORCE_REAP_WAIT: Duration = Duration::from_secs(2);

pub use child::{install_supervised_child, run_process_supervisor};
pub(crate) use parent::{Supervised, stop_limit};
