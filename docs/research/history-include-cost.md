# Change history: cost of identifying primary key columns in form 6

Keep the `INCLUDE` correction. On two wide tables, a separate execution of
the key lookup took about 3–4 µs longer at the pooled median. The two
comparisons of the full statement trigger went in opposite directions.
**This run did not establish an overall regression.** Identity verification
still exceeded the [Milestone 1](https://github.com/Irvingouj/vm-manager/issues/22)
budget of about 30 µs per changed row.

Follow-up to [Identity and Change history capture](history-capture-cost.md)
and [three consecutive single-row UPDATEs](history-capture-repeat.md) for
[Review findings: identity and capture](https://github.com/Irvingouj/vm-manager/issues/59).
The [decision record](../adr/0017-the-change-history-is-kept-out-of-a-contributors-reach.md)
explains the key correction and the limits of historical evidence.

## Read from source: what changed

Both revisions use form 6. A is [2d13e262](https://github.com/Irvingouj/vm-manager/commit/2d13e262bdca0a42794247f2cd190414f8803e0d);
B is [542a9861](https://github.com/Irvingouj/vm-manager/commit/542a9861055deed67c5ca93778ef1f141ddd3f13).
In [`vm.capture`](../../crates/vibe/src/own_db_schema.sql), A joins
`pg_attribute` using `a.attnum = ANY (i.indkey)`. B checks
`array_position(i.indkey::int2[], a.attnum) < i.indnkeyatts`. Both order the
result by index position. Postgres lists key columns first in
[`pg_index.indkey`](https://www.postgresql.org/docs/18/catalog-pg-index.html);
[`array_position`](https://www.postgresql.org/docs/18/functions-array.html)
returns the subscript, starting at zero for this vector. The remaining
columns carry payload. This experiment asks what the correction costs on
ordinary tables **without** `INCLUDE`, where both versions produce the same keys.

## Verified on Postgres 18.6

[Measured samples](history-include-cost.csv) · [Fixture](history-include-cost.rs) ·
[Calculation](history-include-cost.py)

Times in µs, median [P25, P75]. Each observation is a request's batch mean.
Each revision contributes 30 observations per table, 15 from each of its two
blocks. The last columns compare adjacent block medians in the same direction
(B minus A), reversing the running order. Differences use unrounded medians.

| Measurement | Table | A | B | B−A | B1−A1 | B2−A2 |
|---|---|---:|---:|---:|---:|---:|
| Separate lookup | Narrow | 24.88 [24.42, 25.73] | 25.12 [20.83, 26.51] | +0.23 | +0.17 | +0.37 |
| Separate lookup | Wide | 38.38 [37.83, 39.22] | 42.48 [38.09, 45.15] | +4.10 | +2.03 | +4.57 |
| Separate lookup | Composite | 38.95 [36.66, 40.39] | 41.87 [39.47, 43.77] | +2.92 | +1.70 | +4.70 |
| `vm.capture` | Narrow | 379.81 [370.59, 397.71] | 382.81 [343.70, 398.93] | +3.00 | −2.86 | +4.07 |
| `vm.capture` | Wide | 1731.33 [1709.70, 1774.33] | 1790.71 [1514.29, 1848.81] | +59.38 | −146.62 | +76.22 |
| `vm.capture` | Composite | 1758.34 [1595.69, 1807.03] | 1786.48 [1518.67, 1870.64] | +28.14 | −32.52 | +39.98 |
| UPDATE | Narrow | 532.80 [517.05, 562.85] | 537.20 [479.70, 558.70] | +4.40 | −2.20 | +6.20 |
| UPDATE | Wide | 2081.20 [2049.95, 2138.55] | 2153.50 [1817.40, 2240.20] | +72.30 | −181.60 | +78.60 |
| UPDATE | Composite | 2116.40 [1920.75, 2173.30] | 2147.60 [1823.10, 2231.20] | +31.20 | −33.00 | +43.60 |

The separate lookup increased by 10.7% on Wide and 7.5% on Composite.
The corresponding pooled `vm.capture` differences were +3.4% and +1.6%.
The UPDATE comparisons reversed direction on all three tables, as did
`vm.capture`. Identity verification (`vm.attached`) ran once per UPDATE.
Its pooled medians for Narrow, Wide and Composite were 44.48, 47.20 and
47.16 µs on A and 46.31, 49.94 and 47.95 µs on B. The budget applies to
this verification. A mean across five statements hides the first-call
effect measured in the [earlier experiment](history-capture-repeat.md).

## Design and limits

**Verified.** A1, B1, B2, A2 ran serially. Each block used a new private
cluster and the corresponding program to create the Application's own
database. The fixture checked the form and the installed trigger's lookup
text. Four distinct cluster identifiers were checked before discarding
environment details. Each table started with 256 rows of integers:

- Narrow: `id, v`, primary key `id`.
- Wide: 128 columns, primary key `id`.
- Composite: 128 columns, primary key `(c127, id)`, with each `id` occurring twice.

Table order rotated each turn. Each block warmed each table with four
requests and measured the next 15. One foreground request at a time ran
through the fixture Application as Alice. Each updated `v` on the same row
five times in one transaction. All 285 changes per block, including warm-up,
were checked for expected values and keys. The 180 measured requests cover
900 UPDATEs. No outliers were removed. The summary uses Python's
[inclusive quartiles](https://docs.python.org/3/library/statistics.html#statistics.quantiles)
and pools observations before calculating each revision's median.

**Read from source.** The [rig](../../blackbox/tests/history_update_pairs.rs)
enables `track_functions=all` in the disposable database. The probe uses the
runtime role and the normal verification path. No extra grants, extensions
or plan resets are required. CSV times are in µs:

- `capture`, `pair` and `attached` are differences in inclusive `total_time`
  from [`pg_stat_xact_user_functions`](https://www.postgresql.org/docs/18/monitoring-stats.html),
  divided by five. Each function had five calls per request. `attached`
  runs inside `capture`; the row trigger `capture_pair` is separate.
- `update` times the loop including triggers and row count checks with
  [`clock_timestamp()`](https://www.postgresql.org/docs/18/functions-datetime.html),
  divided by five. Statistics snapshots surround the timer.
- `lookup_proxy` times 30 executions of that revision's entire key SELECT
  after the UPDATE timer, divided by 30. Its invoker context and
  [cached plan](https://www.postgresql.org/docs/18/plpgsql-implementation.html#PLPGSQL-PLAN-CACHING)
  may differ from the trigger's.
- `request` covers the entire fixture call, including all five UPDATEs,
  statistics reads and 30 lookups. It measures a different workload from
  an ordinary single-write request.

**Not verified.** No timer isolates the predicate inside the trigger.
The separate lookup cannot explain the full trigger or end-to-end delta.
Two blocks per revision leave scheduling, cache state and instrumentation
effects unresolved. This comparison does not measure writes with included
columns, bulk statements, history reads, migration rewrites, concurrent
workloads or production latency.

## Reproduce

From the repository root, Python 3.10+ can summarize the recorded samples
without building or opening a database:

```bash
python3 docs/research/history-include-cost.py
```

For a new run, use Linux with user systemd, both Git objects, the pinned
Rust toolchain, cached Cargo and runtime dependencies, libclang as in the
[build instructions](../../README.md), and Postgres 18 available to the
[private rig](../../blackbox/src/postgres.rs). The [runner](history-include-cost.sh)
exports the pinned sources into temporary directories, builds unoptimized
development binaries offline with debug information and incremental builds
disabled, and uses B's common black-box harness. It uses one build job,
one test thread, nice 18 and the [6 GiB scope](../../scripts/test-scope.sh).
The original build used libclang 18.1.1 and GCC's system headers.

```bash
set -eu
export BINDGEN_EXTRA_CLANG_ARGS="-isystem $(gcc -print-file-name=include)"
samples=$(mktemp)
bash docs/research/history-include-cost.sh > "$samples"
python3 docs/research/history-include-cost.py "$samples"
```
