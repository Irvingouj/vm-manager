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
- Probe: [history-current-key-single-sql-probe.rs](history-current-key-single-sql-probe.rs).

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
- No cryptographic algorithm or production/schema code was changed. Stop here;
  do not pursue this single-SQL variant.

## Reproducibility

Copy [history-current-key-single-sql-probe.rs](history-current-key-single-sql-probe.rs)
to `blackbox/tests/history_current_key_single_sql_probe.rs` temporarily. For
each holder count `24`, `0` and each position in `BASE SQL SQL BASE SQL BASE
BASE SQL`, run the one-test binary under the capped scope with
`VIBE_BIN=<debug vibe binary>`, `PAIR_ARM=BASE|SQL`, `PAIR_HOLDERS=24|0`,
`PAIR_POSITION=1..8`, `PAIR_RAW_OUT=<new file>`,
`PAIR_CONTROLS_OUT=<new file>`, `CARGO_BUILD_JOBS=1`,
`VIBE_TEST_THREADS=1`, `VIBE_TEST_SCOPE_CAP=4G`, `nice -n 19`. Record
`/proc/loadavg` and elapsed milliseconds before/after each block; combine
per-block raw/control files into the CSVs above.
