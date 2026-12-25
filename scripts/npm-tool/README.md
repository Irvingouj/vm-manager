# Local npm rehearsal

Use a trusted, unpacked tool for the current machine. The input directory
must contain `vibe` (`vibe.exe` on Windows), `LICENSE` and
`THIRD-PARTY-LICENSES`. Packing executes the program to check its version.
Use a fresh output path and a temporary filesystem that permits execution.

Only the private launcher package declares `engines.node`:
`^22.15.0 || >=23.11.0`. This is a conservative range shared across
platforms. Linux and macOS need `process.execve` (added in Node 22.15.0
and 23.11.0) to preserve the launcher PID. Windows uses `spawnSync`
and does not need `execve`. npm can treat `engines` as a warning, so
the POSIX launcher also checks for the function at startup.
The launcher passes `process.env` explicitly. On Node 22.15.0 and 23.11.0,
omitting it starts the native tool with an empty environment. This can
lose the Builder's `PATH` and `VIBE_LOCAL_POSTGRES_BIN` even when
`vibe --version` works. On Windows the launcher supplies missing or
unusable folder defaults (`XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `HOME`,
`TMPDIR`) while preserving usable fully qualified XDG/HOME values and an
existing `TMPDIR`; POSIX passes the environment unchanged.

On Linux x64 glibc the workspace gate includes `npm_tool`. Node 22.0–22.14
and 23.0–23.10 cannot run the positive launch and signal checks. The test
fails with a prerequisite diagnostic; put a supported Node and npm first
on `PATH` for the gate. The project and SDK still require Node 22 or later.

From the repository root, with `input`, `output` and `version` set to the
unpacked directory, new directory and expected version without `v`:

```sh
node scripts/npm-tool/pack.mjs "$input" "$output"
node blackbox/fixtures/npm_tool_install.mjs "$output" "$version"
```

`tool.tgz` is a private launcher. `native.tgz` holds the host build.
`@vibe-local` is a fixture scope. The second command installs only
`tool.tgz` in a temporary project. A loopback registry advertises all
three targets. The check requires npm to fetch only the host archive
and verifies the installed command's version. Both commands isolate
npm's configuration and cache. Neither publishes anything.

## Rehearse an archive through the launcher

On Linux x64 glibc and Apple silicon macOS, with Node `^22.15.0 || >=23.11.0`
and `process.execve`:

```sh
scripts/try-tool.sh --archive <archive> --npm
```

After the ordinary archive checks, it packs the unpacked tool with
`pack.mjs` and installs `tool.tgz` and `native.tgz` offline into an empty
private project with a disposable home, npm configuration and cache. It
checks the installed launcher's version, then runs the ordinary rehearsal
through `node_modules/.bin/vibe`; the new Application's npm install and the
local Postgres download keep their normal network flow. Without `--npm`,
`scripts/try-tool.sh` is unchanged.

## Try a local Application

For the longer trial, supply an existing Postgres 18 `bin` directory
and the repository's prepared `node_modules` for this host. Use trusted
inputs only. The trial also requires `tar` on `PATH`.

```sh
node blackbox/fixtures/npm_tool_install.mjs "$output" "$version" "$pg_bin" "$PWD/node_modules"
```

After the same installation, the [local loop](local-loop.mjs) uses the
installed command to create a disposable Application. It extracts the
starter's own SDK and links the four required packages after comparing
their versions with the generated manifest. No Application dependencies
are fetched. The trial checks two greetings for `outsider`, runs
`vibe local reset`, then checks another greeting. It compares the Postgres
18 system identifier in `global/pg_control` across runs and checks
`pg_ctl status` after each command with a data directory.

The same trial then replaces the disposable starter's handler and sets
`request-cpu` to 100 ms in `vibe.dev.json`. Three installed `request --json`
commands check a CPU refusal (`500`, `x-vm-limit: cpu` and a `cpu` record),
a timer wait longer than the CPU budget and a healthy response as `outsider`.
Each command has a 30-second timeout. These commands start separate local
runs. The temporary Application and home are removed when the trial ends.

To repeat the eight calls with an existing installation, pass the project
containing `node_modules/.bin/vibe` as `install`:

```sh
node scripts/npm-tool/local-loop.mjs "$install" "$pg_bin" "$PWD/node_modules"
```

## Repeat on one development server (Linux)

The Rust `npm_tool` test also launches `vibe dev` through the two-archive
installation. It checks `/proc/<pid>/exe` against the native package,
selects `outsider` through the local test User page and requests the same
three paths on one listener. It sends SIGINT and checks for exit zero and
surviving processes. This checks the service across requests. The test
does not track engine process identity. Run it with the capped command
below; this part requires Linux.

The Linux test gives the installed commands a private `PATH` containing
only `node`. The driver still uses npm to install the tool and `tar` to
unpack the SDK. Postgres runs from the supplied absolute directory.
After `dev` stops, the same installed tool signs in to a disposable
loopback installation as a Builder. `deploy --json` must exit 1 with
`git-missing`. The Builder must still get 404 for the Application.
The test gives no approval to upload source or discard data.

The Linux test also substitutes a script for the installed executable
to observe arguments, environment and signals. Its `#!./.probe-node`
interpreter is a symlink in the disposable project. Run the stand-in
from that directory: Linux resolves the interpreter relative to the
working directory. This keeps spaces and long Node paths out of the
interpreter line and lets the probe start even with an empty environment.
See [how to repeat the path checks](../../docs/research/portable-tool-gaps.md#linux-stand-in-interpreter-paths).

## Check deployment permissions through MCP (Linux)

The same test restores Git on the MCP process's `PATH`, commits the
project and has another User create an Application of the same name on
the disposable installation. The signed-in Builder has no Contributor
access. The test initializes the installed `vibe mcp`, calls `vibe_deploy`
without approval flags and expects `not-a-contributor`. It checks the
Application, Versions and checkout for changes, then checks that the
session answers a ping and exits cleanly when its input closes.
This exercises the permission check independently of source upload
approval. The separate startup tests still cover SIGINT and SIGTERM.

## Check Postgres discovery with a cold cache

On Linux, set `pg_bin` to the absolute path of an existing Postgres 18
`bin` directory. With the dependencies above and Cargo dependencies
already available, run this from the repository root:

```sh
(
  set -eu
  cold=$(mktemp -d)
  trap 'rm -rf -- "$cold"' EXIT
  unset VIBE_TEST_PG_BIN
  export PATH="${pg_bin:?set pg_bin to the Postgres 18 bin directory}:$PATH"
  export XDG_CACHE_HOME="$cold" CARGO_NET_OFFLINE=true
  nice -n 19 env CARGO_BUILD_JOBS=2 VIBE_TEST_THREADS=1 scripts/test-capped.sh npm_tool
  test ! -e "$cold/vm-blackbox"
)
```

## Evidence and limits

- **Verified on Linux x64 glibc:** before the fix the installed command
  lost all three test variables on Node 22.15.0 and 23.11.0. The
  [probe](../../blackbox/fixtures/npm_tool.mjs) checks Unicode text,
  an empty value, an embedded `=` and a deliberately absent variable.
  It reports only these test values. After the fix, both versions passed
  `npm_tool` with npm 10.9.2, including the local trial with the restored
  native tool and Postgres 18.6. See the [distribution checks and
  results](../../docs/research/portable-tool-gaps.md#posix-launcher-environment-at-the-node-version-boundaries).
- **Verified on Linux x64 glibc with Node 26.15.1 and npm 11.21.3:**
  the installed launcher declared the range above and the native package
  had no `engines` field. With `process.execve` masked in that same Node,
  the launcher exited 1, left stdout empty and printed one diagnostic.
  The native stand-in wrote a marker in the control run and none in the
  refusal case. Masking the API in the test driver separately produced
  the gate prerequisite error. The separate checks on Node 22.14.0 and
  23.10.0 observed the same launcher refusal with the real API absent.
- **Verified locally on Linux x64 glibc:** `scripts/test-capped.sh npm_tool`
  runs the longer trial with a debug build and fixture notices. The rig
  checks `VIBE_TEST_PG_BIN`, then `PATH` and standard installation
  directories, then the already unpacked Postgres 18 cache. An invalid
  override stops discovery. A cache miss ends the offline trial without
  creating a cache or downloading Postgres. The cold-cache check passed
  with a disposable Postgres 18.6 directory on `PATH` alone.
  The test traces all eight calls through the installed npm entry point,
  checks for surviving processes and tests missing Postgres and missing
  Application dependencies. It also installs both archives
  offline. The POSIX launcher replaces itself with the tool, preserving
  its PID. The test sends SIGINT and SIGTERM to that PID during an MCP
  session and during `dev` startup with a controlled Postgres probe. It
  checks the process group and the separate probe PID. The interruption
  check stops `dev` before a real database starts.
- **Verified on Linux x64 glibc by simulation only — not native Windows —
  with Node 26.15.1 and npm 11.21.3:** the two focused `npm_tool` tests
  exercise the installed package. The Windows test packs and installs the
  private package from a loopback registry, then launches the installed
  `.bin/vibe` with a test-only preload reporting `win32`/`x64` and a
  recording Node-script stand-in named `vibe.exe` (`#!/usr/bin/env node`).
  It checks ordinary drive and UNC paths with either or mixed separators,
  verbatim drive and UNC paths, rejection of device namespaces and
  incomplete or relative forms, XDG/`HOME`/`LOCALAPPDATA`/`USERPROFILE`
  defaults including preserving a non-absolute `HOME` when both XDG roots
  are usable, `TMPDIR`/`TEMP`/`TMP` choices, case-insensitive names and
  duplicate spellings, unchanged arguments and exit status, and no folder
  creation. The POSIX control installs the normal Linux package offline
  and launches it without the platform preload, checking that Windows
  variables pass through unchanged and no folder setting is invented
  (2 passed). See the
  [simulated launcher folder defaults](../../docs/research/portable-tool-gaps.md#simulated-windows-launcher-folder-defaults).
- **From source:** [release workflow](../../.github/workflows/release.yml)
  and [release instructions](../../docs/releasing.md) cover Linux x64
  (glibc 2.35 ceiling) and macOS arm64 archives. This rehearsal leaves
  those archives and the release workflow unchanged.
- **Unverified:** native npm execution on macOS and Windows. The Windows
  launcher folder defaults have only been checked by Linux simulation;
  native Windows path handling, ACLs, `.cmd`/`.ps1` shims, a real
  `vibe.exe`, direct invocation without npm, Windows console and signal
  behavior, parent termination and the local development loop remain
  unverified. Windows also still needs engine IPC
  ([ADR 0024](../../docs/adr/0024-each-applications-code-runs-in-a-process-of-its-own.md)),
  alternatives to Unix signals and filesystem operations, and standard-user
  checks for the [Postgres path fallback](../../docs/research/local-postgres-without-docker.md).
  Windows uses a child process in the launcher; console interrupts and
  parent termination need separate checks for surviving processes.
  The [CPU watchdog spike](../../docs/research/execution-core-on-three-platforms.md)
  predates the current program. Its Windows result needs rechecking.
