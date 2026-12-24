# Identity verification on three consecutive single-row UPDATEs

Follow-up to [Identity and Change history capture](history-capture-cost.md)
for [Review findings: identity and capture](https://github.com/Irvingouj/vm-manager/issues/59).
The budget is about 30 µs per changed row for identity verification.
The [original run](history-capture-xid.log) measured one captured UPDATE
per instrumented operation on Postgres 18.6. This experiment compares
positions **within** an operation on the same server.

## Verified: the first verification was slower in all 14 rounds

The private server reported Postgres 18.6. All 42 measured statements
changed one row and called each monitored function once. First-position
verification exceeded 30 µs in 14/14 rounds, second in 14/14 and third
in 7/14. The single-statement budget remains open.

Medians in µs, seven rounds per phase. A is `vm.attached`, including
`vm.transaction_key` (K). Differences are computed within each round
before taking medians. The log retains all three differences per round.

| Extra connections | A1 | A2 | A3 | A1−A2 | A1−A3 | A2−A3 |
|---:|---:|---:|---:|---:|---:|---:|
| 0 | 129.481 | 36.197 | 27.402 | 91.759 | 102.079 | 7.325 |
| 24 | 135.145 | 36.424 | 30.948 | 98.899 | 101.698 | 7.774 |

| Extra connections | K1 | K2 | K3 | Median of (A1−K1)−(A3−K3) | UPDATE 1 | UPDATE 2 | UPDATE 3 |
|---:|---:|---:|---:|---:|---:|---:|---:|
| 0 | 20.961 | 17.365 | 13.889 | 95.007 | 1510 | 383 | 314 |
| 24 | 22.052 | 17.810 | 15.148 | 96.309 | 1700 | 395 | 385 |

Most of the first-to-third difference in A remains after subtracting K
per observation. An improvement confined to K would leave a first-position
median of 108.520 / 112.845 µs even if K cost zero.

**Verified: sensitivity to statistics reads.** Repeating a snapshot never
changed the monitored counters or times. Snapshot collection took substantial
time between UPDATEs. The table gives median read durations and the median
paired A2−A3 grouped by where the extra read occurred, in µs.

| Extra connections | Initial | After 1 / 2 / 3 | Extra read | A2−A3, extra before 2 | A2−A3, extra before 3 |
|---:|---:|---:|---:|---:|---:|
| 0 | 568 | 360 / 181 / 164 | 207 | 10.623 (n=3) | 5.859 (n=4) |
| 24 | 789 | 376 / 188 / 222 | 212 | 2.530 (n=4) | 7.774 (n=3) |

The contrast reverses across phases. At 24 extra connections, turn 3
had A2−A3 of −82.092 µs and turn 2 had a baseline read of 1670 µs.
These small groups give no consistent direction for the extra read.
The snapshots cannot be assumed harmless. Their elapsed times are outside
the monitored calls; subtracting them from A would be incorrect.

**Not verified: why the first call costs more.** PostgreSQL documents
[plan invalidation by DISCARD](https://www.postgresql.org/docs/18/sql-discard.html)
and [PL/pgSQL plan caching](https://www.postgresql.org/docs/18/plpgsql-implementation.html#PLPGSQL-PLAN-CACHING).
This run neither varied invalidation nor measured planning time. Position
also changes which expressions have run, the state of backend caches and
the timing of instrumentation. Every first UPDATE follows transaction
setup; subsequent UPDATEs reuse the same transaction, row and function
invocation. These data establish a consecutive-execution effect only.
They cannot predict savings on an isolated write from changing a plan
or function definition. No such change was tested.

## Independent repeat

**Verified on the same machine.** A [second run](history-capture-repeat-independent.log)
used the same probe with a separate output path and a prebuilt debug `vibe`
via `VIBE_BIN`. Each of the 42 measured UPDATEs called each monitored
function once. The first verification was again the slowest in all 14
rounds. Median verification times in execution order were 143.112, 41.347
and 31.069 µs with no extra connections and 129.463, 37.518 and 28.611 µs
with 24 extra connections. The runs agree on the cost of the first call
relative to later calls. They do not isolate its cause.

## Design

[Replay source](history-capture-repeat.rs) · [Raw observations](history-capture-repeat.log)

One debug `vibe` from `aa8b658efe76252afd3b24416aeba5b090525490`,
one private Postgres, one foreground request at a time. First no extra
connections, then 24 idle transactions holding 16 distinct advisory locks
each. Each phase has two warm-up requests (turns −1 and 0) and seven
measured requests (1–7). No outliers are removed. Total: 42 measured
UPDATEs, 12 warm-up UPDATEs. The phases run in fixed order, so differences
between phases cannot isolate the effect of lock holders.

Each request goes through the fixture Application as Alice. One call to
`probe.measure` updates the same row of a 256-row table three times in a
loop. These are three SQL statements inside one outer INSERT, with no
client exchanges between them. The probe checks the backend and top-level
transaction id, one affected row per statement and the final value after
all requests. Only the disposable probe schema needs fixture access.

**Read from source.** The [executor](../../crates/vibe/src/executor/wire.rs)
gets the transaction key and attaches the identity before the outer statement.
Checked commit and `DISCARD ALL` remain on the normal path after it. The
[capture trigger](../../crates/vibe/src/own_db_schema.sql) verifies each
nonempty UPDATE. There is no change to the program or the installed `vm`
functions. The probe never reads the identity setting or key material.

## Reading the log

`extra` counts additional connections. `start` and `end` show cluster lock
counts at phase boundaries. The remaining times are in µs; comma-separated
triples follow execution order.

- `calls` lists differences in transaction-local call counts for
  `vm.attached` (A), `vm.transaction_key` (K) and `vm.capture` (C).
  Every triple of counts must be `1/1/1`.
- `A` and `K` are differences in inclusive `total_time` from
  [`pg_stat_xact_user_functions`](https://www.postgresql.org/docs/18/monitoring-stats.html)
  with `track_functions=all`, converted from ms. K runs inside A. The last
  three fields are paired differences in A; positive means the earlier
  statement took longer. Reported precision does not imply clock accuracy.
- `update` times the UPDATE including triggers and the row count check,
  using `clock_timestamp()`. It excludes the surrounding reads. `initial_read`
  and `read` time the baseline and three subsequent statistics snapshots.
  These elapsed times include probe overhead and are separate from A.
- `extra_before` identifies the statement preceded by a second statistics
  snapshot (`extra_read`). The probe requires identical monitored counts
  and times on both reads. It alternates the extra read between positions
  2 and 3, reversing the schedule in the second phase. A delay from that
  read would tend to raise A2−A3 when placed before 2 and lower it before 3.
  This checks sensitivity to **one additional read**. All statements are
  instrumented; the cost of enabling tracking or the effect of removing
  all snapshots is unknown.

## Replay

From the repository root on Linux with user systemd and Postgres 18.
The build here used the `libclang` 18.1.1 wheel (`LIBCLANG_PATH` set
to its `clang/native` directory) and
`export BINDGEN_EXTRA_CLANG_ARGS="-isystem $(gcc -print-file-name=include)"`
for the C headers. Use the server version in the log to identify the
private server; the local `pg_config` reported 18.7.
Use a fresh checkout or preserve the tracked log first: the last step
replaces it on success. The [rig](../../blackbox/src/postgres.rs) runs
`initdb` in a temporary directory and removes the cluster on exit.

```bash
set -eu
unset VIBE_BIN
export CARGO_BUILD_JOBS=1 VIBE_TEST_THREADS=1 VIBE_TEST_SCOPE_CAP=6G
test ! -e blackbox/tests/history_capture_repeat.rs
cp docs/research/history-capture-repeat.rs blackbox/tests/history_capture_repeat.rs
trap 'rm -f blackbox/tests/history_capture_repeat.rs' EXIT
nice -n 18 scripts/test-scope.sh cargo build --locked -p vibe --bin vibe --quiet
nice -n 18 scripts/test-capped.sh history_capture_repeat
```
