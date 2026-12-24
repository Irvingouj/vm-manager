//! Verification of the MCP -> CLI -> (node, optional guard leader) -> child
//! process chain: snapshots, pidfds opened before re-reading, and the
//! ancestry, group, session and executable assertions.

use std::os::fd::OwnedFd;
use std::path::Path;

use super::process::{ProcSnapshot, ProcessHandle, open_pidfd, read_pid};

#[derive(Clone, Copy, Debug)]
pub(super) struct SessionGroups {
    mcp: u32,
    cli: u32,
    tool: u32,
}

#[derive(Debug)]
pub(super) struct VerifiedProcesses {
    pub(super) mcp: ProcessHandle,
    pub(super) cli: ProcessHandle,
    pub(super) node: ProcessHandle,
    pub(super) child: ProcessHandle,
    /// Present when node joined a separate guard process's group instead of
    /// leading its own group.
    pub(super) guard_leader: Option<ProcessHandle>,
    mcp_group: u32,
    cli_group: u32,
    tool_group: u32,
}

impl VerifiedProcesses {
    pub(super) fn groups(&self) -> SessionGroups {
        SessionGroups {
            mcp: self.mcp_group,
            cli: self.cli_group,
            tool: self.tool_group,
        }
    }

    pub(super) fn all_gone(&self) -> bool {
        !self.cli.running()
            && !self.node.running()
            && !self.child.running()
            && self
                .guard_leader
                .as_ref()
                .is_none_or(|leader| !leader.running())
    }

    pub(super) fn state_summary(&self) -> String {
        let guard_leader = self.guard_leader.as_ref().map_or_else(
            || "none".to_owned(),
            |leader| format!("{} (pid {})", leader.running(), leader.id.pid),
        );
        format!(
            "cli={} (pid {}), node={} (pid {}), child={} (pid {}), guard_leader={guard_leader}",
            self.cli.running(),
            self.cli.id.pid,
            self.node.running(),
            self.node.id.pid,
            self.child.running(),
            self.child.id.pid,
        )
    }
}

/// Pidfds opened for one process chain, before the chain is re-verified.
struct OpenedPidfds {
    mcp: OwnedFd,
    cli: OwnedFd,
    node: OwnedFd,
    child: OwnedFd,
    guard_leader: Option<OwnedFd>,
}

/// One complete MCP -> CLI -> (node, optional guard leader) -> child process
/// chain and the executable identities it must have.
pub(super) struct ProcessChain<'a> {
    mcp: ProcSnapshot,
    cli: ProcSnapshot,
    node: ProcSnapshot,
    child: ProcSnapshot,
    /// Present when node joined a separate guard process's group instead of
    /// leading its own group.
    guard_leader: Option<ProcSnapshot>,
    shell: &'a Path,
    sleep: &'a Path,
}

impl<'a> ProcessChain<'a> {
    fn read(
        mcp_pid: u32,
        records: &Path,
        shell: &'a Path,
        sleep: &'a Path,
    ) -> Result<Self, String> {
        let cli_pid = read_pid(&records.join("cli.pid"))?;
        let node_pid = read_pid(&records.join("node.pid"))?;
        let child_pid = read_pid(&records.join("child.pid"))?;
        let mcp = ProcSnapshot::read(mcp_pid, "MCP")?;
        let cli = ProcSnapshot::read(cli_pid, "CLI")?;
        let node = ProcSnapshot::read(node_pid, "node")?;
        let child = ProcSnapshot::read(child_pid, "child")?;
        let guard_leader_pid = (node.group != node.pid).then_some(node.group);
        let guard_leader = match guard_leader_pid {
            Some(pid) => Some(ProcSnapshot::read(pid, "guard leader")?),
            None => None,
        };
        Ok(Self {
            mcp,
            cli,
            node,
            child,
            guard_leader,
            shell,
            sleep,
        })
    }

    fn reread(&self) -> Result<Self, String> {
        let mcp = ProcSnapshot::read(self.mcp.pid, "MCP")?;
        let cli = ProcSnapshot::read(self.cli.pid, "CLI")?;
        let node = ProcSnapshot::read(self.node.pid, "node")?;
        let child = ProcSnapshot::read(self.child.pid, "child")?;
        let guard_leader = match self.guard_leader.as_ref() {
            Some(leader) => Some(ProcSnapshot::read(leader.pid, "guard leader")?),
            None => None,
        };
        Ok(Self {
            mcp,
            cli,
            node,
            child,
            guard_leader,
            shell: self.shell,
            sleep: self.sleep,
        })
    }

    fn validate(&self, mcp_pid: u32, other: Option<SessionGroups>) -> Result<(), String> {
        if self.mcp.pid != mcp_pid {
            return Err(format!(
                "MCP snapshot is for {}, not {mcp_pid}",
                self.mcp.pid
            ));
        }
        self.validate_ancestry()?;
        self.validate_groups(other)?;
        self.validate_guard_leader()?;
        self.validate_executables()
    }

    fn validate_ancestry(&self) -> Result<(), String> {
        if self.cli.parent != self.mcp.pid {
            return Err(format!(
                "CLI {} has parent {}, expected MCP {}",
                self.cli.pid, self.cli.parent, self.mcp.pid
            ));
        }
        if self.node.parent != self.cli.pid {
            return Err(format!(
                "node {} has parent {}, expected CLI {}",
                self.node.pid, self.node.parent, self.cli.pid
            ));
        }
        if self.child.parent != self.node.pid {
            return Err(format!(
                "child {} has parent {}, expected node {}",
                self.child.pid, self.child.parent, self.node.pid
            ));
        }
        Ok(())
    }

    fn validate_groups(&self, other: Option<SessionGroups>) -> Result<(), String> {
        if self.cli.group != self.cli.pid {
            return Err(format!(
                "CLI {} is in group {}, expected its own group",
                self.cli.pid, self.cli.group
            ));
        }
        if self.cli.group == self.mcp.group {
            return Err(format!(
                "CLI {} shares the MCP's group {}",
                self.cli.pid, self.mcp.group
            ));
        }
        let tool_group = self.node.group;
        if tool_group == self.cli.group {
            return Err(format!(
                "node {} shares CLI {}'s group {tool_group}",
                self.node.pid, self.cli.pid
            ));
        }
        if tool_group == self.mcp.group {
            return Err(format!(
                "node {} shares the MCP's group {tool_group}",
                self.node.pid
            ));
        }
        if tool_group == self.node.pid {
            if let Some(leader) = &self.guard_leader {
                return Err(format!(
                    "node {} leads its own group {tool_group}, so guard leader {} was unexpected",
                    self.node.pid, leader.pid
                ));
            }
        } else {
            let Some(leader) = &self.guard_leader else {
                return Err(format!(
                    "node {} is in group {tool_group}, whose leader {tool_group} was not read",
                    self.node.pid
                ));
            };
            if leader.pid != tool_group {
                return Err(format!(
                    "guard leader {} is not the leader of node {}'s group {tool_group}",
                    leader.pid, self.node.pid
                ));
            }
            if leader.group != leader.pid {
                return Err(format!(
                    "guard leader {} is in group {}, expected its own group",
                    leader.pid, leader.group
                ));
            }
        }
        if self.child.group != tool_group {
            return Err(format!(
                "child {} is in group {}, expected node {}'s group {tool_group}",
                self.child.pid, self.child.group, self.node.pid
            ));
        }
        if let Some(other) = other {
            self.validate_isolation(other)?;
        }
        Ok(())
    }

    fn validate_isolation(&self, other: SessionGroups) -> Result<(), String> {
        let tool_group = self.node.group;
        if tool_group == other.tool {
            return Err(format!(
                "session tool group {tool_group} is the other session's tool group"
            ));
        }
        if tool_group == other.cli {
            return Err(format!(
                "session tool group {tool_group} is the other session's CLI group"
            ));
        }
        if tool_group == other.mcp {
            return Err(format!(
                "session tool group {tool_group} is the other session's MCP group"
            ));
        }
        if other.tool == self.cli.group {
            return Err(format!(
                "the other session's tool group {} is this session's CLI group",
                other.tool
            ));
        }
        if other.tool == self.mcp.group {
            return Err(format!(
                "the other session's tool group {} is this session's MCP group",
                other.tool
            ));
        }
        if self.cli.group == other.cli {
            return Err(format!(
                "this session's CLI group {} is the other session's CLI group",
                self.cli.group
            ));
        }
        Ok(())
    }

    fn validate_guard_leader(&self) -> Result<(), String> {
        let Some(leader) = &self.guard_leader else {
            return Ok(());
        };
        if self.node.group == self.node.pid {
            // validate_groups already refused the unexpected leader.
            return Ok(());
        }
        if leader.parent != self.cli.pid {
            return Err(format!(
                "guard leader {} has parent {}, expected CLI {}",
                leader.pid, leader.parent, self.cli.pid
            ));
        }
        if leader.exe.as_path() != self.mcp.exe.as_path() {
            return Err(format!(
                "guard leader executable {} does not match the MCP/CLI executable {}",
                leader.exe.display(),
                self.mcp.exe.display()
            ));
        }
        if leader.pid == self.cli.pid || leader.pid == self.node.pid || leader.pid == self.child.pid
        {
            return Err(format!(
                "guard leader {} is not distinct from CLI {} node {} or child {}",
                leader.pid, self.cli.pid, self.node.pid, self.child.pid
            ));
        }
        Ok(())
    }

    fn validate_executables(&self) -> Result<(), String> {
        if self.cli.exe.as_path() != self.mcp.exe.as_path() {
            return Err(format!(
                "CLI executable {} does not match MCP executable {}",
                self.cli.exe.display(),
                self.mcp.exe.display()
            ));
        }
        if self.node.exe.as_path() != self.shell {
            return Err(format!(
                "node executable {} is not the expected shell {}",
                self.node.exe.display(),
                self.shell.display()
            ));
        }
        if self.child.exe.as_path() != self.sleep {
            return Err(format!(
                "child executable {} is not the expected sleep {}",
                self.child.exe.display(),
                self.sleep.display()
            ));
        }
        Ok(())
    }

    fn unchanged(&self, after: &Self) -> Result<(), String> {
        self.mcp.unchanged(&after.mcp, "MCP")?;
        self.cli.unchanged(&after.cli, "CLI")?;
        self.node.unchanged(&after.node, "node")?;
        self.child.unchanged(&after.child, "child")?;
        match (&self.guard_leader, &after.guard_leader) {
            (Some(before), Some(after)) => before.unchanged(after, "guard leader")?,
            (None, None) => {}
            _ => {
                return Err("guard leader changed while its pidfd was being opened".to_owned());
            }
        }
        Ok(())
    }

    fn open_pidfds(&self) -> Result<OpenedPidfds, String> {
        let mcp = open_pidfd(self.mcp.pid)?;
        let cli = open_pidfd(self.cli.pid)?;
        let node = open_pidfd(self.node.pid)?;
        let child = open_pidfd(self.child.pid)?;
        let guard_leader = match self.guard_leader.as_ref() {
            Some(leader) => Some(open_pidfd(leader.pid)?),
            None => None,
        };
        Ok(OpenedPidfds {
            mcp,
            cli,
            node,
            child,
            guard_leader,
        })
    }

    pub(super) fn verify(
        mcp_pid: u32,
        records: &Path,
        shell: &'a Path,
        sleep: &'a Path,
        other: Option<SessionGroups>,
    ) -> Result<VerifiedProcesses, String> {
        let before = Self::read(mcp_pid, records, shell, sleep)?;
        before
            .validate(mcp_pid, other)
            .map_err(|error| format!("{error}; chain {}", before.state_summary()))?;
        // Every handle is opened before its process is verified again, and an
        // unverified handle is only dropped (closed), never signalled or kept.
        let pidfds = before.open_pidfds()?;
        let after = before.reread()?;
        after
            .validate(mcp_pid, other)
            .map_err(|error| format!("{error}; chain {}", after.state_summary()))?;
        before.unchanged(&after)?;
        after.into_verified(pidfds)
    }

    fn into_verified(self, pidfds: OpenedPidfds) -> Result<VerifiedProcesses, String> {
        let guard_leader = match (pidfds.guard_leader, self.guard_leader.as_ref()) {
            (Some(pidfd), Some(snapshot)) => Some(ProcessHandle::verified(snapshot, pidfd)),
            (None, None) => None,
            _ => return Err("guard leader handle changed while it was being verified".to_owned()),
        };
        Ok(VerifiedProcesses {
            mcp: ProcessHandle::verified(&self.mcp, pidfds.mcp),
            cli: ProcessHandle::verified(&self.cli, pidfds.cli),
            node: ProcessHandle::verified(&self.node, pidfds.node),
            child: ProcessHandle::verified(&self.child, pidfds.child),
            guard_leader,
            mcp_group: self.mcp.group,
            cli_group: self.cli.group,
            tool_group: self.node.group,
        })
    }

    fn state_summary(&self) -> String {
        let guard_leader = self
            .guard_leader
            .as_ref()
            .map_or_else(|| "none".to_owned(), ProcSnapshot::summary);
        format!(
            "MCP {}, CLI {}, node {}, child {}, guard leader {guard_leader}",
            self.mcp.summary(),
            self.cli.summary(),
            self.node.summary(),
            self.child.summary(),
        )
    }
}
