# The tool on Linux, macOS and Windows: what remains to port

2026-12-24 · [The tool on Linux, macOS and Windows, installed as an npm package](https://github.com/Irvingouj/vm-manager/issues/40)
· local source snapshot `8137a94d23a229cec26311a4e585b179bdff7fea`

**Verified** means observed on Linux x64 in this worktree, including the two
preceding changes. **Read from source** identifies code or a recorded earlier
experiment. **Not verified** identifies what still needs a run. The links to
historical runs below come from the original reports. No remote jobs were
started or inspected for this assessment.

## Apple Silicon file modes and timestamps (2026-12-26)

**Verified by cross-target type checking on Linux.** With Rust 1.99.1 and
the `aarch64-apple-darwin` standard library, `cargo check --offline --locked
--target aarch64-apple-darwin` reported five `E0308` errors at `96e983d4`.
The same check passed at `e33e5e28`. Both checks used an isolated Rust 2024
library with the actual [`disk.rs`](../../crates/vibe/src/disk.rs) and
[`clock.rs`](../../crates/vibe/src/clock.rs), rustix 1.1.6, thiserror 2.0.21
and Tokio 1.54.1. The library supplied a stub for `random::hex` and mirrored
the [Storage marker call](../../crates/vibe/src/storage/directory.rs) by
passing `Some(disk::STORAGE_FILE)` to `disk::write_new_atomic_at`.

**Read from source.** The Apple target uses a 16-bit `RawMode` and signed
modification-time nanoseconds. Four errors came from passing file modes
through `u32`; the fifth came from requiring `u64` nanoseconds. The file
writer now takes `RawMode` throughout. `clock::unix_time_of` checks conversion
to `u32` and rejects values outside 0–999,999,999 before computing the age
of a partial file.

**Verified on Linux at `55db52c5`:** 101 focused tests passed, including
the [private Storage tests](../../blackbox/tests/storage_private.rs). A
new marker had mode `0640`. A later write preserved the existing marker's
bytes, mode, inode and modification time. Cleanup removed the matching
stale partial and kept recent and unrelated files.

**Verified separately at `e33e5e28`:** offline `cargo check --locked` for
the same Apple target passed for `authz` and for `vibe-protocol` with its
default features, `--features sql` and `--all-features`. Those checks used
the workspace crates and their dependencies without stubs.

**Not verified:** the full program or engine, linking with the Apple SDK,
native filesystem behavior or npm installation on macOS. The Linux host
lacked the Apple SDK and `xcrun`. The full checks would involve native
dependencies including V8 and `pg_query` and were not attempted.

## Windows browser sign-in host name (2026-12-26)

**Verified by cross-target type checking on Linux.** A scratch library
copied the host name functions from [`tool/browser.rs`](../../crates/vibe/src/tool/browser.rs)
and `MAX_MACHINE` from [`oidc/under_way.rs`](../../crates/vibe/src/oidc/under_way.rs).
With Rust 1.99.1, rustix 1.1.6 and whoami 2.1.3, `cargo check --offline
--locked --target x86_64-pc-windows-msvc` failed at `f233d745` with `E0433`:
rustix excludes `system` on Windows. The same check passed at `3f410d97`.

**Verified separately at `fdf4f3f4`:** the same offline Windows target check
passed for the workspace's `authz` and `vibe-protocol` crates, the latter
with default features, `--features sql` and `--all-features`. These checks
used the unmodified crates and their locked dependencies. Cargo metadata
confirmed that `vibe` depends directly on `whoami` only on Windows.
On Linux the 46 browser sign-in tests and 81 structure checks passed.

**Read from source.** The Windows build uses
[`whoami::hostname`](https://docs.rs/whoami/2.1.3/whoami/fn.hostname.html)
to call `GetComputerNameExW`. Unix keeps `uname`. The shared filter removes
control characters, keeps up to 64 UTF-8 bytes at a character boundary and
uses `machine` on lookup failure or a blank result.

**Not verified:** Windows linking, native host name lookup, browser launch
or a Windows build of the full tool.

## Windows CPU timer interfaces (2026-12-26)

**Verified at `fdf4f3f4`:** an offline Rust 1.99.1 check targeting
`x86_64-pc-windows-msvc` compiled the vendored
[`cpu_timer.rs`](../../vendor/openworkers-runtime-v8/src/security/cpu_timer.rs)
and the Windows `sys` module extracted unchanged from
[`cpu_enforcer.rs`](../../vendor/openworkers-runtime-v8/src/security/cpu_enforcer.rs).
The scratch library used `windows-sys` 0.61.2 with `Win32_Foundation` and
`Win32_System_Threading`, matching the runtime. This checked the thread
handle and CPU time API calls without Windows API stubs.

**Verified at `900118b0`:** Rust 1.99.1 checked both complete files unchanged
with `cargo check --offline --locked` for `x86_64-pc-windows-msvc` and
`aarch64-apple-darwin`. The scratch library used the Windows features above,
`libc` 0.2.191 on Darwin and `tracing` 0.1.44. Only the V8-backed `Turn` was
replaced: its `terminate` method accepted a request id and returned `false`.

**Not verified:** linking or running either target, watchdog integration
with V8, or termination of an Application on either native platform. The
[Linux regression](../../blackbox/tests/cpu_guard_setup.rs) exercises failure
to create a POSIX timer. It does not exercise a failed initial clock read
or a failed sample during execution.

## What a Builder can expect from the evidence

| Target | Read from source | Verified here | Not verified here |
| --- | --- | --- | --- |
| `x86_64-unknown-linux-gnu` | `ubuntu-22.04` builds the release tool and checks that the newest required glibc symbol is at most 2.35. | Debug tool, private npm installation, real local requests and Postgres 18.6. | Release build, glibc floor on an older host, published npm installation. |
| `aarch64-apple-darwin` | `macos-15` builds and tries the archive. [ADR 0024](../adr/0024-each-applications-code-runs-in-a-process-of-its-own.md) records a successful request in [rehearsal 46555053777](https://github.com/Irvingouj/vm-manager/actions/runs/46555053777). | Offline dependency resolution and [simulated Darwin npm packaging and selection on Linux](#darwin-arm64-package-selection-on-linux). | This revision on a Mac, native npm installation, complete local loop, CPU enforcement and cleanup. No Intel Mac release target. |
| `x86_64-pc-windows-msvc` | The private npm fixture names this target. The release matrix omits it. Both engine IPC endpoints reject non-Unix operation. | Offline dependency resolution, [Linux simulation of private package selection](#windows-x64-package-selection-on-linux), and [simulated launcher folder defaults](#simulated-windows-launcher-folder-defaults). | Native build, `vibe.exe` loading and execution, npm `.cmd`/`.ps1` shims, native Windows path handling, ACLs, standard-user operation, path fallback, direct invocation without npm, console signals, process cleanup, local development loop and CPU enforcement. |

**Read from source.** The [release workflow](../../.github/workflows/release.yml)
runs on version tags or manual dispatch. Its tool jobs build with `--locked`,
pack a tar archive and check the checksum command against good and bad sums.
[The archive trial](../../scripts/try-tool.sh) checks the version, runs
`vibe new`, installs the generated Application's dependencies, sends
`vibe request --as outsider /`, then uses a loopback installation for
`vibe check`. The executable comes from the archive. The trial uses Bash,
Unix sockets for the additional Postgres and Unix process control.
[Release policy](../releasing.md) excludes the full gate and install gate.
The [test scope](../../scripts/test-scope.sh) requires Linux systemd; the
Linux test command cannot simply be moved to the other runners.

**Not verified — macOS.** The first useful native check is the
[standalone npm trial](../../scripts/npm-tool/README.md) against an unpacked
Apple silicon archive. Check that npm preserves executable permissions,
Node provides `process.execve`, and the selected `darwin-arm64` Postgres
starts under a standard account. Exercise `dev` shutdown and reset on a
case-insensitive volume. [ADR 0019](../adr/0019-storage-is-flat-keys-behind-one-backend-interface.md)
records the local Storage distinction for keys differing only in case.

## Reproduce the Linux evidence

**Verified.** At `149084ae`, the [npm test](../../blackbox/tests/npm_tool.rs)
installed two local archives offline and, separately, installed only the
launcher. An [isolated registry](../../blackbox/fixtures/npm_tool_install.mjs)
on loopback offered metadata for all three targets. npm requested only the
Linux archive. The installed `vibe --version` matched the package version.
The [signal test](../../blackbox/fixtures/npm_tool.mjs) sent SIGINT and
SIGTERM to the launcher PID during a real MCP session and during `dev`
startup with a controlled Postgres probe. Both exited successfully; the
launcher group disappeared and the separate probe PID disappeared within
one second. This used Node 26.15.1, private fixture names and fixture notices.

**Verified.** Before `8137a94d`, a real `vibe request` with byte `0xff` in
an absolute `TMPDIR` failed with `postgres-failed`. The `initdb` observer
saw the replacement character in `--pwfile`. After the change it saw the
original bytes and real `initdb` succeeded. The [regression test](../../blackbox/tests/local_postgres_paths.rs)
checks that boundary only for arbitrary bytes. In a separate case with
spaces and Unicode in the project, program and temporary paths, requests
returned 200 on first start, restart and after reset. The observer saw
one initialization before reset and a second at reset. It checked modes
0600/0700 for the password file/parent, removal of the scratch directory,
and absence of the observed password in stdout, stderr and available
`vibe.log` and `postgres.log` files. Controlled failure and interruption
also left no scratch directory or observed local process.

The path run used the cached Linux Postgres 18.6 distribution and disposable
SDK dependencies prepared offline from the lockfile. With those prerequisites,
Node and npm on `PATH`, and the repository's build prerequisites available,
the two separate targeted runs are:

```sh
nice -n 19 env CARGO_BUILD_JOBS=2 VIBE_TEST_THREADS=1 CARGO_NET_OFFLINE=true \
  scripts/test-capped.sh npm_tool
nice -n 19 env CARGO_BUILD_JOBS=2 VIBE_TEST_THREADS=1 CARGO_NET_OFFLINE=true \
  scripts/test-capped.sh local_postgres_paths local_processes local_postgres_failed local_no_fsync structure_rig
```

**Verified.** The second run passed 3 + 8 + 6 + 3 + 12 tests. Cargo's offline
flag covers Cargo only. Supply a local Postgres 18 bin directory via
`VIBE_TEST_PG_BIN` or ensure the [rig cache](../../blackbox/src/postgres.rs)
is populated before repeating offline.

## Windows: where Postgres needs a usable path

**Read from source — historical experiment.** The [Postgres study, section 4](local-postgres-without-docker.md)
records [run 43163614664 at `a506251`](https://github.com/Irvingouj/vm-manager/actions/runs/43163614664).
Both distributions ran under a Windows standard account with an ASCII
path. An inherited administrator `LOCALAPPDATA` caused access denial.
On code page 1252, `Zoë` failed during bootstrap, CJK executable paths
failed binary discovery and CJK data paths failed opening the password
file even with ASCII binaries. An 8.3 alias worked under `C:\Users` and
failed on a volume without short names. The standard-account run and
the short-name experiment do not establish a working fallback for a
standard account on a volume without aliases.

**Read from source — current code.**

| Boundary | Existing behavior | Not verified: required Windows evidence |
| --- | --- | --- |
| Acquisition | [Downloader](../../crates/vibe/src/tool/local/download.rs) pins zonky 18.6.0 SHA-256 values for Linux and macOS x64/arm64 only. Archive checks, cache checks and [program discovery](../../crates/vibe/src/tool/local/postgres.rs) now use the [target executable suffix](../../crates/vibe/src/tool/local/mod.rs) for `postgres`, `initdb` and `pg_ctl`, including with `VIBE_LOCAL_POSTGRES_BIN`. | Validate the actual Windows archive, digest, `.exe` layout, DLLs and cold/warm starts. Verify an explicit bin directory works without a download. |
| User and scratch directories | [Settings](../../crates/vibe/src/config.rs) use XDG/HOME and `TMPDIR` or `/tmp`. [Scratch](../../crates/vibe/src/tool/project_tools.rs) owns the command's temporary files. Preserving native argument bytes fixes the Unix conversion loss. | Obtain the current user's writable location under the actual account. Exercise non-ASCII profile, project and temporary paths separately and together. Check executable, working, data and password paths as seen by Postgres. |
| State and recovery | [`Local`](../../crates/vibe/src/tool/local/postgres.rs) keeps data under `.vibe/local/postgres`. Recovery authenticates the server and compares `SHOW data_directory` with the canonical project data directory. [Local control](../../crates/vibe/src/tool/local/control.rs) uses `flock`. | With short names unavailable, prove that a private ASCII location is available without elevation. Keep two projects isolated across restart, reset, concurrent commands and crash recovery. Verify another account cannot read credentials or substitute a directory. |

**Verified by cross-compilation on Linux (2026-12-26).** Rust 1.99.1
compiled the extracted `Programs::program` and its helper for
`x86_64-pc-windows-msvc` with `--emit=llvm-ir,mir`. At `ae4f584e` the
method joined bare names to the directory. At `f62d81dd` it appends
`.exe` before joining each name. The [local Postgres test](../../blackbox/tests/local_postgres.rs)
uses Unix shell scripts. Neither check executes a Windows program.

**Not verified.** No generally writable private ASCII root has been established.
Do not assume a drive root, a shared temporary folder, 8.3 aliases, a UTF-8
system code page or a change to machine policy. A proposed fallback needs
tests for access denial and reparse points, explicit cleanup ownership and
a clear failure when no safe location exists. [The contract](../../blackbox/CONTRACT.md)
currently confines writes to the user's folder, project and temporary
directory. Moving durable state outside those locations changes that promise.

## Process lifetime, engine and native dependencies

**Read from source.**

- [Signals](../../crates/vibe/src/signals.rs), [tool children](../../crates/vibe/src/tool/child.rs)
  and [Postgres shutdown](../../crates/vibe/src/tool/local/postgres.rs)
  use Unix signals, process groups and child reaping. The [npm launcher](../../scripts/npm-tool/vibe.mjs)
  uses `process.execve` on Unix and `spawnSync` on Windows. Windows needs
  separate checks for console Ctrl+C, closing MCP stdin, launcher death,
  timeouts and surviving descendants, including a running database.
- [The parent](../../crates/vibe/src/engine_processes/spawn.rs) creates two
  Unix socket pairs. [The engine](../../crates/engine/src/child.rs) uses
  inherited stdin/stdout as duplex HTTP/2 channels. Their non-Unix paths
  return `SpawnError::Other` and `EngineProcessError::Unsupported`.
  ADR 0024 proposes named pipes. The port must preserve channel ownership,
  cancellation and shutdown. The [resident memory and swap reader](../../crates/vibe/src/engine_processes/memory.rs)
  returns `None` outside Linux.
- [Disk](../../crates/vibe/src/disk.rs), [local file traversal](../../crates/vibe/src/tool/local/walk.rs)
  and [Storage](../../crates/vibe/src/storage/directory.rs) use Unix modes,
  file identity, descriptor-relative operations and extended attributes.
  [`rustix` 1.1.6](https://docs.rs/crate/rustix/1.1.6/source/src/lib.rs)
  excludes its public `fs` and `process` modules on Windows. Access control,
  atomic writes and link confinement need equivalent guarantees.
- [The engine](../../crates/engine/src/local.rs) supplies the CPU budget.
  The vendored [watchdog](../../vendor/openworkers-runtime-v8/src/security/cpu_enforcer.rs)
  and [timer](../../vendor/openworkers-runtime-v8/src/security/cpu_timer.rs)
  include Windows `GetThreadTimes`. A clock-read failure can leave the
  current turn uncut. The [earlier execution-core study](execution-core-on-three-platforms.md)
  reports 52.7–68.7 ms for a 50 ms Windows budget in a prototype
  ([patched run](https://github.com/Irvingouj/vm-manager/actions/runs/43143637239),
  [final run](https://github.com/Irvingouj/vm-manager/actions/runs/43144318280)).
  **Not verified:** the current native engine on macOS and Windows.
  The Linux follow-up below checks the reason for termination and recovery.

**Verified — offline preflight.** Rust 1.99.1 reported only
`x86_64-unknown-linux-gnu` installed. For each triple in the first table:

```sh
rustc --print cfg --target "$target"
cargo tree --offline --locked -p vibe --target "$target" --prefix none
```

The foreign configurations reported family `unix`, OS `macos`, and
family `windows`, environment `msvc`, respectively.
All three graphs resolved `pg_query` 18.1.0, `openworkers-v8` 152.2.0 and
`rustix` 1.1.6; Windows also resolved `windows-sys` 0.61.2.
**Read from source:** the cached build scripts for
[`pg_query`](https://docs.rs/crate/pg_query/18.1.0/source/build.rs) and
[`openworkers-v8`](https://docs.rs/crate/openworkers-v8/152.2.0/source/build.rs)
contain MSVC include selection and Windows-specific V8 library selection,
respectively. **Not verified:** foreign compilation, libclang and native
linker setup, V8 archive availability and runtime loading. Resolving a
dependency graph runs none of these steps.

## Follow-up after the snapshot: installed command and local loop

**Verified on Linux x64.** The [extended installation check](../../blackbox/fixtures/npm_tool_install.mjs)
traced the top-level-only install's npm entry point for `new`, two requests,
`local reset` and a third request. The [trial](../../scripts/npm-tool/local-loop.mjs)
used the generated SDK, locally prepared dependencies and cached Postgres
18.6. All three requests returned 200 and greeted `outsider`. The Postgres
system identifier stayed the same across restart, changed at reset and
stayed at the new value on the last request. The test found no surviving
processes or scratch directories. It also checked cleanup with missing
Postgres and missing project dependencies.

**Not verified:** running the [same trial](../../scripts/npm-tool/README.md)
on macOS or Windows. The Linux process check uses `/proc`; native checks
for surviving processes are still needed on those systems.

## CPU limit through the installed command

**Verified on Linux x64 glibc only.** Starting from `8f8a75b3`, the
[standalone trial](../../scripts/npm-tool/local-loop.mjs) ran with the
debug tool (0.1.10), Node 26.15.1, cached Postgres 18.6 and local
dependencies matching the lockfile. The Linux trace saw all eight calls
through the npm entry point. After the original five calls, the trial
kept the reset database and ran the [same Application](../../blackbox/fixtures/npm_cpu.ts)
three times as `outsider` with `request-cpu` set to 100 ms:

| Request | Observation |
| --- | --- |
| `/busy` | 500, `x-vm-limit: cpu`, `limits: [{"limit":"cpu","operation":null,"times":1}]`. |
| `/wait` | 200 `waited`. The handler requested an 800 ms timer and checked that more than 100 ms elapsed inside the handler. |
| `/healthy` | 200 `healthy outsider`. Both successful requests had no limit header and empty `limits`. |

**Read from source.** The busy loop stops at a 600 ms wall-clock deadline
or 30 million iterations, whichever comes first. Those bounds and the
timer duration were chosen by the agent. Each `request` starts a separate
local run. This trial measures neither the exact CPU time consumed nor
watchdog overshoot. The [standalone instructions](../../scripts/npm-tool/README.md)
require a working native tool and Postgres on the target host.

**Verified on Linux x64 glibc only — one development server.** The
[Linux test](../../blackbox/tests/npm_tool.rs) also used the offline
two-archive installation to create a separate project and start `vibe dev`.
`/proc/<pid>/exe` resolved inside the installed Linux package. After choosing
`outsider` through the browser fixture, one listener returned 500 with
`x-vm-limit: cpu`, then 200 `waited` and 200 `healthy outsider` without
that header. SIGINT ended the service with exit code zero. The rig found
no surviving processes by its environment and directory checks within
one second. This verifies recovery on the same service. Engine process
identity across those requests was not observed.

The targeted run used a prebuilt debug `vibe` and the existing Postgres
directory set in `VIBE_TEST_PG_BIN`:

```sh
CARGO_BUILD_JOBS=2 VIBE_TEST_THREADS=1 CARGO_NET_OFFLINE=true \
  nice -n 19 scripts/test-capped.sh npm_tool structure_rig limits_local
```

## Git availability in the installed tool

**Read from source.** The [deployment test](../../blackbox/tests/deploy_git.rs)
restricts `PATH` for the directly built program. The [npm test](../../blackbox/tests/npm_tool.rs)
uses the same `path_without_git` helper for the installed launcher. It
checks the path at the npm entry point and in the running Linux development
server. The host still supplies npm and archive tools for trial setup.
The [cold-cache instructions](../../scripts/npm-tool/README.md) keep
Postgres available to the rig while the local commands receive its
absolute directory separately.

**Verified on Linux x64 glibc only, following `2e3cbb32`.** With
`VIBE_TEST_PG_BIN` unset, Postgres 18.6 on the rig's `PATH` and an empty
XDG cache, the eight calls and the single `dev` session above passed
with only Node 26.15.1 on the installed tool's `PATH`. The rig created
no `vm-blackbox` cache. After `dev` stopped, the same installed tool
signed in to a disposable loopback installation and tried to deploy
the same project without any approval flags. It exited 1 with
`git-missing`. The signed-in Builder's API lookup returned 404.
This checks Git discovery on the Builder's machine. Hosted Git, upload
confirmation and the server's Git dependencies were not exercised.

## Hosted Git CLI paths, dependencies and Windows gaps (#52)

**Verified on Linux x64 glibc.** At implementation commit `c5e2cafd` with
the [Git path tests](../../blackbox/tests/git_path_bytes.rs), a capped
single-thread run passed all 6 cases. They exercise supported CLI discovery
(`vibe source-target` and refusal paths) for a repository beneath a real
non-UTF-8 ancestor (`parent-\xff`), a linked worktree beneath that ancestor,
paths containing spaces and Unicode, a repository path ending in a carriage
return, a nested project beneath a non-UTF-8 ancestor (refused as
`nested-project`), and ambiguous multiline discovery output (refused as
`not-a-repository`) without side effects. The same scoped verification passed
`nested_project` (13/13), `git_compatibility` (7/7) and `deploy_git` (8/8);
`cargo fmt --all --check` and workspace Clippy also passed.

On Unix, repository root, index and object discovery now keeps native path
bytes from Git (`OsStringExt`, split only at LF), preserves trailing CR
bytes, rejects NUL bytes, extra or missing records, and fails closed as
`not-a-repository`; the canonical reported root is still compared with the
project, so nested-project refusals and linked worktrees keep their existing
behavior (`blackbox/CONTRACT.md`, "Git hosting: A dedicated repository rooted
at the project"). Non-Unix keeps the previous UTF-8 text parsing.

**Deliberate dependencies (read from source).** The chosen Git CLI paths in
[`hosted_git.rs`](../../crates/vibe/src/hosted_git.rs) and
[`tool/source.rs`](../../crates/vibe/src/tool/source.rs) require Git 2.45 or
later (`--no-lazy-fetch`), `/usr/bin/prlimit` on Linux, and a sanitized
`PATH` containing only absolute entries ([`config.rs`](../../crates/vibe/src/config.rs)).
Git starts with a cleared environment, ignores global and system configuration,
and disables transport and lazy fetching. Discovery still reads local
repository settings such as `core.worktree`. The errors `git-missing`, `git-too-old`,
`prlimit-missing`, `not-a-repository` and `nested-project` remain exit-code-1
refusals with nothing built, written or published. These are deliberate
requirements, not fallbacks: do not run Git against an untrusted pack without
the Linux limits. See `blackbox/CONTRACT.md` ("Git compatibility and
deployment limits") and ADR 0007. Linux refusal cases are covered by
`git_compatibility`; macOS and Windows execution of these requirements is
not verified here.

**New Windows gaps (read from source; not verified).** No Windows-native
build or run was performed. #40 already records Windows native build and
execution as unverified, and [`disk.rs`](../../crates/vibe/src/disk.rs) has
pre-existing unconditional Unix imports. The #52 paths add new Unix-only
assumptions that must be addressed before claiming Windows support:

- [`disk.rs`](../../crates/vibe/src/disk.rs) `publish_folder` (used by
  `vibe clone`) calls `rustix::fs::renameat_with` with
  `RenameFlags::NOREPLACE`; locked rustix 1.1.6 provides that API on Apple,
  Linux and Redox, not Windows.
- [`hosted_git/store.rs`](../../crates/vibe/src/hosted_git/store.rs) opens
  `/` and requires components to start with `Component::RootDir`, then uses
  `openat`, `mkdirat`, `statat` and `Dir` for hosted repositories. Windows
  drive-prefixed paths start with a prefix component and are rejected/unported.
- [`hosted_git.rs`](../../crates/vibe/src/hosted_git.rs) `limited_git`'s
  non-Linux branch (which includes Windows) sets `GIT_CONFIG_GLOBAL`,
  `GIT_GRAFT_FILE` and `core.hooksPath` to `/dev/null`, and falls back to
  `/usr/bin:/bin`; Windows uses `NUL` and native path rules, so this branch
  is not Windows-ready. `config.rs` also filters `PATH` to absolute entries.
- `tool/source.rs` parses native bytes only on Unix; its `cfg(not(unix))`
  branch retains UTF-8 `lines()` parsing, with Windows path encoding,
  line-ending and native Git invocation behavior unverified.

Required Windows evidence remains native compilation and `vibe.exe`
execution, Windows path handling (non-ASCII, CR, spaces), Git discovery and
environment/path rules, and a hosted Git flow on Windows. No platform-specific
fixes were attempted in this Unix path-byte change.

## Deployment refusal over the installed MCP entry point

**Verified on Linux x64 glibc only, following `9f725469`.** The
[npm test](../../blackbox/tests/npm_tool.rs) reused the offline installation,
project, sign-in and loopback service from the Git discovery check. With
Git available to MCP, the [shared client](../../blackbox/src/mcp.rs)
initialized protocol `2025-11-25`. The running executable matched the
installed native program used by `dev`. Another Builder had created the
Application. The signed-in User called `vibe_deploy` with the project
directory alone and received the tool error `not-a-contributor`.

The Application and Version list were unchanged. The observed requests
under `/v1/applications` during the check were reads. HEAD stayed at
the same commit and Git reported a clean checkout. The session answered
`ping`, exited zero on EOF and left no processes observed by the rig
after its one-second grace period. The targeted capped run passed
`npm_tool`, `tool_mcp` and `structure_rig` (1 + 14 + 12 tests).
The installed session exercised Contributor standing. Source upload
approval on a Git-hosting installation remains unverified here.

## Linux real-archive deploy, source consent and clone (#52)

**Existing evidence gap.** The [npm test](../../blackbox/tests/npm_tool.rs)
and the sections above cover the installed launcher's local loop, missing-Git
deployment refusal and MCP `not-a-contributor` refusal. They do not exercise
the #52 signed-in `vibe deploy` with source approval or `vibe clone` through
a Linux real npm archive installation.

**Verified on Linux x64 glibc at main `8873f517` (`vibe 0.1.11` debug binary,
SHA-256 `e47040909826a3b8f2b4e53c75f7a3930837c743e43d7eac763edda3cd291fa1`;
`8873f517` differs from `5ce690a2` only in this research document).** In a
capped single-thread scope, a disposable offline smoke packed local
`tool.tgz`/`native.tgz` archives from the debug binary with
[`scripts/npm-tool/pack.mjs`](../../scripts/npm-tool/pack.mjs), then installed
the launcher in an empty project through the loopback-only fixture registry
in [`blackbox/fixtures/npm_tool_registry.mjs`](../../blackbox/fixtures/npm_tool_registry.mjs).
The registry saw only 4 GETs (metadata for `tool-darwin-arm64`,
`tool-linux-x64`, `tool-win32-x64`, and `tool-linux-x64.tgz`), with no
credentials or publication. The installed launcher and server executed
`node_modules/@vibe-local/tool-linux-x64/vibe`, byte-identical to the debug
binary. A disposable local Postgres 18.6 was started on loopback; the
installed launcher served `npm52.test` on `127.0.0.1` with
`--stand-in-sign-in --public-scheme http`, and the client used the installed
launcher to sign in as synthetic `dana` in `builders`.

Using `vibe new npm52-smoke-board` through the installed launcher, replacing
`src/index.ts` with the existing synthetic fixture
[`blackbox/fixtures/npm_cpu.ts`](../../blackbox/fixtures/npm_cpu.ts), and
committing it (`8a33867aabcf513ce130b204fd9dc588e674c858`):

- `vibe deploy --project ... --json` without approval exited `3`,
  `source-upload-confirmation-required`, returned a `create-…` confirmation,
  did not set `created`, and left the Application absent from
  `vibe applications --json`.
- `vibe deploy --project ... --allow-source-upload --confirm-source <confirmation> --json`
  exited `0`, created `npm52-smoke-board` as Version `1` with `created: true`
  and `git_commit` equal to the commit above.
- `vibe pushes npm52-smoke-board --json` listed exactly one push for that
  commit by `dana`; `vibe versions npm52-smoke-board --json` listed exactly
  that Version.
- `vibe clone npm52-smoke-board <directory> --json` succeeded with the same
  commit; the checkout had HEAD at that commit, empty `git status
  --porcelain`, `src/index.ts` matching the fixture, and no remote.

The disposable server, Postgres, archive files and projects were removed
after the run; the preserved log is `/tmp/opencode/issue40-npm52-smoke.log`.

### Repeat the smoke (Linux x64 glibc)

Use a current `vibe` debug build, an existing local Postgres 18 `bin`
directory, Node 26.15.1/npm 11.21.3, and disposable directories. Pack the two
local archives with `pack.mjs` using isolated offline npm settings as in
[`scripts/npm-tool/README.md`](../../scripts/npm-tool/README.md). Install
`tool.tgz` through `startRegistry` from
[`blackbox/fixtures/npm_tool_registry.mjs`](../../blackbox/fixtures/npm_tool_registry.mjs)
in a fresh project with `npm_config_registry` set to its loopback URL, then
use that project's `node_modules/.bin/vibe` for all commands below. Start
Postgres 18 with `initdb`/`pg_ctl` on `127.0.0.1` and start the installed
launcher with disposable `HOME`/`XDG`/`TMPDIR`, `VIBE_DATABASE_URL`
pointing at that Postgres, `VIBE_SECRET_KEY`, and `serve --domain npm52.test
--listen 127.0.0.1:<port> --stand-in-sign-in --public-scheme http`.

```sh
"$VIBE" sign-in --domain npm52.test --connect 127.0.0.1:"$APP_PORT" \
  --stand-in-user dana --stand-in-groups builders
"$VIBE" new npm52-smoke-board --directory "$PROJECT" --json
cp blackbox/fixtures/npm_cpu.ts "$PROJECT/src/index.ts"
git -C "$PROJECT" init -q -b main
git -C "$PROJECT" add -A
git -C "$PROJECT" commit -q -m 'Initial synthetic fixture'
# Expect exit 3, source-upload-confirmation-required, and create- confirmation:
"$VIBE" deploy --project "$PROJECT" --json
# Take CONFIRM from error.confirmation, then:
"$VIBE" deploy --project "$PROJECT" --allow-source-upload \
  --confirm-source "$CONFIRM" --json
"$VIBE" pushes npm52-smoke-board --json
"$VIBE" versions npm52-smoke-board --json
"$VIBE" clone npm52-smoke-board "$CLONE" --json
```

**Limits.** This is Linux x64 glibc only, with a debug build (not a published
release archive), Node 26.15.1/npm 11.21.3, local Postgres 18.6, loopback
HTTP with stand-in sign-in (not OIDC/HTTPS), synthetic identity `dana` and the
`npm_cpu.ts` fixture. The starter's Node packages resolved from the repository
workspace `node_modules`; no registry install of project dependencies,
Docker/Compose run, native macOS/Windows run, external Git remote or release
publication was exercised. This section records a disposable smoke; the
existing `npm_tool` test was not changed.

## POSIX launcher environment at the Node version boundaries

**Verified on Linux x64 glibc, starting at `5abf1261`.** The private
[launcher](../../scripts/npm-tool/vibe.mjs) called `process.execve` with
the executable and argument vector only. On both Node 22.15.0 and 23.11.0
the installed `vibe --version` succeeded and the MCP process kept its PID,
but a native probe saw none of three dedicated environment variables.
Running the probe directly, or passing `process.env` as the third argument,
preserved all three. The probe examined only synthetic values: Unicode
text, an empty string and text containing `=`. On 22.14.0 and 23.10.0
the API was absent. npm warned about the engine range and the installed
launcher exited 1 with one diagnostic, empty stdout and no native call.

**Read from source.** The initial implementations in
[22.15.0](https://github.com/nodejs/node/blob/v22.15.0/lib/internal/process/per_thread.js)
and [23.11.0](https://github.com/nodejs/node/blob/v23.11.0/lib/internal/process/per_thread.js)
start with an empty environment array and fill it only when `env` is
supplied. Checking that the function exists cannot detect this behavior.

**Verified distribution inputs for the regression runs.** For each
release, `gpgv` verified `SHASUMS256.txt.asc` using the
[Node.js release keyring](https://github.com/nodejs/release-keys).
The primary fingerprint matched the release's tagged README. Before
extraction, `sha256sum` checked `node-v<VERSION>-linux-x64.tar.xz` against
the signed text. Both distributions include npm 10.9.2.

| Official distribution | Primary key fingerprint | Archive SHA-256 |
| --- | --- | --- |
| [22.15.0](https://nodejs.org/dist/v22.15.0/) | `A363A499291CBBC940DD62E41F10027AF002F8B0` | `dafe2e8f82cb97de1bd10db9e2ec4c07bbf53389b0799b1e095a918951e78fd4` |
| [23.11.0](https://nodejs.org/dist/v23.11.0/) | `C0D6248439F1D5604AAFFB4021D900FFDB233756` | `fa9ae28d8796a6cfb7057397e1eea30ca1c61002b42b8897f354563a254e7cf5` |

**Verified regression.** Before the fix, the new
[installed command probe](../../blackbox/fixtures/npm_tool.mjs) failed
on both minimum versions at the environment assertion, before the local
trial. Passing `process.env` explicitly kept all three values and left
the absent control unset. The stand-in reports only the dedicated
variables. The test restores the real debug tool (0.1.10) before the
local trial.

| Node / npm | Capped Linux x64 glibc results with Postgres 18.6 |
| --- | --- |
| 22.15.0 / 10.9.2 | `npm_tool` passed (1/1) |
| 23.11.0 / 10.9.2 | `npm_tool` passed (1/1) |
| 26.15.1 / 11.21.3 | `npm_tool`, `tool_mcp`, `structure_rig`, `local_postgres_paths`, `limits_local` passed (1 + 14 + 12 + 3 + 5) |

Each [npm run](../../blackbox/tests/npm_tool.rs) exercised both installation
paths, eight local commands including reset, and `dev` with a Node-only
`PATH`. It checked the native executable, CPU refusal and recovery,
SIGINT and SIGTERM handling, missing Git during deployment and Contributor
refusal through MCP. **Not verified:** macOS, Windows, published packages
or a release build. The minimum-version runs used the private packages.

To repeat with the prerequisites in [Reproduce the Linux evidence](#reproduce-the-linux-evidence),
set `node_bin` to the extracted distribution's absolute `bin` directory
and `pg_bin` to the existing Postgres 18 `bin` directory. Run once per
distribution. The test uses a disposable loopback registry for the
wrapper-only installation. The two-archive install runs offline.

```sh
env PATH="${node_bin:?}:$PATH" VIBE_TEST_PG_BIN="${pg_bin:?}" \
  CARGO_NET_OFFLINE=true CARGO_BUILD_JOBS=1 VIBE_TEST_THREADS=1 \
  VIBE_TEST_SCOPE_CAP=6G nice -n 18 scripts/test-scope.sh \
  scripts/test-capped.sh npm_tool
```

### Linux stand-in interpreter paths

**Verified at `44f2c1df` with Node 22.15.0 and 23.11.0.** A small test
ran the launcher with an ELF control and then with the fixture's script
in place of the native executable. The control succeeded in every case.
The script put `process.execPath` on its `#!` line. Direct execution
succeeded with a 51-byte interpreter path, failed with `ENOENT` for a
55-byte path containing a space, and failed with `ENOEXEC` for a 287-byte
path without spaces. In both failures the launcher terminated with
`SIGABRT` before the stand-in wrote its marker. This blocked the
environment check and all later checks in the same run.

**Read from source.** Linux [parses the interpreter name up to whitespace
and rejects a truncated name](https://github.com/torvalds/linux/blob/v6.12/fs/binfmt_script.c).
The [Linux execve manual](https://man7.org/linux/man-pages/man2/execve.2.html)
describes the interpreter line limit. A short relative interpreter name
resolves from the child process's working directory.

**Verified after the fixture change.** The [stand-in](../../blackbox/fixtures/npm_tool.mjs)
uses `#!./.probe-node`, a symlink to `process.execPath` in the disposable
project. The full `npm_tool` test passed on each minimum Node version
with both the 55-byte path containing a space and the 287-byte path
without spaces (four runs). A fifth run passed with Node 26.15.1 and
npm 11.21.3 at their usual location. Each run executed the stand-in
directly with an empty environment and confirmed that it reported the
missing variables and exited 37. The installed launcher separately
preserved all three supplied values.

The forwarding, signal and refusal checks all set the project as the
child's working directory. Each signal check consumed its own marker.
The missing API, unsupported architecture, version mismatch and missing
package checks found neither a native call nor a global fallback call.
The production launcher was unchanged.

To reproduce, use the same prerequisites as above. Set `node_bin` to
each extracted `bin` directory in turn. Use an executable temporary
directory on the same filesystem as Node. A hard link keeps the test
path visible in `process.execPath`; a symlink to the original Node binary
can resolve back to its original short path. The npm CLI can be symlinked.

```bash
(
  set -eu
  ulimit -c 0
  work=$(mktemp -d "$(dirname "${node_bin:?}")/node-path.XXXXXXXX")
  trap 'rm -rf -- "$work"' EXIT
  for name in "node here" "$(printf '%0140d/%0100d' 0 0)"; do
    bin="$work/$name"
    mkdir -p "$bin"
    ln "$node_bin/node" "$bin/node"
    ln -s "$node_bin/npm" "$bin/npm"
    (
      export PATH="$bin:$PATH"
      test "$(node -p process.execPath)" = "$bin/node"
      node -p 'process.version + " path bytes " + Buffer.byteLength(process.execPath)'
      env VIBE_TEST_PG_BIN="${pg_bin:?}" CARGO_NET_OFFLINE=true \
        CARGO_BUILD_JOBS=1 VIBE_TEST_THREADS=1 VIBE_TEST_SCOPE_CAP=6G \
      nice -n 18 scripts/test-scope.sh scripts/test-capped.sh npm_tool
    )
  done
)
```

## Darwin arm64 package selection on Linux

**Verified on Linux x64 glibc at `8c0442cf`, private packages 0.1.10.**
With only the local wrapper as input and no lockfile, npm 11.21.3 on
Node 26.15.1 fetched one native archive per install. Each fresh install
made one metadata GET for **each** of `@vibe-local/tool-darwin-arm64`,
`@vibe-local/tool-linux-x64` and `@vibe-local/tool-win32-x64`. The table
lists every subsequent archive GET. The registry saw no other requests.

| npm target flags | Process umask | Sole archive GET | Installed `vibe.mjs` and native `vibe` | Both notices |
| --- | --- | --- | --- | --- |
| `--os=darwin --cpu=arm64` | `022` | `/tool-darwin-arm64.tgz` | `0755` | `0644` |
| `--os=darwin --cpu=arm64` | `077` | `/tool-darwin-arm64.tgz` | `0700` | `0600` |
| `--os=linux --cpu=x64` | `022` | `/tool-linux-x64.tgz` | `0755` | `0644` |
| `--os=linux --cpu=x64` | `077` | `/tool-linux-x64.tgz` | `0700` | `0600` |

Each installation contained exactly the wrapper and the selected package
under `node_modules/@vibe-local`. The `.bin/vibe` symlink resolved to
`tool/vibe.mjs`. The native file matched the selected fixture byte for
byte. After the registry closed, the installed command printed
`vibe 0.1.10` with empty stderr. The Darwin run simulated the launcher's
host and executed a shell stand-in. npm itself ran as Linux x64 throughout.

### What the offline controls establish

**Verified with Node 22.15.0/npm 10.9.2 and Node 26.15.1/npm 11.21.3,
each under `022` and `077`.** The two npm versions agreed:

- Explicitly installing both local archives makes the native package a
  required dependency. On Linux, `npm install --offline --os=darwin
  --cpu=arm64 tool.tgz native.tgz` rejected the Darwin package with
  `EBADPLATFORM`, reporting Linux x64 as the current host. Supplying the
  Linux pair with Linux x64 flags succeeded. No run used `--force`.
- With only the wrapper declared and all candidates already resolved in
  a fixture lockfile, `npm ci --offline` installed the matching optional
  package for Darwin arm64 and Linux x64. Darwin x64 left only the wrapper;
  the [target list](../../scripts/npm-tool/target.mjs) has no Intel Mac
  package and the packer refused that target. This control exercises
  filtering. Only the unlocked npm 11 trial above measured registry GETs.
- `bsdtar` 3.8.11 on Linux listed exactly `package/{package.json,target.mjs,vibe.mjs}`
  in `tool.tgz` and `package/{package.json,vibe,LICENSE,THIRD-PARTY-LICENSES}`
  in `native.tgz`. All entries were regular files. `._vibe`, `.DS_Store`
  and an unrelated file stayed out. Both archived executables were `0755`;
  each generated `package.json` was `0644` under `022` and `0600` under
  `077`. After BSD tar extraction and after npm installation, executable
  modes matched the table. Both installed programs ran as the installing
  user. Only the Linux package specified `libc: ["glibc"]`.

**Read from source.** The [packer](../../scripts/npm-tool/pack.mjs)
sets the wrapper's executable mode and copies the native input. Only the
wrapper declares `bin`. In npm 11.21.3, Arborist's
[`build-ideal-tree.js`](https://github.com/npm/cli/blob/v11.21.3/workspaces/arborist/lib/arborist/build-ideal-tree.js)
calls `checkPlatform` with the requested CPU, OS and libc for optional
packages. Its required-package call omits those overrides. This explains
why the explicit Darwin install is a poor proxy for wrapper-only selection.

### Repeat the two trials

1. Use the Node/npm pairs above, one at a time, with the selected `bin`
   first on `PATH`. Start a fresh disposable directory for each umask.
   Set the umask **before** packing. Give each input directory a `0755`
   `vibe` shell script that prints `vibe 0.1.10` and a distinct target
   comment, plus `0644` fixture notices. For the archive checks also add
   the three exclusion controls above. Use only trusted stand-ins:
   `pack.mjs` executes `vibe --version`.
2. Run `node scripts/npm-tool/pack.mjs INPUT OUTPUT` for Linux. For Darwin
   insert `--require /absolute/path/to/sim.cjs` after `node`, using this
   temporary file. Use separate output directories. Apply the same preload
   only to the Darwin launcher smoke test, never to npm. Change `arm64` to
   `x64` for the unsupported packer control.

   ```js
   Object.defineProperties(process, {
     platform: { value: "darwin" }, arch: { value: "arm64" }
   });
   ```

3. Inspect each archive with `bsdtar -tzf ARCHIVE` and Python
   `tarfile` (`TarInfo.isfile()` and `TarInfo.mode`). Extract into an
   empty directory with `bsdtar -xzf ARCHIVE -C DEST --strip-components=1`.
   Compare contents, manifest constraints and modes with the inputs.
4. For the offline trials use `--ignore-scripts --offline --no-audit
   --no-fund --no-update-notifier`. Try the explicit pairs above first.
   For `npm ci`, create a fresh private project whose sole dependency is
   `@vibe-local/tool` at `file:` plus the absolute path to `tool.tgz`.
   In a v3 lockfile put the root manifest at `packages[""]` and the four
   package manifests under their `node_modules/@vibe-local/...` keys.
   Add `resolved` local `file:` URLs and `integrity` (`sha512-` plus
   base64 of the archive digest). Mark the three native entries
   `optional: true`. Use a manifest-only Windows tarball with the matching
   version, `os: ["win32"]` and `cpu: ["x64"]`. Repeat with each OS/CPU
   pair, including Darwin x64.
5. For the unlocked trial use Node 26 and the
   [loopback fixture](../../blackbox/fixtures/npm_tool_install.mjs) as a
   template. Bind a new HTTP server to `127.0.0.1:0` per install. Keep its
   three metadata responses and exact versions. Log decoded paths before
   filtering. Serve **both** Linux and Darwin `native.tgz` files at the
   corresponding URLs in the table, regardless of the requested target.
   Reject credentials, unexpected Host headers, non-GETs and unknown paths.
   Count any request for the Windows archive even though it returns 404.
6. Start with an empty HOME, fresh cache, unused user/global npmrc paths,
   no inherited credentials or proxies, and a separate project containing
   only `{"private":true}` in `package.json`. Set `npm_config_registry`
   to `http://127.0.0.1:PORT/` using the bound port. For npm alone, set
   `ONLY_PORT` to that port and `NODE_OPTIONS=--require=/absolute/path/to/guard.cjs`.
   This guard restricts Node TCP connections in the fixture:

   ```js
   const net = require("node:net");
   const connect = net.Socket.prototype.connect;
   net.Socket.prototype.connect = function (...args) {
     const o = Array.isArray(args[0]) ? args[0][0] : args[0];
     if (o?.host !== "127.0.0.1" || String(o.port) !== process.env.ONLY_PORT || o.path)
       process.exit(92);
     return connect.apply(this, args);
   };
   ```

   Run the following in the project
   with a 30-second child timeout. Use the **same local wrapper** for
   both targets. Do not pass a native archive or `--offline` here.

   ```sh
   npm install --no-package-lock --ignore-scripts --no-audit --no-fund \
     --no-update-notifier --fetch-retries=0 --fetch-timeout=5000 \
     --os="$os" --cpu="$cpu" "$wrapper"
   ```

7. Close the server, check the request list, installed files, modes and
   symlink, then run `node_modules/.bin/vibe --version` offline with the
   npm guard removed and `NODE_OPTIONS=--require=/absolute/path/to/sim.cjs`
   for Darwin only. Remove
   the disposable project, cache, server files and archives after checking.

**Not verified.** These runs used Linux, a simulated Darwin target and
private fixtures. Apple tar, APFS case and Unicode behavior, extended
attributes, quarantine and Gatekeeper, Mach-O loading, real macOS npm
permissions, Postgres, CPU limits and cleanup still need a native Apple
silicon run. No public registry or release binary was tested.

## Windows x64 package selection on Linux

**Verified on Linux x64 glibc starting at `0732eb53`, with Node 26.15.1,
npm 11.21.3 and private fixture version 0.1.10.** These are simulations
of the Windows target on Linux, not native Windows results.

### Package layout and manifest

Running the unmodified [packer](../../scripts/npm-tool/pack.mjs) with a
local CommonJS preload that replaced `process.platform`, `process.arch`
and `process.execPath` (to reach a disposable `node_modules/npm/bin/npm-cli.js`)
produced both archives. The native fixture was an executable POSIX shell
script named `vibe.exe` that printed the version; no PE image was used.
The Windows CLI branch in the packer ran the Linux npm executable.

- `native.tgz` contained exactly `package/LICENSE`,
  `package/THIRD-PARTY-LICENSES`, `package/package.json` and
  `package/vibe.exe`. Its manifest was:

  ```json
  {"name":"@vibe-local/tool-win32-x64","version":"0.1.10","private":true,"os":["win32"],"cpu":["x64"]}
  ```

  It had no `libc`, `bin` or `engines`. The Linux fixture supplied the
  archive modes `0755` for `vibe.exe` and `0644` for the other files;
  those modes say nothing about Windows ACLs or executable permissions.

- `tool.tgz` had the wrapper's `bin: {"vibe":"vibe.mjs"}`, `engines.node:
  "^22.15.0 || >=23.11.0"` and exact optional dependencies on all three
  private native packages. The wrapper manifest matched the Linux pack
  run. The native package has no `bin`, so only the wrapper supplies
  the installed command entry.

### Unlocked loopback selection and installed files

With a fresh HOME, cache and project containing only `{"private":true}`,
each install ran with `--ignore-scripts --no-audit --no-fund
--no-update-notifier --no-package-lock --fetch-retries=0
--fetch-timeout=5000`, no inherited proxy or credentials, and only the
local `tool.tgz` on the command line. A disposable HTTP server bound to
`127.0.0.1:0` served metadata for all three targets and local native
archives for the Windows and Linux targets. A preload restricted npm's
TCP connections to that numeric host and port; no unexpected requests
were observed. Each install was repeated under umask `022` and `077`.

| `--os` / `--cpu` | umask | Metadata GETs | Only native archive GET | Installed native files | Linux `.bin` entries |
| --- | --- | --- | --- | --- | --- |
| `win32` / `x64` | `022` | Darwin, Linux, Windows | `/tool-win32-x64.tgz` | `LICENSE`, `THIRD-PARTY-LICENSES`, `package.json`, `vibe.exe` | `vibe` only |
| `win32` / `x64` | `077` | Darwin, Linux, Windows | `/tool-win32-x64.tgz` | same | `vibe` only |
| `linux` / `x64` | `022` | Darwin, Linux, Windows | `/tool-linux-x64.tgz` | `LICENSE`, `THIRD-PARTY-LICENSES`, `package.json`, `vibe` | `vibe` only |
| `linux` / `x64` | `077` | Darwin, Linux, Windows | `/tool-linux-x64.tgz` | same | `vibe` only |

Each result contained only the wrapper and the selected native package
under `node_modules/@vibe-local`. npm fetched one native archive per
install, despite requesting metadata for every optional candidate. No
package lockfile was written. Installed wrapper/native/license modes
were `0755`/`0755`/`0644` under `022` and `0700`/`0700`/`0600` under
`077` on Linux.

### Shim and launch boundaries

**Verified on Linux, not Windows:** `node_modules/.bin` contained only
the symlink `vibe` to `@vibe-local/tool/vibe.mjs`; it contained no
`vibe.cmd`, `vibe.ps1` or separate `vibe` executable. npm's `bin-links` chooses
shim behavior from npm's actual host platform, not from `--os`. In the
local npm 11.21.3 source, `node_modules/bin-links/lib/is-windows.js`
checks `process.platform === "win32"`, and `shim-bin.js` passes the
wrapper's bin target to `cmd-shim` for the base name plus `.cmd` and
`.ps1` on Windows. That Windows shim generation and execution were not
run here.

**Simulation only:** running the installed wrapper through Node with a
preload setting `process.platform="win32"` and `process.arch="x64"`
selected `@vibe-local/tool-win32-x64`, found its `vibe.exe`, and entered
the `spawnSync` branch; the POSIX shell fixture then printed
`vibe 0.1.10`. This confirms manifest lookup and branch selection against
the fixture, not loading a Windows PE executable or preserving Windows
child-process behavior.

**Not verified.** Native `vibe.exe` loading and arguments, Windows npm
`vibe`/`vibe.cmd`/`vibe.ps1` generation and invocation, PowerShell
execution policy, Windows ACLs and executable semantics, drive-letter
and Unicode paths, junctions, console signals, child cleanup, native
Windows Node's bundled-npm path, and the Windows Postgres and local
Application loop all still require a real Windows run. No public registry
or Windows release binary was used.

### Simulated Windows launcher folder defaults

**Verified by simulation on Linux x64 glibc at `32e28c26`.** The
two focused tests in [the npm test](../../blackbox/tests/npm_tool.rs)
drive the [fixture](../../blackbox/fixtures/npm_tool_windows_folders.mjs)
with Node 26.15.1 and npm 11.21.3. The Windows-mode run packs the private
package with a packer preload and installs the local `tool.tgz` with
`--os=win32 --cpu=x64`. npm fetches the matching optional native package
from a disposable loopback registry. The test starts the installed
`node_modules/.bin/vibe` through Node with a test-only preload that reports
`process.platform` as `win32` and `process.arch` as `x64`. The native
package is an executable Node-script stand-in named `vibe.exe` (with
`#!/usr/bin/env node`); no PE image, Windows Node or Windows npm is
involved. The stand-in records the managed variables and probe arguments
and exits 37.

The simulated Windows install and launch established, against that
stand-in:

- Fully qualified ordinary drive paths (`C:\...` and `C:/...`) and UNC
  paths with either or mixed separators (including `//server/share/...`
  and share roots) are accepted. Verbatim/extended drive and UNC paths
  (`\\?\C:\work`, `\\?\UNC\server\share\work`, with forward or mixed
  separators after the prefix) are also accepted. Empty, relative,
  drive-relative, root-relative, relative verbatim drive,
  device-namespace (`\\.\pipe\...` and `//./pipe/...`) and incomplete UNC
  values (including `\\?\UNC\server`) are rejected. Spaces and Unicode
  are preserved, no path is made from the working directory, and the
  launcher creates no folders.
- A usable `XDG_CONFIG_HOME` or `XDG_DATA_HOME` is kept independently and
  missing ones fall back to separate `Config` and `Data` subfolders under
  a usable `LOCALAPPDATA`. An absolute `HOME` suppresses those
  `LOCALAPPDATA` roots while keeping any valid XDG root and leaving an
  absent other root absent. When both XDG roots are already usable, an
  existing non-absolute `HOME` is left exactly as supplied. When
  `LOCALAPPDATA` is unusable, a fully qualified `USERPROFILE` becomes
  `HOME`. An absolute `HOME` is kept, and `APPDATA` is not used for the
  XDG roots.
- `TMPDIR` is kept whenever present, including an empty value. Otherwise
  the first fully qualified `TEMP` then `TMP` becomes `TMPDIR`, and a
  missing setting remains absent.
- Environment names are matched case-insensitively. Duplicate spellings
  of managed and probe names are reduced to one entry before the child
  starts. Other variables, probe arguments, native stderr and exit status
  37 are preserved.
- The POSIX control installs the normal Linux package and launches it
  without a platform preload. It confirms that supplied Windows variables
  pass through unchanged and that the launcher invents no XDG root, `HOME`
  or `TMPDIR`.

The focused run passed both tests (2 passed, 0 failed):

```sh
nice -n 19 env PATH="${node_bin:?}:$PATH" CARGO_NET_OFFLINE=true \
  CARGO_BUILD_JOBS=1 VIBE_TEST_THREADS=1 VIBE_TEST_SCOPE_CAP=4G \
  scripts/test-scope.sh cargo test -p blackbox --test npm_tool npm_launcher_ -- \
  --test-threads=1
```

**Not verified.** Native Windows path handling, ACLs, npm
`.cmd`/`.ps1` shims, loading a real `vibe.exe`, direct invocation without
npm, Windows console and signal behavior, parent termination and child
cleanup, and the local development loop still need a Windows run.

### Repeat on Linux

1. Use Node 26.15.1/npm 11.21.3 and disposable fixture directories. Make
   a trusted `vibe.exe` shell stand-in that prints `vibe 0.1.10`, with
   `LICENSE` and `THIRD-PARTY-LICENSES`; make an equivalent `vibe` input
   for the Linux control. Run the unmodified packer with a preload that
   sets `platform` to `win32` and `arch` to `x64` for the Windows target.
   If exercising its Windows CLI selection, point `process.execPath` at
   a disposable node path next to a bundled `npm/bin/npm-cli.js`; this
   remains Linux npm. Pack Linux without the preload.
2. Inspect the archives with `bsdtar -tzf` and the manifests, then start a
   fresh loopback HTTP registry for each installation. Return candidate
   metadata for `tool-darwin-arm64`, `tool-linux-x64` and
   `tool-win32-x64`, but log every request and serve the Windows and
   Linux archives without matching the registry host to the requested
   target. Reject non-GETs, credentials and unknown paths.
3. Start each project with only `{"private":true}`. Use a clean HOME,
   cache and user/global npmrc paths, no proxy variables, and a preload
   guard that only permits a socket to `127.0.0.1` on the bound port.
   Install the local `tool.tgz` with the flags above and `--os=win32
   --cpu=x64`; repeat with `--os=linux --cpu=x64`. Repeat both under umask
   `022` and `077`. Assert the three metadata names, the single matching
   archive GET, no lockfile, exact installed file sets, symlink target,
   and modes. Verify no `.cmd`/`.ps1` exists on Linux. Only then run a
   simulated `win32` wrapper preload if checking the `vibe.exe` selection
   branch; keep it separate from native Windows claims. Remove the
   disposable registry, homes, projects and archives.
