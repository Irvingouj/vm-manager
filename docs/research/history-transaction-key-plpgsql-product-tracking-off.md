# Actual product binaries: tracking-disabled paired changed-UPDATE check

2026-12-26 · #59 · Verified on Linux with function tracking disabled

Final comparison of the two actual product binaries using the unchanged
[history-current-key-low-overhead-probe.rs](history-current-key-low-overhead-probe.rs)
(SHA-256 `bfce92259ae902499a622c9c894e42d1d70ab4bb69bf0620bcbff94b08c2f0cd`).
The probe did not replace any production function; it only creates its own
disposable measurement wrappers/table and runs with `track_functions=none`.

- **OLD:** pre-change product `f9b9dcd5`, binary SHA-256
  `a98d4910ddb40f67653d5a9892e07a2eddac075c769fb789f3560077b98a8281`.
- **NEW:** changed product `50416f58`, binary SHA-256
  `a22fd0998fd41a626399199807c96c712c972e8ac2d38aebb88e37779f82c46c`.
- **Schedule:** 8 fresh-process/disposable-database blocks per holder
  condition in `OLD NEW NEW OLD NEW OLD OLD NEW` order; 0 holders primary,
  24 holders secondary. One capped low-priority single-threaded scope at a
  time (`CARGO_BUILD_JOBS=1`, `VIBE_TEST_THREADS=1`, `VIBE_TEST_SCOPE_CAP=4G`,
  `nice -n 19`).
- **Timed probe:** each block runs F/P1/P2 × captured single-row UPDATE /
  `vm.identity()` / neutral wrapper with server-side `clock_timestamp()`
  wrapper timing; no function-statistics reads in timed rounds. Raw values
  below are wrapper-inclusive changed-UPDATE times. F measures the first
  target call. P1 first runs a neutral statement. P2 runs the neutral
  statement and one untimed target call before timing the second call.
- **Separate rolled-back calibration:** all blocks verified
  `track_functions=all` counts: identity `attached=1, transaction_key=1`;
  captured `attached=1, transaction_key=1, capture=1, capture_pair=1,
  capture_guard=2`; neutral all zero; row value unchanged at 40 after
  rollback.
- **Controls:** **368/368 passed** (23 per block): all 1296 timed rows
  reported tracking `none`; 120 wrapper calls/block; 81 timed rows/block;
  one backend PID/90 transactions and 90 distinct xids per block; P2 same-xid
  checks; 40 history rows/block with values `1..40`, `old+1=new`,
  alice/board/user/request attribution; holder setup/end/cleanup.
- **Host load:** one-minute load average 2.60–3.49 (five-minute 2.47–2.66);
  block wall time 4.167–5.290 s.

Raw (1296 rows; `variant` column added from block schedule during
combination): [history-transaction-key-plpgsql-product-tracking-off-raw.csv](history-transaction-key-plpgsql-product-tracking-off-raw.csv).
Controls: [history-transaction-key-plpgsql-product-tracking-off-controls.csv](history-transaction-key-plpgsql-product-tracking-off-controls.csv).
Load: [history-transaction-key-plpgsql-product-tracking-off-load.csv](history-transaction-key-plpgsql-product-tracking-off-load.csv).

## Captured UPDATE arm medians (wrapper-inclusive µs)

36 timed samples per arm/condition (4 blocks × 9 rounds). OLD → NEW:
- **0 holders:** F 526.5 → 507.5 (−19.0), P1 532.0 → 515.0 (−17.0),
  P2 435.0 → 410.5 (−24.5).
- **24 holders:** F 522.5 → 507.5 (−15.0), P1 526.0 → 512.0 (−14.0),
  P2 440.5 → 400.0 (−40.5).

Neutral wrapper arm medians were 4–7 µs in both variants; neutral paired
block differences were 0 to ±2 µs (stayed within noise).

## Per-block captured-update medians (µs)

| Holders | Pos | Variant | F | P1 | P2 |
|---:|---:|---|---:|---:|---:|
| 0 | 1 | OLD | 437.0 | 543.0 | 355.0 |
| 0 | 2 | NEW | 506.0 | 507.0 | 379.0 |
| 0 | 3 | NEW | 426.0 | 508.0 | 426.0 |
| 0 | 4 | OLD | 552.0 | 536.0 | 460.0 |
| 0 | 5 | NEW | 534.0 | 570.0 | 417.0 |
| 0 | 6 | OLD | 534.0 | 559.0 | 436.0 |
| 0 | 7 | OLD | 520.0 | 517.0 | 458.0 |
| 0 | 8 | NEW | 415.0 | 494.0 | 435.0 |
| 24 | 1 | OLD | 509.0 | 523.0 | 445.0 |
| 24 | 2 | NEW | 511.0 | 502.0 | 405.0 |
| 24 | 3 | NEW | 497.0 | 512.0 | 375.0 |
| 24 | 4 | OLD | 525.0 | 513.0 | 406.0 |
| 24 | 5 | NEW | 504.0 | 512.0 | 319.0 |
| 24 | 6 | OLD | 521.0 | 539.0 | 410.0 |
| 24 | 7 | OLD | 529.0 | 526.0 | 457.0 |
| 24 | 8 | NEW | 509.0 | 516.0 | 419.0 |

## Paired block-median differences (NEW − OLD, µs)

Pairs are adjacent schedule pairs `(1,2) (3,4) (5,6) (7,8)`; signs are listed
explicitly as `(- / + / 0)` over the four pairs.

| Holders | Target | Arm | Pair 1 | Pair 2 | Pair 3 | Pair 4 | Median | Sign counts |
|---:|---|---|---:|---:|---:|---:|---:|---|
| 0 | captured | F | +69.0 | −126.0 | 0.0 | −105.0 | −52.5 | 2− / 1+ / 1 zero |
| 0 | captured | P1 | −36.0 | −28.0 | +11.0 | −23.0 | −25.5 | 3− / 1+ / 0 |
| 0 | captured | P2 | +24.0 | −34.0 | −19.0 | −23.0 | −21.0 | 3− / 1+ / 0 |
| 24 | captured | F | +2.0 | −28.0 | −17.0 | −20.0 | −18.5 | 3− / 1+ / 0 |
| 24 | captured | P1 | −21.0 | −1.0 | −27.0 | −10.0 | −15.5 | 4− / 0+ / 0 |
| 24 | captured | P2 | −40.0 | −31.0 | −91.0 | −38.0 | −39.0 | 4− / 0+ / 0 |

Within-variant arm contrasts: neutral F−P1 was 0.0 µs and neutral P1−P2 was
+1–2 µs in both variants. Captured P1−P2 was +93.0 (OLD) vs +118.0 (NEW) at
0 holders and +92.5 (OLD) vs +109.0 (NEW) at 24 holders; F−P1 was −4.0/−6.0
at 0 holders and −20.5/−9.5 at 24.

## Conclusion

The final actual-product, tracking-disabled comparison does **not** show a
full-UPDATE slowdown for the PL/pgSQL transaction-key binary. All six
captured arm medians are lower for NEW, and paired block signs are mostly
negative (19 negative, 4 positive, 1 zero across the 24 pairs; neutral
controls are stable). The apparent tracked-run statement increases are not
reproduced with tracking disabled. The three measurements in a block
share a backend, so these 24 comparisons are not independent trials.
