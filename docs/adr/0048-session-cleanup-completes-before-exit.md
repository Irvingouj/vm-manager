---
status: accepted
---

# Session cleanup completes before the MCP session exits

The MCP contract says that when a command does not finish within its existing TERM grace, the session ends every owned process group itself before the session exits. The current `Work::shutdown` does not prove that completion. After the grace expires, `stop` drops the `Running` command, whose `Group::Drop` sends `SIGKILL` and closes the guard lifeline; the session then returns and exits without waiting for the CLI, its guard, nested groups, the private Postgres postmaster or its backends. The old tests accepted that gap by waiting up to 20 seconds after the MCP exit.

The strict pidfd readiness tests now observe this directly. On the first exit-ready observation of the MCP session's verified pidfd, a stopped check still has its guard leader, node and child running; a stopped local run still has the CLI child, Postgres postmaster, backends and same-executable descendants running. Waiting after the MCP exit is not completion before the session exits.

## Decision

Keep the contract unchanged and scope completion to one controlled command.

**Sign-in stays outside the command supervisor.** `Mode::SignIn` keeps its direct MCP child, waits for the sign-in CLI directly, and after the command exits calls `Group::release_browser`. The browser was started by `tool::browser::open` without a guard or process group of its own, and after release it belongs to the person: the platform must neither wait for it nor signal it. Wrapping sign-in in a subreaper with an implicit descendant barrier would adopt that browser and either delay the session or kill the person's process. The existing release behaviour and the browser positive control remain unchanged. A forced stop of an active sign-in still uses the existing direct CLI ownership and group rules; it does not wait for a released browser.

**Every other MCP-managed command gets one private supervisor for that command only.** `Mode::Dev`, `Mode::Local` and `Mode::Once` run through a hidden single-command supervisor, so the process chain is `MCP -> supervisor -> CLI -> ...`. The supervisor:

- is a child of the MCP session and owns only that one command's tree; it does not change the session process into a subreaper;
- before spawning the CLI, enables the platform's child-subreaper ownership for this process only on Linux, then spawns the CLI in its own process group as before;
- waits for and reaps its CLI child itself, so Tokio's reaper is not competing for the CLI status;
- after the CLI and owned groups finish, reaps every descendant that was reparented to it, including a private Postgres postmaster, backends and other children that created their own process group or session; this uses its own child relationship only, never a host-wide `/proc` scan or a PID/group argument; and
- reports one terminal completion only after the CLI status and all owned descendants are known finished, or reports an explicit failure.

The supervisor is not a second guard and does not weaken the guard rules. The existing guard still creates and verifies its own private group, refuses immediately when misinvoked as a leader, keeps the CLI-only lifeline, and kills only its own verified group. The supervisor only owns the command's ancestry and completion boundary.

## One private control connection, one terminal record

Each supervisor has one private control connection created by MCP:

- MCP sends no arbitrary PIDs, groups or commands over it. It sends at most one bounded stop request; closing the connection because MCP died has the same ownership meaning as a stop request.
- The supervisor treats a stop request by sending TERM to the real CLI, waiting the command's existing grace, then forcing the CLI group as needed and waiting for its whole owned descendant tree to finish.
- The supervisor writes at most one bounded terminal record: the CLI's exact wait outcome (its exit code or signal, or an explicit start failure) and the cleanup outcome. The record is not a generic request/response or command protocol.
- The CLI inherits the supervisor's standard-output pipe so MCP still reads the command's output unchanged, but the supervisor holds the pipe open until its terminal completion has been produced and it is exiting. Standard input is closed to the CLI as before. The control connection is not inherited by the CLI, guard, tool or Postgres.
- MCP waits for the terminal record and the supervisor's own reaping within an explicit bound before it treats the command as complete. Supervisor exit alone, socket EOF, truncation, a signal death, or a missing record is never success.

## Exit status, output and failure

The supervisor carries the CLI's original exit status; its own process status never replaces the command's status. Existing mappings (usage exit code 2, nonzero command results, invalid output, and normal graceful exit) remain unchanged, and normal output bytes and limits remain unchanged.

A bounded cleanup wait has explicit outcomes. If a descendant cannot be reaped, a wait fails, the control record is missing or invalid, or the supervisor itself fails, the completion is a failure. MCP must surface that failure and must not report success, return a successful session exit, or rewrite the CLI's existing command exit status as a fabricated completion. The implementation must choose and test the observable failure result for a cleanup that cannot finish within its bound; it must not turn the timeout into success. The existing SIGKILL escalation and guard/lifeline fallback remain.

## Verification and ownership

The strict tests must verify the complete parent chain when the supervisor exists: `MCP -> supervisor -> CLI -> guard/nested groups`, plus the Postgres tree for a local run. They must open and verify pidfds for every process, stop the real CLI through its verified pidfd, never pause or misidentify the supervisor, and include the supervisor in readiness and cleanup checks. At the MCP's first pidfd exit-ready observation, all owned descendants and the supervisor must already be exit-ready. No test may wait seconds after the MCP exit, scan the host, use a fixed sleep or add a product test switch.

Positive controls stay alongside the strict tests: normal graceful exit and unchanged output; a second MCP session keeping its processes alive while the stopped session cleans up; and the released-browser sign-in positive control remaining alive and unwaited. The MCP-level sign-in/browser positive control must be deterministic or the remaining gap stated explicitly.

No platform shortcut weakens the contract. Linux provides unprivileged child-subreaper ownership for the single command. A platform without an equivalent unprivileged completion primitive cannot prove detached descendants ended; it must not report success from a timeout or fixed delay. Such a platform needs its own containment primitive or an explicit product decision, not a silent downgrade.

## Implementation notes

On Linux the supervisor is `tool::mcp::supervisor` under the hidden
`--vibe-process-supervisor` entry. MCP starts it with a private
`UnixStream` pair: the supervisor's standard input is the control
connection, its standard output is the command's output pipe (inherited by
the CLI), and neither the control connection nor its bytes reach the CLI or
any descendant. MCP sends at most one stop byte; closing the connection
means the same. The one terminal record is a fixed 11-byte typed binary
record (magic, version, CLI outcome, cleanup outcome), not a general
protocol; MCP retains partial bytes, the single stop-request state, its one
finishing deadline and child reaping state across cancellation and reentry.
A missing, truncated or invalid record, a wait failure, a timeout or a
cleanup failure is an explicit failure result while the RPC is connected and
makes an EOF session exit nonzero; the CLI's exact exit code/signal remains in
the record and is never replaced by supervisor status.

Within `tool::mcp::supervisor`, `record.rs` owns the shared fixed terminal
codec, partial-record accumulator and expected-exit mapping,
`linux/control.rs` owns validation and I/O of the private control input,
`linux/child.rs` owns the child-side subreaper lifecycle, `linux/parent.rs`
owns the MCP's reentry-safe supervisor handle, and `unsupported.rs` is the
non-Linux refusal boundary; `CleanupFailure` and the shared deadline helper
`within` live in `supervisor/mod.rs`.

On Linux the supervisor validates standard input before any side effect: it
must be a connected `AF_UNIX` `SOCK_STREAM` socket, checked with safe
`rustix` socket queries. A pipe, regular file, terminal, or unconnected,
listening, non-Unix or non-stream socket exits nonzero without reading or
writing input, changing its flags, spawning the CLI or emitting a record.
Only after validation does the supervisor duplicate the input with
close-on-exec (`F_DUPFD_CLOEXEC`) and set nonblocking on that validated
duplicate; `O_NONBLOCK` is shared through the duplicated open file
description with fd 0, and invalid inputs never reach duplication or a flag
change. The control socket stays out of the CLI, guard, tools and Postgres.
Control bytes are read directly from a Tokio `UnixStream` read half (no
blocking stdin thread), the fixed terminal record is written through its
write half with an explicit bounded timeout, and the write half is closed
after the send. The private control socket is normally empty when the record
is sent, so the bounded write normally completes immediately. The child-side
send timeout is a standalone backstop: the parent's stop deadline
(`stop_limit`, including `REPORT_MARGIN`) remains authoritative and may
force-stop the supervisor without extending its wait. A send timeout or
error exits failure and never confirms cleanup.

The supervisor enables `PR_SET_CHILD_SUBREAPER` for itself, reaps every
child with `waitpid(-1, WNOHANG)` in bounded rounds on `SIGCHLD` (including
while a long dev command is alive; deadlines take priority over further
reaping or control/child events), sends `SIGTERM` to the CLI on stop, keeps
the existing 10 s (Once) or 50 s (Dev/Local) grace, then sends `SIGKILL` to
the CLI group and waits for the whole adopted tree to reach `ECHILD` within a
10 s cleanup bound. The CLI is started with hidden supervised-child and
expected-parent arguments; the expected parent pid is comparison-only (never
a signal target) and the CLI checks its parent before and after installing
`PR_SET_PDEATHSIG(SIGKILL)` through safe `rustix` (rejecting init,
mismatched, or changed parents), so a supervisor that dies during startup
does not leave the CLI unowned. The Linux check narrows, but cannot eliminate
the tiny interval between the final `getppid` check and the parent's death.

The terminal record's CLI status and the supervisor's own exit status are
checked together: a confirmed record with a normal CLI outcome requires
supervisor exit code 0, while StartFailed, StatusLost and failed-cleanup
records require normal exit code 1; a signal death, wrong code, wait error or
missing/invalid record is always an unconfirmed cleanup failure. On Linux,
direct sign-in stop uses a persistent grace/force deadline, kills an armed
owned group on grace expiry, bounds and confirms child reaping, and never
signals a released browser group. On non-Linux the direct path preserves
normal graceful behavior but a forced timeout is not reported as confirmed
completion without the subreaper primitive.

Platforms without the Linux child-subreaper primitive keep the direct MCP
child path for non-sign-in commands and do not claim confirmed descendant
completion from a timeout or fixed delay. The hidden supervisor entry refuses
without the primitive.

## Rejected alternatives

- **MCP as the session-wide subreaper and waiting for `ECHILD`:** it would adopt released browsers and persistent runs, race Tokio's child reaping, and accumulate or misattribute descendants across a long session.
- **Waiting a fixed time after MCP exit or after SIGKILL:** this is not a completion proof and is the gap the strict tests catch.
- **A general supervisor RPC:** a single stop request and one terminal record give the required ownership boundary without a second command protocol.
- **Changing command exit codes or swallowing cleanup errors:** the CLI's status remains its own; a cleanup failure is a distinct failure and never a fabricated success.
