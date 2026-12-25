//! A real Postgres the test starts directly and holds until reaped: the
//! test's own child, in the test's process group (never its leader), watched
//! by the rig's memory cap and cleaned up with direct signals only.

#![cfg(target_os = "linux")]

use std::fs;
use std::path::Path;
use std::process::{Child, Command};
use std::time::Duration;

/// Whether the real `postmaster.pid` says Postgres is ready (line 8).
pub(super) fn postmaster_is_ready(file: &Path) -> bool {
    fs::read_to_string(file).is_ok_and(|text| {
        text.lines()
            .nth(7)
            .is_some_and(|line| line.trim() == "ready")
    })
}

/// Whether `path` resolves (following links) to the folder `expected`.
pub(super) fn resolves_to(path: &Path, expected: &Path) -> bool {
    matches!(
        (fs::canonicalize(path), fs::canonicalize(expected)),
        (Ok(path), Ok(expected)) if path == expected
    )
}

/// Waits for the project's real `postmaster.pid` to name `pid`, show a live
/// process in the project's data folder and be ready.
pub(super) fn wait_until_ready(dir: &Path, data: &Path, pid: u32) {
    blackbox::wait::until(
        "the real Postgres of the project to be ready",
        Duration::from_secs(60),
        Duration::from_millis(50),
        || {
            let found = blackbox::local::postmaster_of(dir)?;
            (found.pid == pid
                && blackbox::project::is_running(found.pid)
                && postmaster_is_ready(&found.file)
                && resolves_to(&found.data, data))
            .then_some(())
        },
    );
}

/// A real Postgres the test spawns directly and holds until reaped, cleaning
/// it up on panic with direct signals to that child only (never its group).
pub(super) struct HeldPostgres {
    child: Option<Child>,
    /// Watched for the child's entire lifetime, until after it is reaped.
    _watch: blackbox::memory_cap::Watch,
}

impl HeldPostgres {
    pub(super) fn spawn(data: &Path, port: u16) -> Self {
        let program = Path::new(&blackbox::local::local_postgres_bin()).join("postgres");
        let port = port.to_string();
        let child = Command::new(program)
            .args([
                "-D",
                data.to_str().expect("the data folder is UTF-8"),
                "-p",
                port.as_str(),
                "-c",
                "listen_addresses=127.0.0.1",
                "-c",
                "unix_socket_directories=",
            ])
            .current_dir(data)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("start the real Postgres");
        let watch = blackbox::memory_cap::Watch::start(child.id());
        Self {
            child: Some(child),
            _watch: watch,
        }
    }

    pub(super) fn pid(&self) -> u32 {
        self.child.as_ref().expect("the real Postgres is held").id()
    }

    pub(super) fn still_running(&mut self) -> bool {
        self.child
            .as_mut()
            .is_some_and(|child| child.try_wait().expect("check the real Postgres").is_none())
    }

    /// Waits for the held child after the tool returned and disarms the
    /// guard (the child is reaped).
    pub(super) fn wait_and_disarm(&mut self) -> std::process::ExitStatus {
        let child = self.child.as_mut().expect("the real Postgres is held");
        let seen = blackbox::wait::poll_until(
            Duration::from_secs(15),
            Duration::from_millis(20),
            || child.try_wait(),
            |seen| matches!(seen, Ok(Some(_))),
        );
        match seen {
            Ok(Some(status)) => {
                self.child = None;
                status
            }
            other => panic!(
                "expected the held real Postgres to be reaped after local.reset, got {other:?}"
            ),
        }
    }
}

impl Drop for HeldPostgres {
    fn drop(&mut self) {
        let Some(child) = self.child.as_mut() else {
            return;
        };
        let pid = child.id();
        match child.try_wait() {
            Ok(Some(_)) | Err(_) => return,
            Ok(None) => {}
        }
        // Only direct signals to this child: never its process group.
        blackbox::engine_process::signal(pid, "INT");
        let ended = blackbox::wait::eventually_every(
            Duration::from_secs(15),
            Duration::from_millis(50),
            || matches!(child.try_wait(), Ok(Some(_))),
        );
        if !ended {
            drop(child.kill());
            // The direct SIGKILL was sent; no unbounded wait hangs the test
            // (a normal real Postgres reaps immediately). Drop the handle if
            // it is still not reaped at the bound.
            let _reaped = blackbox::wait::poll_until(
                Duration::from_secs(5),
                Duration::from_millis(20),
                || child.try_wait(),
                |seen| matches!(seen, Ok(Some(_))),
            );
            self.child = None;
        }
    }
}
