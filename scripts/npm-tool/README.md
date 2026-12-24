# Local npm rehearsal

Use a trusted, unpacked tool for the current machine. The input directory
must contain `vibe` (`vibe.exe` on Windows), `LICENSE` and
`THIRD-PARTY-LICENSES`. Packing executes the program to check its version.
Use a fresh output path and a temporary filesystem that permits execution.
The POSIX launcher needs Node with `process.execve` (added in 22.15.0 and
23.11.0). The Linux check ran with Node 26.15.1 and npm on `PATH`.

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

## Evidence and limits

- **Verified locally on Linux x64 glibc:** `scripts/test-capped.sh npm_tool`
  uses a debug build and fixture notices. It also installs both archives
  offline. The POSIX launcher replaces itself with the tool, preserving
  its PID. The test sends SIGINT and SIGTERM to that PID during an MCP
  session and during `dev` startup with a controlled Postgres probe. It
  checks the process group and the separate probe PID. A running database
  and a full Application build are outside this check.
- **From source:** [release workflow](../../.github/workflows/release.yml)
  and [release instructions](../../docs/releasing.md) cover Linux x64
  (glibc 2.35 ceiling) and macOS arm64 archives. This rehearsal leaves
  those archives and the release workflow unchanged.
- **Unverified:** native npm execution on macOS and Windows. Windows still
  needs engine IPC ([ADR 0024](../../docs/adr/0024-each-applications-code-runs-in-a-process-of-its-own.md)),
  alternatives to Unix signals and filesystem operations, and standard-user
  checks for the [Postgres path fallback](../../docs/research/local-postgres-without-docker.md).
  Windows uses a child process in the launcher; console interrupts and
  parent termination need separate checks for surviving processes.
  The [CPU watchdog spike](../../docs/research/execution-core-on-three-platforms.md)
  predates the current program. Its Windows result needs rechecking.
