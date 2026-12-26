# Low-overhead F/P1/P2 measurement with function tracking disabled

2026-12-26 · #59 (measurement only; no product edits)

## Question and design

The previous measurements enabled `track_functions=all` and read
`pg_stat_xact_user_functions` between turns. This run repeats the F/P1/P2
design with function tracking **disabled** (PostgreSQL setting
`track_functions=none`), to separate wrapper-inclusive first-statement cost
from validation/capture path cost without function-statistics overhead.

Every block used a fresh process, disposable private PostgreSQL 18.6, fresh
own database and the same debug `vibe` binary
(`8a2f3b92d2fae6779a183af601e1c4718dc88bd8a8e6ea6a95fbe99c40083b8f`).
Four blocks per holder condition ran in balanced order `24 0 0 24 24 0 0 24`
(positions 1–4 per condition). One capped low-priority scope ran at a time
(`VIBE_TEST_SCOPE_CAP=4G`, `CARGO_BUILD_JOBS=1`, `VIBE_TEST_THREADS=1`,
`nice -n 19`), with 24 holders holding 16 transaction advisory locks each
(384 total) for the primary condition and 0 holders as control.

Each block ran one unrecorded warm-up round, then nine measured rounds of all
nine `(arm × target)` cells on one reused runtime backend; cyclic rotation
placed every cell once in every position per block. Arms, using the product
transaction path as Alice on the own database:

- **F**: timed target is the first application statement after the normal
  host setup/identity attachment.
- **P1**: an untimed neutral `SELECT 1` application statement, then the timed
  target.
- **P2**: neutral `SELECT 1`, one untimed target call, then the timed target
  (second target/validation call).

Targets (each a small PL/pgSQL wrapper returning its server-side
`clock_timestamp()` elapsed µs, plus PID/xid/tracking setting):

- **identity**: `SELECT * FROM vm.identity()`; verifies the returned
  `alice/board/user` identity inside the wrapper. This is **not** a direct
  `vm.attached()` timing: it includes SQL/PL/pgSQL/row handling around
  `vm.identity()`, which itself calls `vm.attached()` and nested
  `vm.transaction_key()`.
- **captured**: one changed single-row `UPDATE public.pair_items SET value =
  value + 1 WHERE id = 1 RETURNING value`, checking one affected row. This
  includes the UPDATE, capture trigger, identity verification, outbox work and
  wrapper overhead; it is not pure validation time.
- **neutral**: wrapper timing a no-op `SELECT 1 INTO`; calibrates
  wrapper/statement baseline.

All 120 wrapper calls per block reported `none`: 12 calls in the warm-up
round, 81 timed calls and 27 untimed P2 calls in the measured rounds. Four blocks per
holder condition × 81 timed rows give 324 timed rows per condition (648 total).

## Exact controls and attribution (separate from timed samples)

After timed rounds, with `track_functions=all` only on fresh calibration
sessions and every calibration transaction rolled back:

- `vm.identity()` path: `attached=1`, `transaction_key=1`, `capture=0`,
  `capture_pair=0`, `capture_guard=0`.
- captured UPDATE path: `attached=1`, `transaction_key=1`, `capture=1`,
  `capture_pair=1`, `capture_guard=2`.
- neutral wrapper: all five counters `0`.
- calibration row value was unchanged after rollback (40).

Every block also verified: exact 120 wrapper calls / 81 raw rows; one backend
PID over 90 transactions; 90 distinct xids; 27 measured P2 transactions had
matching xid between untimed and timed calls; all wrapper elapsed values
valid non-negative numbers. History attribution after each block checked 40
rows for `pair_items` updates: key `{"id":1}`, `changed=["value"]`,
`old+1=new`, values `1..40`, `alice`/`board`/`user`, non-empty request; final
value `40`. Holders were verified at setup/end and cleanup left none.

All **184/184** control checks passed. Raw:
[history-current-key-low-overhead-raw.csv](history-current-key-low-overhead-raw.csv)
(648 rows). Controls:
[history-current-key-low-overhead-controls.csv](history-current-key-low-overhead-controls.csv).
Load:
[history-current-key-low-overhead-load.csv](history-current-key-low-overhead-load.csv):
one-minute load average 0.95–1.42; block wall time 4.13–5.08 s. Probe:
[history-current-key-low-overhead-probe.rs](history-current-key-low-overhead-probe.rs).

## Wrapper-inclusive results

Medians in microseconds over 36 timed transactions per cell and condition
(4 blocks × 9 rounds), with `[Q1, Q3]`. These are **wrapper-inclusive** values.

### 24 holders (primary)

| Target | F | P1 | P2 |
|---|---|---|---|
| identity | **80.50** [72.75, 87.50] | **84.00** [78.25, 96.25] | **53.50** [47.00, 60.50] |
| captured | **508.50** [490.25, 521.75] | **510.00** [433.00, 524.75] | **404.50** [308.50, 426.50] |
| neutral | **6.00** [5.00, 7.00] | **6.00** [5.00, 7.00] | **4.00** [4.00, 5.00] |

### 0 holders (control)

| Target | F | P1 | P2 |
|---|---|---|---|
| identity | **82.00** [75.50, 90.25] | **86.00** [75.00, 90.25] | **49.50** [46.00, 60.25] |
| captured | **498.00** [469.25, 516.75] | **506.00** [442.50, 525.25] | **403.00** [343.00, 417.25] |
| neutral | **6.00** [6.00, 7.00] | **6.00** [5.00, 7.00] | **4.00** [4.00, 5.00] |

## Paired differences and inferred components

All differences below are paired within the same block/round; medians and
interquartile ranges are in µs. They are **inferred** from wrapper-inclusive
timings, not direct timings of `vm.attached()` or pure validation.

- **Raw arm differences (wrapper-inclusive):**

| Holders | Target | F − P1 | P1 − P2 |
|---:|---|---:|---:|
| 24 | identity | −5.50 [−12.50, +0.75] | **+29.50** [+16.75, +42.25] |
| 24 | captured | −6.00 [−26.25, +84.50] | **+108.50** [+77.75, +172.00] |
| 24 | neutral | 0.00 [−1.00, +1.00] | +2.00 [+1.00, +3.00] |
| 0 | identity | −1.50 [−10.00, +9.00] | **+28.00** [+21.50, +38.25] |
| 0 | captured | −5.50 [−37.00, +36.25] | **+111.50** [+62.25, +200.00] |
| 0 | neutral | 0.00 [−1.00, +1.00] | +1.50 [+1.00, +2.25] |

- **Target excess over neutral wrapper** (target minus neutral paired in the
  same arm/round), median [Q1, Q3]:

| Holders | Target | F | P1 | P2 |
|---:|---|---:|---:|---:|
| 24 | identity | +74.00 [66.50, 81.25] | +77.00 [70.50, 89.00] | +49.00 [43.00, 56.50] |
| 24 | captured | +500.00 [484.50, 515.00] | +503.50 [418.25, 519.50] | +400.00 [304.75, 421.75] |
| 0 | identity | +76.00 [68.00, 82.50] | +80.00 [68.00, 84.25] | +45.00 [41.75, 55.50] |
| 0 | captured | +492.00 [462.00, 511.25] | +501.00 [436.75, 518.50] | +399.00 [338.50, 413.00] |

- **Inferred components** (double difference target excess over neutral):
  - First-statement/position component `(F−P1)` after neutral calibration:
    24 holders identity −5.00 [−14.00, +2.25], captured −6.50 [−24.00,+84.50];
    0 holders identity −1.50 [−11.00,+8.25], captured −6.50 [−38.75,+42.25].
  - First-to-second target component `(P1−P2)` after neutral calibration:
    24 holders identity **+27.50** [+14.75,+41.00], captured **+106.00**
    [+75.00,+169.50]; 0 holders identity **+25.00** [+20.00,+37.00],
    captured **+111.00** [+61.25,+198.25].
  - Warm target excess (P2 − neutral): 24 holders identity +49.00 [43.00,56.50],
    captured +400.00 [304.75,421.75]; 0 holders +45.00 [41.75,55.50] and
    +399.00 [338.50,413.00].
- **Captured minus identity** wrapper-inclusive medians: 24 holders +427.50
  (F), +420.50 (P1), +348.50 (P2); 0 holders +413.00, +421.50, +334.00. This
  is the UPDATE/capture/outbox path difference, not an additive validation
  component.

## Interpretation and limits

- No positive first-application-statement component was observed: F−P1
  hovered near zero/slightly negative with intervals crossing zero, and the
  neutral wrapper showed the same near-zero position difference. The dominant
  first-call effect is the difference between the first and second target call
  after the neutral statement (P1−P2): inferred ~25–28 µs for the identity
  path and ~106–111 µs for the captured UPDATE path. This design does not
  identify its cause (plan/cache/first execution versus other state).
- `vm.identity()` is itself a SQL/PLpgSQL path; the identity target includes
  wrapper and `vm.identity()` overhead, not direct `vm.attached()` time. Its
  calibration confirms one nested `vm.attached` and one `vm.transaction_key`
  call. The captured target includes UPDATE/capture/outbox plus validation;
  calibration confirms one attached/key, one capture, one capture_pair and two
  capture_guard calls per UPDATE.
- `track_functions=none` removes per-call function-statistics overhead from
  timed samples; exact counts were checked only in separate rollback
  calibration transactions. Wrapper timing overhead is included in every
  wrapper-inclusive value; neutral target/wrapper differences bound its
  contribution (~4–6 µs medians).
- No product edits, no cryptographic changes and no assertion that the 30 µs
  budget is met. Host load was 0.95–1.42 one-minute load average; spread was
  broad and occasional captured outliers occurred (max ~1.1 ms).

## Reproducibility

Copy [history-current-key-low-overhead-probe.rs](history-current-key-low-overhead-probe.rs)
to `blackbox/tests/history_current_key_low_overhead_probe.rs` temporarily. Run
one test process per block, in order `(24,1) (0,1) (0,2) (24,2) (24,3) (0,3)
(0,4) (24,4)`, with `VIBE_BIN=<debug vibe binary>`, `LO_HOLDERS=<24|0>`,
`LO_POSITION=<1..4>`, `LO_RAW_OUT=<new file>`,
`LO_CONTROLS_OUT=<new file>`, `CARGO_BUILD_JOBS=1`, `VIBE_TEST_THREADS=1`,
`VIBE_TEST_SCOPE_CAP=4G`, `nice -n 19`, under
`scripts/test-capped.sh history_current_key_low_overhead_probe`. Record
`/proc/loadavg` and elapsed ms before/after each block, combine per-block
raw/control files, then remove the temporary test copy.
