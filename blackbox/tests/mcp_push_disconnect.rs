//! An approved MCP `vibe_push` to an existing Application whose local Git
//! stops consuming the pack before upload: EOF on MCP input must cancel it
//! cleanly, leaving no owned process and changing neither remote tip, push
//! history nor serving Version.
//!
//! Linux only: the fixture verifies `/proc/<pid>/stat`, `/proc/<pid>/exe`,
//! `/proc/<pid>/fd/0` and holds verified pidfds for every process it may
//! signal.

#![cfg(target_os = "linux")]
#![expect(
    dead_code,
    reason = "reuses the Linux pidfd process safety framework shared with mcp_disconnect_cleanup"
)]

#[path = "mcp_push_disconnect/fixture.rs"]
mod fixture;
#[path = "mcp_disconnect_cleanup/process.rs"]
mod process;
#[path = "mcp_disconnect_cleanup/readiness.rs"]
mod readiness;

#[test]
fn eof_during_local_git_pack_verification_of_an_approved_push_cancels_before_transmission() {
    fixture::run();
}
