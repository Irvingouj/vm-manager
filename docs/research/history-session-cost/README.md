> **Follow-up (2026-12-26):** [history-session-reset.md](../history-session-reset.md) keeps `DISCARD ALL` on shared Resource pools and uses the same session cleanup without `DISCARD PLANS` only on own-database runtime pools. In the earlier same-host function-call comparison the first `vm.attached` on a reused backend fell from 95.5/112.5 to 41.2/56.4 µs (0/24 holders); the new end-to-end comparison, including reset and server work, keeps the selective reset only where own-database plans measured a benefit. The measurements below are the earlier study at c85fde1e, still above the 30 µs budget.
>
# Session and plan-cache costs for single-row Change history updates

2026-12-25 · [Review findings: identity and capture](https://github.com/Irvingouj/vm-manager/issues/59)

**Verified on commit `c85fde1e68bdb0d56928f605838cbbb2a2a9c71d` with private
PostgreSQL 18.6 and the real debug `vibe` program.** The experiment has two
arms, each with 12 rounds and 0/24 idle lock-holder connections:

- **A, product path** — real HTTP requests against a disposable own database.
  Each transaction runs three single-row UPDATEs. Same-backend transactions
  and fresh isolated backends are separated.
- **B, admin path** — one harness superuser session calls the actual
  `vm.transaction_key()` and `vm.capture_guard()` with three reset conditions:
  no reset, `DISCARD PLANS` after `COMMIT`, or `DISCARD ALL` after `COMMIT`.

The raw data, controls, schedule and environment are in this directory;
`analyze.py` generates `summary.json` and `summary.csv` from them. No product
code, statement check, identity verification, keys, or existing research files
were changed.

## What the product does

- A pool reuses a connection only after its transaction ended and its session
  state was discarded with `DISCARD ALL`; otherwise the connection is closed
  (`crates/vibe/src/executor/mod.rs`, module documentation and `Held::finish`).
- `Connection::end_transaction` sends `COMMIT` (or `CHECKED_COMMIT` plus
  `ROLLBACK`) and `DISCARD ALL` in one exchange
  (`crates/vibe/src/executor/wire.rs`, `end_transaction`). There is no
  product path that sends only `DISCARD PLANS`.
- Explicit transactions hold one connection across statements and reset only
  when the transaction ends. Statement checks on Application SQL remain
  unchanged; `DISCARD` is never sent through Application SQL.
- PostgreSQL 18 documents `DISCARD PLANS`/`DISCARD ALL` and plan-cache reset
  ([SQL DISCARD](https://www.postgresql.org/docs/18/sql-discard.html)) and
  PL/pgSQL plan caching
  ([PL/pgSQL implementation](https://www.postgresql.org/docs/18/plpgsql-implementation.html#PLPGSQL-PLAN-CACHING)).
  The earlier probe in `history-capture-plans.md` established that the
  Application statement check refuses `DISCARD PLANS` before it reaches
  Postgres.

## Measurement design

### Controls and data

- **Arm A:** For each `extra` in `[0, 24]`, one disposable `vibe` program/own
  DB ran 2 warm-up and 12 measured HTTP requests. Each request was one
  transaction with 3 single-row UPDATEs through the disposable
  `probe.measure` SQL function. The probe verifies on every UPDATE: one
  affected row, unchanged backend PID and `pg_current_xact_id()`, and exactly
  `1/1/1` increments for `attached`, `transaction_key`, and `capture`; all raw
  time increments must be finite and non-negative. Across the measured
  requests, the harness verifies one backend PID and 12 distinct xids, and
  main row 1 ends at `v = 42`.
- **Fresh backends:** For each `extra`, 12 fresh isolated runs each start a
  new `Own` program/pool and new own database, with `runtime_before = 0`
  (no runtime-role session in that new own DB before the request). No
  `pg_terminate_backend` is used, and PID uniqueness is not used as the
  freshness criterion.
- **Arm B:** For each `extra`, one admin connection maintains the same backend
  PID and runs 12 rounds of the six target/mode combinations
  `(transaction_key|capture_guard) × (no_reset|discard_plans|discard_all)`
  in balanced rotation. Each block warms the target in a setup transaction
  (3 calls), commits, applies the selected mode as a separate client statement
  after the `COMMIT` response, and then measures 3 target calls in a new
  transaction with per-call `pg_stat_xact_user_functions` snapshots. The
  separation is guaranteed by the synchronous client sequence
  (`COMMIT` reply followed by the reset statement), not by testing whether an
  xid is assigned: a transaction without an assigned xid can also pass that
  test. Every call must have `calls_delta = 1`, and every time delta must be
  finite and non-negative. The admin path never calls `vm.attached`, never
  selects identity/key/context data, and does not use `vm.identity()` values.
- **0/24 lock holders:** For `extra=24`, 24 extra harness superuser sessions
  each `BEGIN` and hold 16 `pg_advisory_xact_lock` locks (384 advisory locks
  total). At group start and measurement end the probe checks the exact holder
  PID set, each holder's 16 advisory locks, and total advisory locks: zero for
  `extra=0`, 384 for `extra=24`. Cleanup explicitly executes `ROLLBACK` on
  each holder, drops the holders, and uses bounded black-box
  `wait::eventually_every` polling until holder sessions are absent and total
  advisory locks return to zero. All four groups passed with holder sessions
  zero and total advisory locks zero; cleanup waits were 0, 2, 0 and 23 ms.
- **Reproducible verification:** `checks.csv` contains 26 structured checks,
  all passing; `analyze.py` requires every one of the 26 expected
  `(scope, phase, check)` entries exactly once (missing, unexpected or
  duplicate entries fail), recomputes raw row counts, call counts, finite
  non-negative deltas, PID/xid rules, schedule balance (each combo 12 times
  and each position twice per extra), and computes `all_controls_ok` from all
  four problem lists (`product`, `admin`, `schedule`, `check`). There is no
  hard-coded success flag in the probe. The schedule has 144 rows and both raw
  CSVs pass all checks (`product_raw.csv`: 52 rows; `admin_raw.csv`: 432
  rows).

### Earlier exploratory measurements and corrected cleanup

The exploratory run's immediate `after_drop_locks` snapshot
could show remaining locks (for example `222/208`, and independently observed
`80/16`) and its `all_controls_ok=true` was a literal write, not a verified
result. Those snapshots occurred before PostgreSQL finished asynchronously
closing sessions and therefore did not confirm lock release. The official
run above fixes this with explicit `ROLLBACK`, holder removal, and bounded
session/lock polling; only the corrected run's checks are claimed as cleanup
verification.

## Results

Times are medians in microseconds. The last column gives the median of
paired differences. `analyze.py` also reports quartiles and ranges.

### A. Product `vm.attached` inclusive time (each UPDATE calls it once)

| extra | condition | call 1 | call 2 | call 3 | call 1 − call 2 |
|---:|---|---:|---:|---:|---:|
| 0 | fresh_backend (12) | 360.2 | 41.6 | 34.8 | 318.3 |
| 0 | same_backend new transaction (12) | 111.6 | 31.0 | 26.3 | 80.4 |
| 24 | fresh_backend (12) | 361.8 | 41.8 | 35.5 | 320.1 |
| 24 | same_backend new transaction (12) | 115.3 | 31.9 | 26.8 | 82.3 |

- On the same warm backend, the median first `attached` call in a new
  transaction takes 112–115 µs, while calls 2/3 take about 26–32 µs.
  This persists despite the product resetting the same backend with
  `DISCARD ALL` at each transaction end.
- On fresh isolated backends, first-call `attached` is about 360–362 µs,
  roughly 3× the same-backend transactional first call; calls 2/3 return to
  35–42 µs. The fresh runs also start a new program, pool and database,
  so the difference cannot be attributed to backend startup alone.

### B. Admin-session `transaction_key` and `capture_guard`

| extra | target | mode | call 1 | call 2 | call 3 | call 1 − call 2 |
|---:|---|---|---:|---:|---:|---:|
| 0 | transaction_key | no_reset | 11.9 | 10.4 | 10.1 | 1.5 |
| 0 | transaction_key | discard_plans | 70.6 | 10.6 | 10.3 | 60.1 |
| 0 | transaction_key | discard_all | 67.6 | 10.8 | 10.3 | 56.7 |
| 0 | capture_guard | no_reset | 8.1 | 7.5 | 7.4 | 0.6 |
| 0 | capture_guard | discard_plans | 49.1 | 7.9 | 7.6 | 41.1 |
| 0 | capture_guard | discard_all | 49.3 | 8.0 | 7.6 | 41.4 |
| 24 | transaction_key | no_reset | 10.0 | 8.6 | 8.5 | 1.3 |
| 24 | transaction_key | discard_plans | 59.4 | 9.0 | 8.6 | 50.2 |
| 24 | transaction_key | discard_all | 57.9 | 9.3 | 8.8 | 48.2 |
| 24 | capture_guard | no_reset | 6.3 | 5.7 | 5.5 | 0.6 |
| 24 | capture_guard | discard_plans | 39.2 | 6.3 | 5.8 | 33.0 |
| 24 | capture_guard | discard_all | 39.4 | 6.2 | 5.8 | 33.1 |

- On the same admin backend, `DISCARD PLANS` alone reproduces essentially all
  of the first-call penalty of `DISCARD ALL` for both actual non-identity
  functions; `no_reset` across `COMMIT` leaves the first call nearly as fast
  as later calls.
- This is direct mechanism evidence for plan-cache reset in those two
  functions. It is not direct causal proof about `vm.attached`, identity
  verification, or capture triggers, which the admin arm did not call.

## Interpretation boundaries

- **Causality:** Arm A observes the real product path, where `DISCARD ALL` is
  unconditional at transaction end. Arm B isolates `DISCARD PLANS` versus
  `DISCARD ALL` only on non-identity functions. The combined pattern is
  consistent with plan-cache reset adding to a separate one-time fresh-backend
  cold cost, but the two arms do not prove that changing product reset would
  help `vm.attached`/capture or production latency.
- **24 holders:** At group start and measurement end, `extra=0` verifies zero
  holder sessions/advisory locks and `extra=24` verifies 24 holder PIDs with 16
  locks each (384 total). The `extra=24` phase ran after `extra=0`; absolute
  median timings moved in mixed directions with 24 holders (product medians
  were slightly higher, while admin medians were lower), so this fixed order
  and single run do not isolate a lock-holder causal effect. Current read-write
  `transaction_key()` uses the top-level `xid8` rather than scanning `pg_locks`
  (`crates/vibe/src/own_db_schema.sql`), and `before_commit` was not measured.
- **Timing scope:** One host, one private PostgreSQL 18.6 cluster, one debug
  build, `track_functions = 'all'`, per-call statistics snapshots between
  UPDATEs, 12 rounds per condition, medians reported without outlier removal,
  and fixed overall phase order (0 then 24). Results are not production
  latency or extrapolations to concurrent writers/other versions.
- **No identity/key exposure:** Raw CSV fields are timings, call counts,
  backend PID, xid, conditions/modes/order, and lock/check summaries only.
  No credentials, `vm.keys`, `vm.ctx`, identity values or `vm.attached`
  results were selected or logged. No extensions or proxy were used.

## Independent replay

**Verified with the revised probe at `253992c7`.** With 0 and 24 lock
holders respectively, the first `vm.attached` call on a reused backend
had medians of 90.6 and 126.3 µs. The second call took 24.7 and 35.6 µs.
Both first-call medians exceeded the 30 µs target. All 26 controls passed,
including zero remaining holder sessions and advisory locks in each group.
The analyzer rejected three separate copies with a missing cleanup record,
a duplicate replacing that record, or an incorrect call count.

## Replay

From the repository root, pass a new or empty output directory; the script
refuses a non-empty directory and never overwrites existing files, and removes
its temporary `blackbox/tests` copy on exit:

```bash
docs/research/history-session-cost/run.sh /tmp/empty-session-cost-output
```

`VIBE_TEST_PG_BIN` may name cached PostgreSQL 18 binaries as in the other
research scripts. `analyze.py <output-directory>` independently verifies the
raw/control files and writes `summary.json` and `summary.csv`; it refuses to
overwrite existing summaries. Those two summary files are generated and not
tracked. The committed measurements came from the probe at `0fc0bde2`.
It also queried `pg_current_xact_id_if_assigned()` after each setup commit.
The replay omits that redundant query. The two `admin_blocks` rows in
`checks.csv` use the revised label `separate_after_commit` for the same
72 blocks per group, including the no-reset controls.
