# Oversized database value: peak memory for one 200 MiB value

Date: 2026-12-26. Code: `e6b0ff23be147d16d9cdaeeaa2763972af338af9`
(`v0.1.11-128-ge6b0ff23`). Postgres 18.6. This measures the remaining
unmeasured part of risk 5 on #55: peak memory when a real Application
reads a single 200 MB database value.

**Result.** **[verified]** In all trials the platform's own resident
memory was flat (about 59 MiB, at most +0.3 MiB from baseline), its engine
process rose about 2 MiB during the request, and the Postgres tree rose
from roughly 190–213 MiB to 791–814 MiB. The peak in Postgres was one
child backend at 620.8 MiB; the postmaster's own lifetime high-water mark
stayed 36.2 MiB. The default 8 MiB `statement-size` refused the result as
`{ error: { kind: "limit", limit: "bytes" } }` in each trial, and the next
request and another Application were served normally. This is an
observation on one debug build and the harness's local Postgres, not a
memory limit or a production sizing guarantee.

## Primary evidence and method

The primary evidence is the [raw log](oversized-database-value.log), produced
by [the probe](oversized-database-value.rs). A separate run under the same
command also passed with the same shape; the log beside this note is the
last run.

**[read from source]** The probe uses the real `blackbox` rig and the
`limits.js` fixture Application `limited` with its own database, beside the
honest fixture Application `payroll`. It sends one real Application query
through `GET /sql?sql=...`:
`SELECT repeat('x', 209715200)` (209,715,200 bytes = 200 MiB). The
installation's `statement-size` was confirmed through the API as the default
8 MiB. The program and its engine processes ran under the rig's existing
768 MiB memory cap; the whole test ran under `scripts/test-capped.sh`'s
unchanged 6 GiB scope, with `VIBE_TEST_THREADS=1` and one program at a time
(`memory_cap::locked`). No cap was raised.

**[read from source]** The probe starts one fresh program, warms it with a
real `select 1`, and then runs three sequential oversized-query trials on the
same program. A sampler thread reads `/proc/<pid>/status` every 10 ms during
each request:

- **Platform:** the program PID (`resident_bytes`: `VmRSS + VmSwap`).
- **Engine:** the `limited` Application's engine process PID, read the same
  way.
- **Postgres:** the harness's shared Postgres postmaster PID plus all its
  descendants found through `/proc/<pid>/task/*/children`, read the same way,
  bounded at 1,024 processes. Each sample records their total, the largest
  single resident process, and counts. This includes the harness's other
  backends and system processes on that shared instance.

Baseline is read immediately before the request, peak is the largest sample
while the request ran (10 ms sampling), and after is read immediately after
the response. Request duration, response, refusal kind/limit, follow-up
`select 1`, and lifetime `VmHWM` (for the program, the engine and the
postmaster) are recorded in the log.

## Memory observations

**[verified]** Unit is MiB (`VmRSS + VmSwap` summed where stated). Raw bytes
are in the log.

| Trial | Phase | Platform | Engine | Platform+Engine | Postgres tree total | Postgres max single | Postgres live processes |
|---:|---|---:|---:|---:|---:|---:|---:|
| 1 | baseline | 58.8 | 50.5 | 109.4 | 190.2 | 36.2 | 13 |
| 1 | peak | 58.9 | 52.8 | 111.7 | 790.5 | 620.8 | 13 |
| 1 | after | 58.9 | 52.1 | 111.0 | 169.7 | 36.2 | 12 |
| 2 | baseline | 58.9 | 53.5 | 112.4 | 190.6 | 36.2 | 13 |
| 2 | peak | 59.0 | 55.6 | 114.6 | 811.9 | 620.8 | 14 |
| 2 | after | 59.0 | 54.9 | 113.9 | 191.5 | 36.2 | 13 |
| 3 | baseline | 59.0 | 56.2 | 115.2 | 213.4 | 36.2 | 14 |
| 3 | peak | 59.1 | 58.4 | 117.4 | 813.8 | 620.8 | 14 |
| 3 | after | 59.1 | 57.6 | 116.7 | 193.1 | 36.2 | 13 |

- **[verified]** The platform stayed between 58.8 and 59.1 MiB; its sampled
  peak was at most 0.3 MiB above that trial's baseline. The
  platform+engine peak was 111.7–117.4 MiB, well under the 768 MiB program
  cap (the program had about 59 MiB resident).
- **[verified]** The engine rose 2.1–2.3 MiB inside each request
  (50.5→52.8, 53.5→55.6, 56.2→58.4). Its baseline and after values drifted
  upward across the three sequential trials (baseline 50.5→53.5→56.2 MiB;
  after 52.1→54.9→57.6 MiB). This may be V8/heap behavior on the same
  process; three trials cannot distinguish retention from a slow leak
  **[not verified]**.
- **[verified]** Postgres absorbed the value: the shared tree peaked at
  790.5–813.8 MiB, and its largest child process was 620.8 MiB each time.
  The postmaster's lifetime `VmHWM` remained 36.2 MiB, so the growth was in
  a child backend. After each refusal the tree fell to 169.7–193.1 MiB
  (below that trial's baseline) and the largest single process returned to
  36.2 MiB; the live process count was one lower than baseline in trials 1
  and 3 and equal in trial 2 (the request's backend/connection is created or
  reused by the harness's pooled instances).
- **[read from source]** The platform's executor reads a row header and
  refuses a result whose bytes would pass the remaining statement-size bound
  without delivering that value to the Application; the Application receives
  the limit error. That matches the observed small platform/engine growth
  while Postgres holds the large value. The exact attribution of every
  engine byte to V8 bookkeeping versus request handling was not profiled
  **[not verified]**.

## Refusal and continued service

**[verified]**

| Trial | Request duration (ms) | HTTP | Answer | Samples | Follow-up `select 1` rows | Follow-up (ms) | Platform `VmHWM` (MiB) | Engine `VmHWM` (MiB) | Postmaster `VmHWM` (MiB) |
|---:|---:|---:|---|---:|---:|---:|---:|---:|---:|
| 1 | 1276.8 | 200 | `{ error: { kind: "limit", limit: "bytes" } }` | 125 | 1 | 51.7 | 58.9 | 52.1 | 36.2 |
| 2 | 1180.2 | 200 | `{ error: { kind: "limit", limit: "bytes" } }` | 116 | 1 | 55.5 | 59.0 | 54.9 | 36.2 |
| 3 | 1202.2 | 200 | `{ error: { kind: "limit", limit: "bytes" } }` | 118 | 1 | 51.9 | 59.1 | 57.9 | 36.2 |

The final checks in the log passed: the program and the `limited` engine PID
were unchanged and alive, one engine process was started for the
Application and none ended, and `assert_still_served()` passed (`limited`
and the neighbouring honest Application both answered). The request itself
answered HTTP 200 because the oversize was an operation error inside the
Application's `query` call, not a platform request-limit response.

**[read from source]** The refusal is the contract's result past
`statement-size`: `{ error: { kind: "limit", limit: "bytes" } }`, with the
Operation log entry failed `bytes`. The probe also asserts the Application's
next query succeeds after each refusal.

## Limits and what was not verified

- **One local debug build.** Linux x86-64, 24 available logical CPUs, debug
  `vibe` without release optimization, one test process with one program at
  a time, harness Postgres 18.6 with its disposable settings
  (`shared_buffers=64MB`, `fsync=off`). No release image, container, remote
  Postgres, TLS, production traffic, concurrent requests or multi-tenant
  load was measured **[not verified]**.
- **Sampling and accounting.** RSS was sampled every 10 ms; shorter peaks
  can be missed **[not verified]**. `VmRSS + VmSwap` includes shared pages in
  every process's RSS, so the Postgres tree total double-counts shared
  memory and includes idle/server processes and the harness's other
  connections; the single-process maximum is the clearer attribution
  **[verified observation; accounting limitation read from Linux docs]**.
  `VmHWM` is a process-lifetime high-water mark, not a per-trial value, and
  does not include swap; it is reported separately for completeness. The
  `10 ms` sampler reads `/proc`, not an allocator profile; no allocation
  stack or exact live-object count was obtained **[not verified]**.
- **One shape and size.** Only one `SELECT repeat('x', 209715200)` value was
  measured. Wide rows, multiple columns, TOASTed values, `jsonb`, binary
  values, `COPY`, values much larger than 200 MiB, and queries that build
  several large values in one statement were not measured **[not verified]**.
- **No conclusion about leaks or limits.** The three sequential engine
  baseline increases (about 2.7–3.0 MiB each) do not establish a leak or
  retention; no long idle or repeated-burst test was run. The Postgres peak
  of about 621 MiB for a 200 MiB value is an observation on this query and
  version, not a proven minimum or upper bound **[not verified]**.

## Reproduction

The probe is kept with the research notes and is copied temporarily into
`blackbox/tests`; keep the temporary file absent before running, and run
once per fresh test process. The probe overwrites
`docs/research/oversized-database-value.log` on success; preserve a previous
log separately if needed.

```sh
set -eu
test ! -e blackbox/tests/oversized_database_value.rs
cp docs/research/oversized-database-value.rs blackbox/tests/oversized_database_value.rs
trap 'rm -f blackbox/tests/oversized_database_value.rs' EXIT
CARGO_BUILD_JOBS=2 VIBE_TEST_THREADS=1 nice -n 19 scripts/test-capped.sh oversized_database_value
```

The run uses the existing 6 GiB scope from `scripts/test-capped.sh`, one
program at a time, the 768 MiB program/engine rig cap inside the probe, and
the repository's debug test build. The test passes only after the refusal,
follow-up, PID and liveness assertions and then writes the log.
