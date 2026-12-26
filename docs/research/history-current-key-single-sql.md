# Single-SQL current-key lookup experiment: interleaved A/B blocks

2026-12-26 · #22 / #59 (measurement only; no product or schema changes)

## Question and arms

Can folding the current-key `vm.keys` row fetch and its tag equality into one
SQL statement reduce #22's current-key, single-row **read-write captured
UPDATE** identity-verification cost? The criterion remains:

> “Verifying identity in the Change history costs about 30 microseconds per
> changed row; bulk writes need it done once per statement.”

- **BASE**: installed production `vm.attached()`.
- **SQL**: in the disposable own database only, `CREATE OR REPLACE FUNCTION
  vm.attached()` with the current branch changed from `SELECT k.k1, k.k2 INTO
  ...; IF ... THEN` to one `SELECT EXISTS (SELECT 1 FROM vm.keys k WHERE ...
  AND <same tag expression> = ...) INTO v_matches;`. The tag formula, roles,
  grants, `SECURITY DEFINER`, `SET search_path = pg_catalog, pg_temp`,
  volatility/parallel attributes, authorization, `VM001` exceptions, retired
  branches, lifetime and `vm.key_history` cleanup are unchanged. No
  production source or schema file was edited; both arms ran the same debug
  binary (`8a2f3b92d2fae6779a183af601e1c4718dc88bd8a8e6ea6a95fbe99c40083b8f`).
- Probe patch:
  [history-current-key-single-sql-probe.patch](history-current-key-single-sql-probe.patch)
  applied to the unchanged
  [history-current-key-pair-probe.rs](history-current-key-pair-probe.rs)
  reconstructs the measured probe byte-for-byte (SHA-256
  `fbe258edb9b10d5fd165940f51e9eade184235bd324bea0d2cf3f83dcde1a3a0`;
  baseline probe SHA-256
  `c79147d0e703bb379858fbb670bcb7cdc3fcb0bd7c1035388d7cff0ecb41985a`).
  Only the patch is tracked, not a second copy of the shared harness.

## Method

- **Schedule**: 8 sequential fresh blocks per holder condition in balanced
  order `BASE SQL SQL BASE SQL BASE BASE SQL`; primary **24 holders**, then
  **0 holders** control. Every block used a new process, private disposable
  PostgreSQL 18.6 and freshly created own database, one capped low-priority
  scope at a time (`VIBE_TEST_SCOPE_CAP=4G`, `CARGO_BUILD_JOBS=1`,
  `VIBE_TEST_THREADS=1`, `nice -n 19`), single active client.
- **Holders**: 24 idle superuser sessions × 16 transaction advisory locks
  (384 total), verified at setup and measurement end and rolled back/verified
  gone.
- **Capture**: two unrecorded warm-up transactions, then eight measured
  transactions on one reused runtime backend; each transaction executes three
  single-row captured `UPDATE public.pair_items SET value = value + 1 WHERE id
  = 1` statements, so each row changes one value by one. `track_functions=all`.
- **Raw measurement**: `vm.attached` and nested `vm.transaction_key` inclusive
  times/call counts from `pg_stat_xact_user_functions`, UPDATE statement timer
  (`call_us`), snapshot repeat and backend/xid checks. First, second and third
  calls in each transaction are separated.
- **History/attribution**: per block, shipped all 30 history rows (2 warm-up +
  8 measured transactions × 3 updates) and checked table `pair_items`,
  `kind=update`, key `{"id":1}`, `changed=["value"]`, `old+1=new`, values
  `1..30`, `user_id=alice`, `actor=user`, `application=board`, non-empty
  `request`, and final value `30`.
- **Host load**: `/proc/loadavg` one-minute load average was **2.00–2.30**
  across the before/after block samples; block wall times were **3.06–3.89 s**.
  Other host load was active. Results are descriptive under that load, not a
  quiet-machine latency claim.

Raw: [history-current-key-single-sql-raw.csv](history-current-key-single-sql-raw.csv)
(384 call rows). Controls:
[history-current-key-single-sql-controls.csv](history-current-key-single-sql-controls.csv)
(544 checks, all `pass=true`, 34 per block). Load:
[history-current-key-single-sql-load.csv](history-current-key-single-sql-load.csv).

## Results

Medians in microseconds over 32 measured transactions (4 blocks × 8) per arm
and condition; brackets show `[Q1, Q3]`.

### 24 holders (primary)

| Arm | Turn | `vm.attached` | nested `transaction_key` | UPDATE statement |
|---|---:|---|---:|---:|
| BASE | 1 | **46.13** [35.72, 50.36] | 14.00 | 433.0 |
| BASE | 2 | 26.18 [20.56, 27.02] | 12.62 | 286.0 |
| BASE | 3 | 24.24 [19.48, 25.13] | 11.58 | 262.5 |
| SQL | 1 | **53.21** [42.96, 58.08] | 15.53 | 477.0 |
| SQL | 2 | 30.46 [27.50, 31.46] | 13.02 | 293.5 |
| SQL | 3 | 27.53 [25.76, 27.80] | 11.87 | 270.0 |

- Arm-level SQL − BASE medians: `vm.attached` **+7.08 / +4.28 / +3.30 µs**
  for turns 1/2/3; nested `transaction_key` +1.53 / +0.40 / +0.29 µs; UPDATE
  statement +44.0 / +7.5 / +7.5 µs.
- Per-transaction first-to-second gap: BASE **+19.24 µs** (`vm.attached`),
  SQL **+22.89 µs**; nested key gap only +1.85 / +2.29 µs.
- Adjacent paired block-median differences (SQL − BASE, turn 1): **+6.57,
  +17.48, +10.79, −11.33 µs**; median **+8.68 µs**. Three of four pairs favor
  BASE; the last reverses. Block medians show drift: BASE positions 1–4
  median 50.10 µs versus positions 5–8 41.20 µs; SQL 58.11 versus 41.25 µs.

### 0 holders (control)

| Arm | Turn | `vm.attached` | nested `transaction_key` | UPDATE statement |
|---|---:|---|---:|---:|
| BASE | 1 | **44.47** [40.74, 46.86] | 14.01 | 419.0 |
| BASE | 2 | 26.54 [24.18, 26.84] | 12.77 | 284.5 |
| BASE | 3 | 24.29 [22.51, 24.87] | 11.81 | 264.0 |
| SQL | 1 | **44.46** [37.49, 46.96] | 13.57 | 418.0 |
| SQL | 2 | 28.33 [23.50, 30.15] | 12.18 | 280.0 |
| SQL | 3 | 26.88 [21.90, 27.46] | 11.39 | 262.5 |

- Arm-level SQL − BASE medians: `vm.attached` **−0.01 / +1.78 / +2.60 µs**;
  nested key −0.44 / −0.59 / −0.43 µs; UPDATE statement −1.0 / −4.5 / −1.5 µs.
- Per-transaction first-to-second gap: BASE +18.02 µs, SQL +16.20 µs.
- Adjacent paired block-median differences (SQL − BASE, turn 1): **+10.26,
  −8.49, −11.84, +2.90 µs**; median **−2.80 µs** (mixed sign).

## Controls verified

All **544/544** checks passed. Each block verified function metadata before
and after installation: exact current tag formula (BASE formula once; SQL arm
uses the identical formula with `k.k1`/`k.k2`, history formula twice), exactly
one `vm.transaction_key()` call, six SHA-256 calls, empty arguments/`jsonb`
result, `plpgsql` `VOLATILE SECURITY DEFINER PARALLEL UNSAFE`, owner equal to
the platform role, ACL unchanged, `search_path=pg_catalog, pg_temp`, PUBLIC
execute false; runtime/owner/platform `vm.attached()` execute
false/false/true; `vm.identity()` execute true for runtime/owner; schema usage
and table privileges unchanged. Direct `vm.attached()` calls by runtime and
owner were refused `42501`. Missing, short and forged contexts refused
`VM001: no verifiable identity is attached to this transaction`; current
read-write verification succeeded as runtime (with hostile session
`search_path=pg_catalog`) and owner; current read-only succeeded. Direct
retired controls opened pre-rotation read-write and read-only transactions,
rotated to generation 2 with the reader key recorded, then both old
transactions verified through their retired branches while new read-write and
read-only transactions using the old key were refused with `VM001` and new
transactions with the current key succeeded; after both old transactions
ended, `vm.prune_key_history()` removed 1 row leaving 0 and generation 2
still verified. Every measured block had exact counts `attached=1`,
`transaction_key=1`, `capture=1`, `capture_pair=1`, `capture_guard=2` per
UPDATE, one backend PID across all 10 transactions, 8 distinct measured xids,
30 exact history rows and holder setup/end/cleanup healthy.

## Interpretation

- **No consistent improvement from the single-SQL lookup.** At the primary
  24-holder condition SQL is slower in arm medians (+7.08 µs first call) and
  in three of four balanced pairs; at 0 holders the first-call difference is
  essentially zero with mixed pair signs, while subsequent SQL calls trend
  higher. The host load and visible order drift limit precision, but there is
  no directionally consistent win to support changing production.
- **First call remains above 30 µs in both arms**: 46–53 µs at 24 holders and
  ~44 µs at 0 holders; turns 2/3 are 24–30 µs. No 30 µs acceptance claim is
  made. UPDATE statement medians (~263–293 µs warm) remain dominated by
  capture/statement work, separate from identity verification.
- No cryptographic algorithm or production/schema code was changed. This
  single-SQL variant is not proposed for integration.
- **No benchmark was run for the instrumentation assessment or the proposal
  below; both are read-only analysis.**

## Instrumentation and first-statement measurement (proposal only)

No new measurement was run for this section.

### How much may `track_functions=all` affect absolute timings?

- **Verified in this run's raw data.** Every timed block enabled
  `track_functions=all`. The per-turn `pg_stat_xact_user_functions` snapshot
  reads were outside the statement timer (`call_us`) and the attached timer
  (`A`), but over all 384 rows took median **301 µs** (first baseline read)
  and **165 µs** (repeat), ranges 189–547 / 125–384 µs. Those reads are much
  larger than the 24–53 µs verification timings they sit between; they are
  not subtracted from `A` or `call_us`, and can perturb backend caches and
  scheduling.
- **Read from PostgreSQL 18 documentation**
  ([Run-time Statistics](https://www.postgresql.org/docs/18/runtime-config-statistics.html),
  [Statistics Monitoring](https://www.postgresql.org/docs/18/monitoring-stats.html)).
  Statistics collection adds
  overhead; `track_functions=all` tracks user-defined SQL and C functions as
  well as procedural-language functions, and records per-call counts and
  inclusive/self times. Thus `A` and the UPDATE timer include instrumentation
  around tracked calls made during the statement — `vm.attached`, nested SQL
  `vm.transaction_key`, and capture's `vm.capture`, `capture_pair`,
  `capture_guard` — not only validation work. `track_functions=pl` would omit
  the SQL `vm.transaction_key`; `all` includes it.
- **Not measured; magnitude is unknown.** No paired `off` versus `all` run
  exists in this research, so absolute inflation cannot be subtracted from
  these figures. Tracking overhead is expected to be non-negative relative to
  `off`, so 46–53 µs first and 24–30 µs later are instrumented values, not
  proven production/default-off latencies. The tracked call counts per UPDATE
  are identical across turns and arms (`attached=1`, `transaction_key=1`,
  `capture=1`, `capture_pair=1`, `capture_guard>=1`), so a fixed per-call
  instrumentation cost cannot explain the ~19–23 µs first-to-second gap or
  the SQL−BASE differences; first-call tracking setup was not isolated. The
  existing numbers neither establish nor refute a 30 µs production target.

### Proposed low-overhead paired design (not run)

Goal: measure validation with `track_functions=off` in timed samples and
decompose cost into (1) generic first-application-statement overhead,
(2) first validation-call plan/cache cost, and (3) warm validation cost.

- **Timed regime.** Set `track_functions=off` for the disposable database and
  runtime role; do not read `pg_stat_xact_user_functions` in timed blocks. Use
  a tiny server-side `clock_timestamp()` wrapper around only the target
  statement (same wrapper for every arm, plus an identical wrapper around a
  no-op statement to subtract wrapper overhead). Keep the product host
  prelude (the normal begin/transaction-key/label attachment) identical in
  every arm and run through the real runtime path/roles; time the first
  application statement, not connection or HTTP setup. Separately, run
  non-timed calibration blocks with `track_functions=all` to recheck exact
  call counts, and retain changed-row/attribution/history/PID/xid controls in
  timed blocks.
- **Matched transaction arms** (paired on the same reused backend, balanced
  order):
  - **F**: after the normal transaction setup and attached identity, the timed
    target is the transaction's first application statement.
  - **P1**: same setup, one untimed neutral application statement that calls
    nothing in `vm` (for example `SELECT 1`), then the timed target as the
    next statement. The neutral statement absorbs generic
    first-application-statement overhead, while the target is still its first
    validation call in that transaction.
  - **P2**: same setup, neutral statement, one untimed target call, then the
    timed target as the second validation call (warm validation).
- **Target and decomposition.** Use `SELECT * FROM vm.identity()` (one
  `vm.attached` plus nested `vm.transaction_key`, no capture) for the primary
  validation-only decomposition: `F − P1` estimates first-statement overhead;
  `P1 − P2` estimates the first-validation cold-plan/cache component; `P2`
  estimates warm validation. For the production captured path, repeat the
  same F/P1/P2 schedule with one single-row captured `UPDATE`, plus a matched
  plain-table UPDATE control in the same schedule, to separate capture/outbound
  work from validation. Run 24 holders primary and 0 control on disposable
  databases/private PostgreSQL, recording load and spread; this proposal does
  not claim a run or a result.

## Reproducibility

Reconstruct the measured single-SQL probe from the unchanged pair probe,
check its hash, and copy it temporarily to
`blackbox/tests/history_current_key_single_sql_probe.rs`:

```sh
sha256sum docs/research/history-current-key-pair-probe.rs
# c79147d0e703bb379858fbb670bcb7cdc3fcb0bd7c1035388d7cff0ecb41985a
rm -f /tmp/history-current-key-single-sql-probe.rs
patch --batch --fuzz=0 \
  -o /tmp/history-current-key-single-sql-probe.rs \
  docs/research/history-current-key-pair-probe.rs \
  < docs/research/history-current-key-single-sql-probe.patch
printf '%s  %s\n' \
  fbe258edb9b10d5fd165940f51e9eade184235bd324bea0d2cf3f83dcde1a3a0 \
  /tmp/history-current-key-single-sql-probe.rs | sha256sum -c -
cp /tmp/history-current-key-single-sql-probe.rs \
  blackbox/tests/history_current_key_single_sql_probe.rs
```

For each holder count `24`, `0` and each position in `BASE SQL SQL BASE SQL BASE
BASE SQL`, run the one-test binary under the capped scope with
`VIBE_BIN=<debug vibe binary>`, `PAIR_ARM=BASE|SQL`, `PAIR_HOLDERS=24|0`,
`PAIR_POSITION=1..8`, `PAIR_RAW_OUT=<new file>`,
`PAIR_CONTROLS_OUT=<new file>`, `CARGO_BUILD_JOBS=1`,
`VIBE_TEST_THREADS=1`, `VIBE_TEST_SCOPE_CAP=4G`, `nice -n 19`. Record
`/proc/loadavg` and elapsed milliseconds before/after each block; combine
per-block raw/control files into the CSVs above, then remove the temporary
`blackbox/tests` copy.
