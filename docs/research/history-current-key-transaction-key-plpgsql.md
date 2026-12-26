# PL/pgSQL transaction-key branch on warm read-write identity verification

2026-12-26 · #59 (measurement only; no product edits)

## Hypothesis and PostgreSQL 18 source check

The previous cold-plan analysis did not explain a warm-path win. This test
checks a distinct execution hypothesis: the installed `vm.transaction_key()`
is a SQL-language function whose single `CASE` contains the read-only
`pg_locks` subquery and the read-write xid expression; every call runs through
the SQL function/SPI executor. A PL/pgSQL function with separate `IF`
branches can evaluate the read-write `RETURN` through PL/pgSQL's simple
expression fast path without executing a `SELECT`.

**Read from PostgreSQL 18 source** (`src/pl/plpgsql/src/pl_exec.c`:
`exec_stmt_return`, `exec_eval_simple_expr`, `exec_is_simple_query`):
- A simple expression is evaluated directly with `ExecEvalExpr` instead of
  SPI. `exec_is_simple_query` accepts a single `SELECT` target with no
  `FROM`/`rtable`, no sublinks, aggregates, window functions, quals, etc.
- A `RETURN` expression containing the `pg_locks` subquery is not simple and
  still goes through SPI, so only the read-write branch can gain the fast
  path. The read-only branch retains the same query and result.
- PL/pgSQL marks mutable simple expressions and pushes a snapshot when the
  enclosing function is volatile; that residual cost is included in the
  measured PL/pgSQL result.
- Source: [PostgreSQL 18 `pl_exec.c`](https://github.com/postgres/postgres/blob/REL_18_6/src/pl/plpgsql/src/pl_exec.c).

Source inspection made the hypothesis plausible enough for the bounded
comparison requested below.

## Experimental arms and controls

One temporary patch against the existing
[history-current-key-pair-probe.rs](history-current-key-pair-probe.rs)
produced the probe; no second harness copy is committed. Apply
[history-current-key-transaction-key-plpgsql.patch](history-current-key-transaction-key-plpgsql.patch);
baseline probe SHA-256
`c79147d0e703bb379858fbb670bcb7cdc3fcb0bd7c1035388d7cff0ecb41985a`,
reconstructed probe SHA-256
`95764c61a6e056273fc7853bdada3604588762a5e14bd2b7f817bbdab6b661c9`.

- **BASE**: installed SQL-language `vm.transaction_key()`.
- **PLPGSQL**: in the disposable own database only, `CREATE OR REPLACE FUNCTION
  vm.transaction_key()` as `LANGUAGE plpgsql VOLATILE PARALLEL UNSAFE SET
  search_path = pg_catalog, pg_temp` with separate read-only and read-write
  `RETURN` expressions. Same owner, grants, result type, arguments, attributes
  and exact key strings; no changes to tags, validation, privileges, replay,
  cleanup or cryptographic code. `vm.attached()` definition was checked
  unchanged.
- Schedule: 8 fresh-process disposable-database blocks per holder condition in
  order `BASE PLPGSQL PLPGSQL BASE PLPGSQL BASE BASE PLPGSQL` (positions 1–8);
  primary **24 holders**, then **0 holders** control. One capped low-priority
  single-threaded scope at a time (`VIBE_TEST_SCOPE_CAP=4G`,
  `CARGO_BUILD_JOBS=1`, `VIBE_TEST_THREADS=1`, `nice -n 19`). Same debug
  `vibe` binary (`8a2f3b92d2fae6779a183af601e1c4718dc88bd8a8e6ea6a95fbe99c40083b8f`),
  two warm-up and eight measured transactions per block, each with three
  changed single-row captured `UPDATE`s; `track_functions=all`.
- Controls, all **544/544 passing**: metadata language/result/volatility/
  parallel/search_path/owner/ACL/definer and privileges; `vm.attached()`
  unchanged; mixed read-write/read-only on one backend with exact key equality
  against inline expressions, RW xid assignment and RO no-xid; program RO then
  RW `vm.identity()` attribution; savepoint key stability, identity after
  rollback and captured write rollback; retired RW/RO identity acceptance,
  old-key refusals, rotation record, prune cleanup and post-prune identity;
  holder setup/end/cleanup; 30 exact history rows per block with value
  `1..30`, `old+1=new`, and alice/board/user/request attribution. All 384 raw
  rows have `attached=1`, `transaction_key=1`, `capture=1`,
  `capture_pair=1`, `capture_guard=2`.

Raw (384 rows): [history-current-key-transaction-key-plpgsql-raw.csv](history-current-key-transaction-key-plpgsql-raw.csv).
Controls (544 checks): [history-current-key-transaction-key-plpgsql-controls.csv](history-current-key-transaction-key-plpgsql-controls.csv).
Load: [history-current-key-transaction-key-plpgsql-load.csv](history-current-key-transaction-key-plpgsql-load.csv).
Host one-minute load average was **3.28–4.26** during the blocks; block wall
time 3.09–4.04 s. Results are under concurrent host load and function
instrumentation, so absolute timings are descriptive and paired differences
carry the evidence.

## Results

Medians in microseconds over 32 measured transactions per arm and condition
(4 blocks × 8 transactions × 3 turns), with `[Q1, Q3]`. `A` is `vm.attached`
inclusive, `K` is nested `vm.transaction_key` (not additive), first/second/third
verification per transaction.

### 24 holders (primary)

| Arm | Turn | A `vm.attached` | K `transaction_key` | UPDATE statement |
|---|---:|---|---:|---:|
| BASE | 1 | 47.08 [41.94, 55.42] | 14.40 [12.71, 17.76] | 433.5 |
| BASE | 2 | 24.74 [22.06, 29.47] | 12.26 [10.99, 14.12] | 273.0 |
| BASE | 3 | 23.37 [20.32, 26.18] | 11.78 [10.31, 12.79] | 249.0 |
| PLPGSQL | 1 | 42.40 [35.76, 44.61] | **3.99** [3.30, 4.49] | 485.5 |
| PLPGSQL | 2 | 17.58 [14.82, 19.10] | **2.93** [2.60, 3.19] | 283.5 |
| PLPGSQL | 3 | 15.22 [13.56, 16.45] | **2.57** [2.42, 2.69] | 256.0 |

- Arm-level PLPGSQL − BASE medians: `A` **−4.69 / −7.16 / −8.15 µs**;
  `K` **−10.41 / −9.33 / −9.21 µs**; UPDATE statement +52.0 / +10.5 / +7.0 µs.
- First-to-second per-transaction gap: BASE A +22.04, K +2.53; PLPGSQL A
  +23.27, K +0.91.
- Paired adjacent block-median differences (PLPGSQL − BASE, turn 1):
  `K` **−8.36, −13.42, −12.44, −10.20 µs** (all four negative); `A` +3.03,
  −12.12, −12.28, −5.94 µs.

### 0 holders (control)

| Arm | Turn | A `vm.attached` | K `transaction_key` | UPDATE statement |
|---|---:|---|---:|---:|
| BASE | 1 | 50.42 [43.42, 55.19] | 14.57 [12.94, 16.31] | 458.5 |
| BASE | 2 | 24.49 [21.88, 28.95] | 11.61 [10.85, 13.49] | 261.5 |
| BASE | 3 | 22.64 [20.45, 25.74] | 11.55 [10.50, 12.44] | 235.0 |
| PLPGSQL | 1 | 40.40 [38.40, 43.76] | **3.95** [3.62, 4.40] | 469.5 |
| PLPGSQL | 2 | 17.79 [16.28, 19.20] | **2.97** [2.85, 3.17] | 290.0 |
| PLPGSQL | 3 | 15.57 [14.91, 16.70] | **2.61** [2.49, 2.79] | 261.5 |

- Arm-level PLPGSQL − BASE medians: `A` **−10.02 / −6.70 / −7.07 µs**;
  `K` **−10.62 / −8.64 / −8.94 µs**; UPDATE statement +11.0 / +28.5 / +26.5 µs.
- Paired adjacent block-median differences (PLPGSQL − BASE, turn 1):
  `K` **−11.56, −11.89, −9.22, −9.42 µs** (all four negative); `A` −8.60,
  −11.17, −9.12, −4.47 µs.

## Interpretation and ceiling

- **Supported warm-path improvement in nested `transaction_key`.** All eight
  paired block-median differences in `K` were negative: about **−9 to
  −12 µs**, lowering `K` from ~14.4/12.3/11.8 to ~4.0/2.9/2.6 µs at 24
  holders (roughly 70–78% lower). This is consistent with PL/pgSQL's simple
  expression fast path bypassing SQL/SPI execution on the read-write
  expression. The read-only branch, retained as a subquery, still executes
  through SQL/SPI and passed exact result/identity/retired controls.
- **`vm.attached` inclusive time fell too, but less and with spread.** At 24
  holders medians fell ~4.7–8.2 µs across turns and at 0 holders ~6.7–10.0
  µs; the key component is nested inside `A`, not additive. First-call
  `vm.attached` remains ~40–42 µs at 0/24 holders under this instrumented,
  loaded run—still above 30 µs—while responses 2 and 3 are ~15–18 µs.
- **Full changed-row UPDATE timing did not improve consistently.** Despite
  the lower nested key/attached times, `call_us` medians were slightly higher
  in this loaded run with mixed paired signs at 24 holders and positive at 0
  holders. The ~9–12 µs key saving is within host/load and capture/outbox
  variance for the full statement; no statement-level improvement claim is
  made. The ceiling attributable to this function change is about the measured
  `transaction_key` share (~9–12 µs per verification under instrumentation),
  not the ~400 µs captured-statement cost.
- No 30 µs acceptance claim; no product edit made. This was the one bounded
  comparison; no cold-only experiment was run.

## Upgrade and zero-holder statement check (read-only)

No product change or new benchmark was made for this assessment.

- **Upgrade form: keep unpublished form 10 vs add form 11.** The function body
  change requires updating `FORM_FINGERPRINT` and the form/fingerprint tests,
  but form 10 is unpublished: no released own database has it, so there is no
  deployed upgrade path to preserve. Keeping form 10 avoids adding a new form
  number and reinstall/write path. Its caveat is that an existing unpublished
  form-10 database is already considered current; changing the fingerprint
  does not force a runtime reinstall, so such a database needs a fresh
  database or explicit reinstall. Form 11 would force the reinstall path for
  existing form-10 databases, but adds form/write-path surface and tests for
  no published users; choose it only if automatic refresh of already-created
  form-10 databases is required.
- **Checking the apparent zero-holder full-UPDATE slowdown.** In this run the
  0-holder UPDATE statement medians were higher for PLPGSQL despite lower
  attached/key times, but the host load was 3.28–4.26 and every timed call had
  `track_functions=all`, so this is not established as a regression. A
  bounded verification should pair BASE and PLPGSQL in fresh disposable
  databases with `track_functions=none` (0 holders primary), balanced
  ABBA/BAAB blocks, and the same server-side `clock_timestamp()` wrapper
  around one changed single-row captured UPDATE, measuring paired block
  differences; call counts should be calibrated separately with
  `track_functions=all` in non-timed rolled-back transactions, while row,
  history/attribution, backend/xid and neutral/no-op controls stay in the
  timed probe. Compare paired medians and record host load; only a consistent
  paired slowdown with tracking off would support a real statement-level
  regression.

## Reproducibility

```sh
sha256sum docs/research/history-current-key-pair-probe.rs
# c79147d0e703bb379858fbb670bcb7cdc3fcb0bd7c1035388d7cff0ecb41985a
tmpdir=$(mktemp -d)
trap 'rm -rf "$tmpdir"' EXIT
out="$tmpdir/history-current-key-transaction-key-plpgsql-probe.rs"
patch --batch --fuzz=0 \
  -o "$out" \
  docs/research/history-current-key-pair-probe.rs \
  < docs/research/history-current-key-transaction-key-plpgsql.patch
printf '%s  %s\n' \
  95764c61a6e056273fc7853bdada3604588762a5e14bd2b7f817bbdab6b661c9 \
  "$out" | sha256sum -c -
cp -n "$out" blackbox/tests/history_current_key_transaction_key_plpgsql_probe.rs
cmp "$out" blackbox/tests/history_current_key_transaction_key_plpgsql_probe.rs
```

Build/run the temporary test with `CARGO_BUILD_JOBS=1 VIBE_TEST_THREADS=1
VIBE_TEST_SCOPE_CAP=4G nice -n 19 scripts/test-capped.sh
history_current_key_transaction_key_plpgsql_probe` for each block, using
`VIBE_BIN=<debug vibe binary>`, `PAIR_ARM=BASE|PLPGSQL`,
`PAIR_HOLDERS=24|0`, `PAIR_POSITION=1..8`, `PAIR_RAW_OUT=<new file>`,
`PAIR_CONTROLS_OUT=<new file>` in the schedule above. Record `/proc/loadavg`
and elapsed milliseconds before/after each block; combine per-block raw and
control files, then remove the temporary test copy.
