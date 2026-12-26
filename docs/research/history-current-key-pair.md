# Current-key single-row changed-write verification: interleaved A/B blocks

2026-12-26 · #22 / #59 (measurement only; no product changes)

## Scope and arms

Bounded ABBA/BAAB interleaved comparison for the current-key, single-row
**read-write captured UPDATE** identity verification target of #22:

> “Verifying identity in the Change history costs about 30 microseconds per
> changed row; bulk writes need it done once per statement.”

Read-only and retired-key measurements are separate diagnostics and were not
run here.

- **Arm A** (pre-optimization `vm.attached`, commit `dcbd2fd3`):
  `/tmp/current-key-pair/bin/vibe-A`, SHA-256
  `5c2c9713df817d210c17a3a0828e862c98498d7f06eb61e4ac0b2492ac75ea12`.
- **Arm B** (optimized `vm.attached` with one call-local `v_key`,
  product commit `cfdbe8de`, tested at HEAD `62e0dfe9`):
  `/tmp/current-key-pair/bin/vibe-B`, SHA-256
  `8a2f3b92d2fae6779a183af601e1c4718dc88bd8a8e6ea6a95fbe99c40083b8f`.
- Both debug binaries, same workspace/toolchain; probe source:
  [history-current-key-pair-probe.rs](history-current-key-pair-probe.rs).
- Every block ran in a new process with a private disposable PostgreSQL 18.6
  instance and a new own database created by that block's binary.

## Method and controls

- **Schedule**: for each holder condition, eight sequential blocks in the
  balanced order `A B B A B A A B` (ABBA + BAAB; four blocks per arm); primary
  condition **24 holders**, then control **0 holders**.
- **Environment**: one capped scope at a time
  (`VIBE_TEST_SCOPE_CAP=4G`, `CARGO_BUILD_JOBS=1`, `VIBE_TEST_THREADS=1`,
  `nice -n 19`), single active client. 24 holders are idle harness superuser
  sessions each holding 16 transaction advisory locks (384 total), verified at
  setup and measurement end and cleaned up.
- **Reused backend and capture**: two unrecorded warm-up transactions, then
  eight measured transactions on the same backend. Each transaction executes
  `UPDATE public.pair_items SET value = value + 1 WHERE id = 1` three times
  (first/second/third verification), explicitly changing one value by exactly
  one per UPDATE. `track_functions=all` is set for the disposable database and
  runtime role.
- **Raw measurement**: `vm.attached`, nested `vm.transaction_key`,
  `capture`, `capture_pair`, `capture_guard` call counts/inclusive times from
  `pg_stat_xact_user_functions`; statement timer around each UPDATE
  (`call_us`); snapshot baseline/repeat controls; request wall time context.
- **History/attribution verification**: every block waited for shipment and
  checked all 30 captured history rows (2 warm-up + 8 measured × 3 updates):
  `pair_items`, `kind=update`, key `{"id":1}`, `changed=["value"]`,
  `old.id=new.id=1`, `new.value=old.value+1`, values `1..30`, `user_id=alice`,
  `actor=user`, `application=board`, non-null `request`; final database value
  `30`. The probe also checks successful `vm.identity()` attribution inside
  every transaction.
- **Controls passed**: 176/176 rows in
  [history-current-key-pair-controls.csv](history-current-key-pair-controls.csv)
  passed. All 384 raw call rows had exact per-verification counts
  `attached=1`, `transaction_key=1`, `capture=1`, `capture_pair=1`,
  `capture_guard=2`; one backend PID across all 10 transactions per block; 8
  distinct measured xids per block; 30 exact history rows with attribution and
  one-value-change assertions; holder setup/end counts and cleanup.
- **Background load and spread**: recorded per block in
  [history-current-key-pair-load.csv](history-current-key-pair-load.csv).
  System one-minute load average was **2.13–2.64** across the before/after block
  samples; other work was active on the host during the blocks. Block wall times were 2.60–3.41 s.
  Results are labeled accordingly: this is a low-priority single-scope run on a
  loaded host, not a quiet dedicated machine.

Raw timings (384 rows):
[history-current-key-pair-raw.csv](history-current-key-pair-raw.csv).

## Results

Medians in microseconds over 32 measured transactions (4 blocks × 8) per arm
and condition; brackets are `[Q1, Q3; min, max]` for `vm.attached`.

### 24 holders (primary)

| Arm | Turn | `vm.attached` median [Q1,Q3; min,max] | nested `transaction_key` median | UPDATE statement median |
|---|---:|---|---:|---:|
| A (pre-opt) | 1 | **43.11** [37.02, 48.73; 31.93, 53.99] | 14.21 | 418.0 |
| A | 2 | 26.10 [20.76, 26.88; 19.75, 31.43] | 12.53 | 284.0 |
| A | 3 | 24.07 [19.84, 24.40; 19.03, 27.92] | 11.60 | 263.0 |
| B (optimized) | 1 | **45.73** [41.52, 47.66; 34.78, 53.66] | 13.99 | 428.5 |
| B | 2 | 26.38 [21.40, 27.26; 19.92, 34.23] | 12.71 | 284.5 |
| B | 3 | 24.49 [20.26, 25.10; 19.38, 32.03] | 11.84 | 264.0 |

Block medians for turn 1 `vm.attached`, in schedule order:

- A positions: **36.97, 38.20, 48.65, 44.44** µs (min/max within blocks
  31.93–53.99).
- B positions: **46.16, 46.89, 41.15, 41.38** µs (min/max 34.78–53.66).
- Adjacent paired block-median differences B−A, in temporal order:
  **+9.20, +8.69, −7.50, −3.06** µs. The sign reverses between the first and
  second half of the balanced sequence; arm-level raw medians differ by
  **+2.62 µs** (means +0.95 µs), with heavily overlapping quartiles.

### 0 holders (control)

| Arm | Turn | `vm.attached` median [Q1,Q3; min,max] | nested `transaction_key` median | UPDATE statement median |
|---|---:|---|---:|---:|
| A (pre-opt) | 1 | **48.18** [44.62, 55.99; 35.82, 114.22] | 14.70 | 440.5 |
| A | 2 | 26.26 [24.98, 27.62; 20.17, 64.66] | 12.72 | 287.5 |
| A | 3 | 24.34 [23.72, 25.22; 19.12, 59.09] | 11.94 | 265.0 |
| B (optimized) | 1 | **46.89** [45.46, 49.95; 35.64, 57.82] | 14.58 | 431.5 |
| B | 2 | 27.18 [26.39, 27.70; 19.84, 35.63] | 13.15 | 288.5 |
| B | 3 | 24.88 [24.42, 25.04; 18.95, 32.78] | 12.02 | 267.0 |

- Arm-level turn-1 B−A median difference: **−1.30 µs**; adjacent paired block
  differences in temporal order: **−1.11, −3.25, −8.16, +2.27 µs** (mixed
  sign). Arm A had a 114.22 µs turn-1 outlier in one block (position 6).
- Turn-2/3 and nested-key medians are close between arms (turn-2/3 B−A
  +0.92/+0.54 µs attached; key B−A +0.43/+0.08 µs).

## Interpretation and limits

- **No consistent Arm B regression detected** in this interleaved run: the
  primary 24-holder turn-1 median moved +2.62 µs with overlapping IQRs and
  paired block differences that flip from positive to negative in the later
  balanced half; the 0-holder control moved −1.30 µs with mixed paired signs.
  This does not declare equivalence or a noise-free result; it only shows the
  earlier large isolated difference is not reproduced as a consistent
  before/after regression under this schedule.
- **The ~30 µs target is still open**: first-call `vm.attached` medians are
  43–46 µs (24 holders) and 47–48 µs (0 holders) in both arms; turns 2/3 are
  ~24–27 µs. No acceptance claim for 30 µs is made.
- **Spread matters**: block medians and within-block ranges differ
  substantially (for example A 36.97–48.65 and B 41.15–46.16 at 24 holders),
  and background load averaged 2.2–2.6 throughout the run. Four blocks per arm
  and one fixed condition order (24 holders first, then 0) leave order/time
  effects unresolved; the results should be read with those limits.
- **Identity verification vs capture**: current-key RW one-row call counts are
  `attached=1`, `transaction_key=1`, `capture=1`, `capture_pair=1`,
  `capture_guard=2`; UPDATE statement medians (~263–288 µs warm, ~418–441 µs
  first) are dominated by capture/statement work, not identity verification.
- **No secrets**: raw files contain timings, counts, PIDs, xids, block/schedule
  metadata and pass/fail checks only; no key bytes, `vm.ctx`, identity values
  or captured row values.

## Reproducibility

1. Build debug `vibe` binaries at `dcbd2fd3` (A) and `cfdbe8de`/`62e0dfe9` (B).
2. Copy [history-current-key-pair-probe.rs](history-current-key-pair-probe.rs)
   to `blackbox/tests/history_current_key_pair_probe.rs` temporarily.
3. For each holder count `24`, `0` and each position in `A B B A B A A B`,
   run the one-test binary under the capped scope with `VIBE_BIN` naming the
   arm binary and:
   `PAIR_ARM=A|B`, `PAIR_HOLDERS=24|0`, `PAIR_POSITION=1..8`,
   `PAIR_RAW_OUT=<new raw file>`, `PAIR_CONTROLS_OUT=<new controls file>`,
   `CARGO_BUILD_JOBS=1`, `VIBE_TEST_THREADS=1`, `VIBE_TEST_SCOPE_CAP=4G`,
   `nice -n 19`.
4. Record `/proc/loadavg` and elapsed time before/after each block; combine
   block raw/control files into the committed CSV files.
