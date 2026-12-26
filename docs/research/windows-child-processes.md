# Windows child processes: Job Objects and safe Rust options

2026-12-26 · [The tool on Linux, macOS and Windows](https://github.com/Irvingouj/vm-manager/issues/40)

**Read from source:** Microsoft Win32 documentation and the upstream Rust
implementations linked below. **Not verified:** combining the crates,
building the tool on Windows or running it under a standard user account.

## Requirements

The engine and local subprocess paths need four properties together:

- **Assignment at creation.** `PROC_THREAD_ATTRIBUTE_JOB_LIST` assigns a child
  to job handles in order and is documented for Windows 10 / Server 2016 and
  newer ([Microsoft](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-updateprocthreadattribute)).
- **Inherited-handle allow-list.** `PROC_THREAD_ATTRIBUTE_HANDLE_LIST` lists
  only handles to inherit; they must be inheritable, non-pseudo handles and
  `CreateProcessW` must receive `bInheritHandles = TRUE`
  ([Microsoft](https://learn.microsoft.com/en-us/windows/win32/api/processthreadsapi/nf-processthreadsapi-createprocessw)).
- **Kill-on-close.** `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` terminates associated
  processes when the last job handle closes
  ([Microsoft](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_basic_limit_information)).
- **Asynchronous exit.** Job completion-port messages such as
  `JOB_OBJECT_MSG_ACTIVE_PROCESS_ZERO` are not guaranteed except for
  notification-limit messages; callers must recheck accounting, and a job
  handle is signaled on end-of-job time-limit termination rather than a general
  normal-exit wait ([Microsoft](https://learn.microsoft.com/en-us/windows/win32/api/winnt/ns-winnt-jobobject_associate_completion_port)).

Windows 8/Server 2012 added nested jobs; earlier systems allow one job per
process. Parent jobs remain binding, nested effective limits are the most
restrictive of the chain, and UI-restricted or non-empty/out-of-order
hierarchies can fail. A normal same-user standard launch requires no
administrator privilege documented for `CreateJobObjectW`; the default
descriptor comes from the creator's token
([Microsoft](https://learn.microsoft.com/en-us/windows/win32/procthread/nested-jobs),
[security](https://learn.microsoft.com/en-us/windows/win32/procthread/job-object-security-and-access-rights)).

## `windows-spawn` and the most promising safe combination

[`windows-spawn` 0.1.0](https://github.com/P4suta/windows-spawn) has a safe
public API (`#![deny(unsafe_code)]`) and covers the launch side best among the
reviewed crates. [`SpawnOptions::job`](https://github.com/P4suta/windows-spawn/blob/main/src/options.rs)
attaches one or more jobs during creation via `PROC_THREAD_ATTRIBUTE_JOB_LIST`
in root-to-innermost order; [`Command::own_process_tree`](https://github.com/P4suta/windows-spawn/blob/main/src/command.rs)
adds a private kill-on-close job; [`Job::set_kill_on_close`](https://github.com/P4suta/windows-spawn/blob/main/src/handles.rs)
sets the limit. Standard streams and `arg_handle`/`env_handle` handles form
`PROC_THREAD_ATTRIBUTE_HANDLE_LIST`. Its [crate documentation](https://github.com/P4suta/windows-spawn/blob/main/docs/crate.md)
states Windows 10 1809+, that nested jobs remain subject to host jobs, and
that the process-wide reverse-inheritance race remains when another spawn
broadly inherits concurrently. `Child::wait` and `wait_tree` are blocking and
it has no async Job API or general CPU/memory limits.

The most promising safe combination is **`win-custody` job configuration plus
`windows-spawn` launch**. [`win-custody`](https://github.com/115dkk/Win-Custody.rs/blob/main/src/job.rs)
`JobLimits` supports kill-on-close, active-process, memory and user-time
limits; its `Job` converts to an owned handle and `windows-spawn`'s
[`Job::from_handle`](https://github.com/P4suta/windows-spawn/blob/main/src/handles.rs)
validates and adopts it, then `SpawnOptions::job` places it in the job list at
creation. [`win-custody::Launch`](https://github.com/115dkk/Win-Custody.rs/blob/main/src/launch.rs)
also uses job-list and handle-list attributes for one job, but neither crate
provides asynchronous Job exit. `win-custody::Launch::as_user` requires
token/session privileges and is not for ordinary standard-user launches.

[`process-wrap` 11.1.0](https://github.com/watchexec/process-wrap) has the only
reviewed Tokio async Job wait, using a completion port, accounting rechecks
and `spawn_blocking` ([source](https://github.com/watchexec/process-wrap/blob/main/src/tokio/job_object.rs)).
It assigns after spawn while suspended and resumes through `NtResumeProcess`
([source](https://github.com/watchexec/process-wrap/blob/main/src/windows.rs),
[source](https://github.com/watchexec/process-wrap/blob/main/src/windows_resume.rs)),
does not use a job list or handle allow-list, and cannot consume a
`windows-spawn` child directly. `win32job` wraps Job APIs only; `job-limits`
assigns after spawn (documented window before the limit applies); `processkit`
documents a spawn-suspended-then-assign window in its
[Windows source](https://github.com/ZelAnton/ProcessKit-rs/blob/main/src/sys/windows.rs).

## Blockers for our endpoints and native tests required

- Our engine launcher is Unix-only ([the parent](../../crates/vibe/src/engine_processes/spawn.rs)
  returns `SpawnError::Other` on non-Unix; [the child](../../crates/engine/src/child.rs)
  returns `Unsupported`);
  the local child/guard layer uses Unix process groups, signals and Unix
  sockets. A native Windows process/IPC layer is needed before Job containment
  is usable. See the [channel design and open questions](windows-engine-channels.md).
- None of the reviewed crates combines creation-time Jobs, handle-list
  filtering, kill-on-close and native async exit; integration or a new native
  component remains, without blocking an async worker.
- Required Windows tests: standard-user launch on Windows 10/11 with only the
  allowed handles inherited; child and descendants present in the job from
  start and killed on last-handle close; nested host-job behavior and limit
  propagation; async exit/rechecking without relying on notification delivery;
  and concurrent-spawn reverse-inheritance behavior.
