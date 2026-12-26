# Paired tracking-disabled check of the full changed UPDATE

2026-12-26 · #59 (measurement only; no product edits)

## Question and method

The previous `track_functions=all` run appeared to show higher 0-holder
full-UPDATE times for the PL/pgSQL transaction-key variant despite lower
`vm.attached`/`transaction_key` times, under host load 3.28–4.26. This bounded
comparison repeats the full changed single-row captured UPDATE with
`track_functions=none` to test whether that apparent slowdown is real.

- **Reuse:** a 205-line zero-context patch against the unchanged
  [history-current-key-low-overhead-probe.rs](history-current-key-low-overhead-probe.rs):
  [history-current-key-transaction-key-tracking-off.patch](history-current-key-transaction-key-tracking-off.patch).
  Baseline probe SHA-256
  `bfce92259ae902499a622c9c894e42d1d70ab4bb69bf0620bcbff94b08c2f0cd`;
  reconstructed probe SHA-256
  `4e4592b3ba92b3f1002d4e1352f706b7a6b1a6de86ad52e87e62db421bb3d9df`.
- **Variants:** `BASE` uses installed SQL `vm.transaction_key()`;
  `PLPGSQL` replaces it in the disposable own database only with the separate
  RO/RW `IF`-branch function (same result/attributes/ACL/privileges; exact
  RO/RW result checks and unchanged `vm.attached()` definition passed).
- **Schedule:** 8 fresh-process disposable-database blocks per holder
  condition in `BASE PLPGSQL PLPGSQL BASE PLPGSQL BASE BASE PLPGSQL` order.
  Primary **0 holders**, secondary **24 holders** (384 advisory locks).
  One capped low-priority single-threaded scope at a time
  (`CARGO_BUILD_JOBS=1`, `VIBE_TEST_THREADS=1`, `VIBE_TEST_SCOPE_CAP=4G`,
  `nice -n 19`), same debug binary
  `8a2f3b92d2fae6779a183af601e1c4718dc88bd8a8e6ea6a95fbe99c40083b8f`.
- **Timed blocks:** `track_functions=none`; every block has 9 rounds of
  F/P1/P2 × `identity`/`captured`/`neutral` wrapper calls (server-side
  `clock_timestamp()` wrapper around one changed single-row captured UPDATE,
  one `vm.identity()` call, or no-op `SELECT 1`). Reported timings are
  **wrapper-inclusive**; no function-statistics snapshots or per-function
  times were collected in timed rounds.
- **Separate calibration:** after timed rounds, fresh `track_functions=all`
  transactions (rolled back) verified exact counts:
  identity wrapper `attached=1`, `transaction_key=1`; captured wrapper
  `attached=1`, `transaction_key=1`, `capture=1`, `capture_pair=1`,
  `capture_guard=2`; neutral wrapper all zero. Row value stayed `40`.
- **Controls:** 448/448 checks passed (28 per block), including 40 exact
  history rows per block (`pair_items`, values `1..40`, `old+1=new`,
  alice/board/user/request), 120 wrapper calls/block all tracking `none`,
  81 timed rows/block, one backend PID/90 transactions, 90 distinct xids,
  P2 same-xid checks, exact RO/RW result/xid checks, metadata/privilege checks,
  and holder setup/end/cleanup. Host one-minute load average was 0.97–1.23
  (five-minute 2.10–2.35); block wall times 4.015–5.387 s.

Raw: [history-current-key-transaction-key-tracking-off-raw.csv](history-current-key-transaction-key-tracking-off-raw.csv)
(1296 rows). Controls:
[history-current-key-transaction-key-tracking-off-controls.csv](history-current-key-transaction-key-tracking-off-controls.csv).
Load:
[history-current-key-transaction-key-tracking-off-load.csv](history-current-key-transaction-key-tracking-off-load.csv).

## Per-block medians (wrapper-inclusive, µs)

Each cell has 9 timed samples per block; values are block medians of the
captured single-row UPDATE.

| Holders | Pos | Variant | F | P1 | P2 |
|---:|---:|---|---:|---:|---:|
| 0 | 1 | BASE | 470.0 | 475.0 | 388.0 |
| 0 | 2 | PLPGSQL | 411.0 | 464.0 | 299.0 |
| 0 | 3 | PLPGSQL | 443.0 | 487.0 | 395.0 |
| 0 | 4 | BASE | 400.0 | 400.0 | 287.0 |
| 0 | 5 | PLPGSQL | 473.0 | 470.0 | 386.0 |
| 0 | 6 | BASE | 489.0 | 488.0 | 419.0 |
| 0 | 7 | BASE | 496.0 | 508.0 | 417.0 |
| 0 | 8 | PLPGSQL | 485.0 | 496.0 | 393.0 |
| 24 | 1 | BASE | 472.0 | 490.0 | 386.0 |
| 24 | 2 | PLPGSQL | 456.0 | 431.0 | 298.0 |
| 24 | 3 | PLPGSQL | 410.0 | 401.0 | 280.0 |
| 24 | 4 | BASE | 434.0 | 482.0 | 388.0 |
| 24 | 5 | PLPGSQL | 489.0 | 499.0 | 403.0 |
| 24 | 6 | BASE | 521.0 | 444.0 | 301.0 |
| 24 | 7 | BASE | 504.0 | 507.0 | 417.0 |
| 24 | 8 | PLPGSQL | 493.0 | 531.0 | 440.0 |

Neutral wrapper block medians were 4.0–6.0 µs in both variants and all blocks.

## Paired block-median differences (PLPGSQL − BASE, µs)

Pairs are adjacent schedule pairs `(1,2) (3,4) (5,6) (7,8)`; each pair has
one BASE and one PLPGSQL block.

| Holders | Target | Arm | Pair 1 | Pair 2 | Pair 3 | Pair 4 | Median |
|---:|---|---|---:|---:|---:|---:|---:|
| 0 | captured | F | −59.0 | +43.0 | −16.0 | −11.0 | **−13.5** |
| 0 | captured | P1 | −11.0 | +87.0 | −18.0 | −12.0 | **−11.5** |
| 0 | captured | P2 | −89.0 | +108.0 | −33.0 | −24.0 | **−28.5** |
| 24 | captured | F | −16.0 | −24.0 | −32.0 | −11.0 | **−20.0** |
| 24 | captured | P1 | −59.0 | −81.0 | +55.0 | +24.0 | **−17.5** |
| 24 | captured | P2 | −88.0 | −108.0 | +102.0 | +23.0 | **−32.5** |

- **0-holder arm medians:** BASE F 480.5 / P1 489.5 / P2 405.0 µs vs
  PLPGSQL F 472.5 / P1 483.5 / P2 388.5 µs (PLPGSQL − BASE −8.0 / −6.0 /
  −16.5). Three of four paired blocks were negative for each arm; the positive
  pair came from one low BASE block (position 4: 400/400/287).
- **24-holder arm medians:** BASE F 483.0 / P1 485.5 / P2 385.5 µs vs
  PLPGSQL F 467.0 / P1 465.5 / P2 350.5 µs (−16.0 / −20.0 / −35.0).
- **Neutral control:** paired block-median differences were 0.0 to ±1.0 µs
  (medians −0.5 / −0.5 / 0.0 at 0 holders; +0.5 / +0.5 / +0.5 at 24), with
  identical 4–6 µs medians in both variants.

## Result

With function tracking disabled and lower host load, the apparent 0-holder
full-UPDATE slowdown **did not reproduce**. Captured wrapper times were
neutral-to-slightly lower for PLPGSQL in arm medians and 3/4 paired blocks
per arm at both holder conditions, with broad spread and one reversing pair.
This supports no statement-level regression from the PL/pgSQL variant; it
does not establish a strong full-UPDATE win beyond the previously measured
nested-key/attached reduction. Neutral controls were stable, exact call
counts/calibration passed separately, and no product files were changed.

## Reproducibility

```sh
sha256sum docs/research/history-current-key-low-overhead-probe.rs
# bfce92259ae902499a622c9c894e42d1d70ab4bb69bf0620bcbff94b08c2f0cd
tmpdir=$(mktemp -d)
trap 'rm -rf "$tmpdir"' EXIT
out="$tmpdir/history-current-key-transaction-key-tracking-off-probe.rs"
patch --batch --fuzz=0 \
  -o "$out" \
  docs/research/history-current-key-low-overhead-probe.rs \
  < docs/research/history-current-key-transaction-key-tracking-off.patch
printf '%s  %s\n' \
  4e4592b3ba92b3f1002d4e1352f706b7a6b1a6de86ad52e87e62db421bb3d9df \
  "$out" | sha256sum -c -
cp -n "$out" blackbox/tests/history_current_key_transaction_key_tracking_off_probe.rs
cmp "$out" blackbox/tests/history_current_key_transaction_key_tracking_off_probe.rs
```

Run the temporary test under the capped scope with
`VIBE_BIN=<debug vibe binary>`, `LO_VARIANT=BASE|PLPGSQL`, `LO_HOLDERS=0|24`,
`LO_POSITION=1..8`, `LO_RAW_OUT=<new file>`, `LO_CONTROLS_OUT=<new file>`,
`CARGO_BUILD_JOBS=1`, `VIBE_TEST_THREADS=1`, `VIBE_TEST_SCOPE_CAP=4G`,
`nice -n 19` in the block schedule above; record `/proc/loadavg` and elapsed
milliseconds before/after each block, combine per-block raw/control files,
then remove the temporary test copy.
