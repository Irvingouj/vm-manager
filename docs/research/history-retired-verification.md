# Current and retired-key identity verification on reused own-database transactions

2026-12-26 · [Review findings: identity and capture](https://github.com/Irvingouj/vm-manager/issues/59)

Measured at `7261beee58fc53dec43f3a86a872754168ca3c41` on a private disposable
PostgreSQL 18.6 server through the real debug `vibe` program and the
transaction fixture (`Txs`), one capped low-priority scope at a time
(`CARGO_BUILD_JOBS=1`, `VIBE_TEST_THREADS=1`, `VIBE_TEST_SCOPE_CAP=4G`,
`nice -n 19`). The product source, own-database schema, cryptographic
algorithms, verification semantics and cleanup were unchanged.

**Verified in this run:** timings in the raw CSV and the checks in the
controls CSV. **Read from source:** the form 10 `vm.attached()` branches,
the read-only `vm.transaction_key()` query and the probe functions.
**Not verified:** any proposed optimization, worst-case hashing of all eight
retired candidates without a match, or production latency.

## What was measured

For every condition, the probe makes one transaction on the reused runtime
backend and performs three consecutive verifications (`turn 1`, `2`, `3`)
inside it:

- **Read-write (`rw`)**: `UPDATE public.parents SET name = name WHERE id = 1`
  in `execute`, exercising the capture trigger and one `vm.attached()` per
  UPDATE. The statement timer covers the UPDATE including triggers; function
  times are inclusive `total_time` from `pg_stat_xact_user_functions`
  (`track_functions=all`) and are not additive (`vm.transaction_key()` is
  nested inside `vm.attached()`).
- **Read-only (`ro`)**: `SELECT count(*) FROM vm.identity()` in a read-only
  `query`; one `vm.attached()` per statement.
- **Key state**:
  - `current`: an ordinary single-statement transaction at generation 1,
    before any rotation (empty retired history).
  - `retired_1` / `retired_8`: an explicit `tx.begin` transaction (write or
    read-only) with identity attached under the then-current key, followed by
    1 or 8 real API rotations while that transaction is open, then three
    verifications in that same open transaction under the retired key.
  - The harness superuser called `vm.prune_key_history()` between retired
    samples (outside any measured transaction) and the probe checked
    `vm.key_history` was empty before each sample; controls confirmed exactly
    1 or 8 retired rows while the measured transaction was open. Rotations
    themselves went through the product API.
- **Holders**: 0, or 24 idle superuser sessions each holding 16 transaction
  advisory locks (384 advisory locks), opened and verified before the group
  and rolled back/verified absent after it. There is one active client.
- **Warm-up**: four unrecorded operations (two `rw`, two `ro`) opened the
  runtime backend before the first measured sample. Every sample checks one
  backend PID, stable transaction id (distinct xid per `rw` round, none in
  `ro`), one affected row for `rw`, exact `vm.attached` call count 1 per
  verification, `transaction_key` call count at least 1, no negative timing
  and successful current attribution (`vm.identity()` returns one `user`
  /`board` row with a non-empty User id; values are not logged).
- **Same-session controls**: before each sample, two consecutive
  `pg_stat_xact_user_functions` snapshots must be identical and their read
  times are recorded separately (`baseline_us`, `repeat_us`; medians
  210–464 µs and 132–316 µs across conditions, outside the statement
  timer). Snapshot reads are not part of `call_us`; `read_us` is the time to
  take the after-statement snapshot.

Raw rows: [history-retired-verification-raw.csv](history-retired-verification-raw.csv)
(288 call rows = 96 samples × 3 turns). Controls:
[history-retired-verification-controls.csv](history-retired-verification-controls.csv)
(291 checks, all `pass=true`). Probe:
[history-retired-verification-probe.rs](history-retired-verification-probe.rs).

## Results

Medians in microseconds over 8 rounds by condition; `A` is `vm.attached`
inclusive, `K` is nested `vm.transaction_key()` (do not add to `A`), `S` is
the statement-level timer (`UPDATE` for `rw`, `identity` SELECT for `ro`).
`key calls` is the observed `transaction_key()` invocation count per
verification (identical in every round of the condition).

| Key state | Access | Holders | Key calls | A 1 / 2 / 3 | K 1 / 2 / 3 | S 1 / 2 / 3 |
|---|---|---:|---:|---|---|---|
| current | rw | 0 | 1 | 55.01 / 27.49 / 25.42 | 15.85 / 13.18 / 12.21 | 509.50 / 300.00 / 272.50 |
| current | rw | 24 | 1 | 34.61 / 20.40 / 19.44 | 11.72 / 10.06 / 9.52 | 362.00 / 225.00 / 207.00 |
| current | ro | 0 | 1 | 203.62 / 136.14 / 122.64 | 166.05 / 124.53 / 112.48 | 229.00 / 145.50 / 132.00 |
| current | ro | 24 | 1 | 195.97 / 139.54 / 133.92 | 168.83 / 130.74 / 126.92 | 214.00 / 147.50 / 140.50 |
| retired_1 | rw | 0 | 2 | 100.39 / 45.72 / 37.24 | 38.68 / 21.03 / 17.20 | 649.00 / 304.50 / 241.50 |
| retired_1 | rw | 24 | 2 | 111.22 / 54.10 / 53.06 | 40.75 / 24.02 / 23.86 | 646.50 / 409.50 / 324.50 |
| retired_1 | ro | 0 | 3 | 486.27 / 353.28 / 342.04 | 422.40 / 325.80 / 317.50 | 514.00 / 365.00 / 353.00 |
| retired_1 | ro | 24 | 3 | 831.50 / 704.19 / 692.27 | 762.53 / 676.60 / 669.04 | 860.00 / 716.00 / 702.00 |
| retired_8 | rw | 0 | 2 | 97.86 / 48.80 / 45.45 | 35.24 / 22.40 / 20.67 | 583.00 / 318.00 / 292.50 |
| retired_8 | rw | 24 | 2 | 85.04 / 39.19 / 34.80 | 31.90 / 18.56 / 16.29 | 518.00 / 264.00 / 239.00 |
| retired_8 | ro | 0 | 3 | 530.77 / 372.36 / 355.17 | 448.33 / 343.80 / 332.20 | 567.50 / 385.00 / 365.00 |
| retired_8 | ro | 24 | 3 | 696.38 / 493.18 / 467.65 | 634.80 / 469.64 / 447.93 | 724.00 / 503.50 / 475.50 |

### What the numbers show

1. **Read-only verification is dominated by `vm.transaction_key()`** on the
   current-key path: first `attached` is 203.62 µs at 0 holders and 195.97 µs
   at 24, while nested `transaction_key` is 166.05/168.83 µs (about 82–86%).
   Even turns 2 and 3 remain 122–140 µs `attached` with 112–127 µs in
   `transaction_key`. Read from source: a read-only transaction key takes the
   `virtualxid` branch that scans `pg_locks`; the read-write branch uses the
   allocated `xid8` and is much cheaper (current `rw` first `attached`
   55.01/34.61 µs, nested key 15.85/11.72 µs).
2. **First call in the transaction is more expensive than turns 2/3** in
   every condition. Median paired `A1−A2` is 25.78/13.02 µs for current `rw`,
   68.45/53.74 µs for current `ro`, and 38–47 µs for `rw` retired,
   103–159 µs for `ro` retired (0/24 holders respectively). On current `ro`,
   the paired `K1−K2` (41.99/35.29 µs) accounts for most of that first-call
   gap; on current `rw`, `K1−K2` is only 2.29/1.57 µs of the 25.78/13.02 µs
   gap, leaving most of the `rw` first-call gap outside `transaction_key`.
3. **Retired-key read-write verification pays one extra key call and one
   extra hash pass**: observed `key calls = 2` (current check + retired
   candidate hash) versus 1 current; first `attached` rises to
   100.39/111.22 µs (1 rotation) and 97.86/85.04 µs (8 rotations), with
   `transaction_key` 38.68/40.75 and 35.24/31.90 µs at 0/24 holders.
4. **Retired-key read-only verification pays two extra key calls**: observed
   `key calls = 3` (current check, retired `= ANY` membership, retired hash)
   and `attached` rises to 486.27/831.50 µs (1 rotation) and
   530.77/696.38 µs (8 rotations); `transaction_key` is 422.40/762.53 and
   448.33/634.80 µs. This is the largest measured cost in the matrix.

## Follow-up: one call-local lookup per `vm.attached()`

Commit `cfdbe8de` changed `vm.attached()` to compute `v_key := vm.transaction_key()` once per invocation into a call-local variable and use it for every current and retired-key hash/membership check in that call; nothing is reused across calls, and `vm.rewrite_who()`, the hash formula, validation, retirement conditions and cleanup are unchanged. Form stays 10 (unpublished), with the schema fingerprint updated; upgrade tests from prior forms passed. The same probe, same capped single-client conditions and unchanged probe source were run again at `cfdbe8de`:

- [optimized raw timings](history-retired-verification-optimized-raw.csv) (288 call rows)
- [optimized controls](history-retired-verification-optimized-controls.csv) (291 checks, all passing)
- Baseline files [raw](history-retired-verification-raw.csv) and [controls](history-retired-verification-controls.csv) are preserved unchanged.

`track_functions` counts now show **one `vm.transaction_key()` call in every one of the 288 optimized call rows**, in all current/retired, read-write/read-only and 0/24-holder conditions, versus 1 current, 2 retired read-write and 3 retired read-only in the baseline. All controls remained identical in pass/fail terms (attribution, exact retired-row counts, same backend, empty history before retired samples, holder setup/cleanup, and old-`ctx`/forged `VM001` refusals).

Medians in microseconds, baseline → optimized (`A` is `vm.attached`, `K` nested `transaction_key`; baseline data from the earlier run on the same probe):

| State | Access | Holders | A 1 / 2 / 3 baseline | A 1 / 2 / 3 optimized | K 1 / 2 / 3 baseline | K 1 / 2 / 3 optimized |
|---|---|---:|---|---|---|---|
| current | rw | 0 | 55.01 / 27.49 / 25.42 | 35.65 / 20.87 / 19.27 | 15.85 / 13.18 / 12.21 | 11.41 / 10.45 / 9.53 |
| current | rw | 24 | 34.61 / 20.40 / 19.44 | 49.54 / 27.34 / 25.09 | 11.72 / 10.06 / 9.52 | 15.73 / 13.32 / 12.07 |
| current | ro | 0 | 203.62 / 136.14 / 122.64 | 149.80 / 75.94 / 71.12 | 166.05 / 124.53 / 112.48 | 122.53 / 67.36 / 64.09 |
| current | ro | 24 | 195.97 / 139.54 / 133.92 | 338.56 / 258.79 / 237.78 | 168.83 / 130.74 / 126.92 | 302.06 / 246.28 / 227.09 |
| retired_1 | rw | 0 | 100.39 / 45.72 / 37.24 | 94.18 / 44.25 / 34.92 | 38.68 / 21.03 / 17.20 | 22.61 / 15.19 / 12.21 |
| retired_1 | rw | 24 | 111.22 / 54.10 / 53.06 | 99.45 / 41.08 / 34.90 | 40.75 / 24.02 / 23.86 | 28.51 / 14.84 / 12.26 |
| retired_1 | ro | 0 | 486.27 / 353.28 / 342.04 | 351.98 / 192.43 / 147.49 | 422.40 / 325.80 / 317.50 | 258.08 / 167.47 / 126.66 |
| retired_1 | ro | 24 | 831.50 / 704.19 / 692.27 | 440.19 / 315.16 / 300.13 | 762.53 / 676.60 / 669.04 | 367.79 / 283.85 / 273.44 |
| retired_8 | rw | 0 | 97.86 / 48.80 / 45.45 | 77.98 / 40.61 / 34.70 | 35.24 / 22.40 / 20.67 | 22.32 / 14.53 / 11.97 |
| retired_8 | rw | 24 | 85.04 / 39.19 / 34.80 | 79.91 / 41.99 / 35.46 | 31.90 / 18.56 / 16.29 | 22.50 / 14.82 / 12.07 |
| retired_8 | ro | 0 | 530.77 / 372.36 / 355.17 | 255.01 / 161.15 / 140.12 | 448.33 / 343.80 / 332.20 | 193.48 / 139.60 / 120.29 |
| retired_8 | ro | 24 | 696.38 / 493.18 / 467.65 | 383.47 / 278.08 / 251.50 | 634.80 / 469.64 / 447.93 | 318.91 / 254.75 / 230.85 |

The retired read-only medians fell substantially (for example first call 486→352 µs at 0 holders and 832→440 µs at 24 for one rotation; 531→255 and 696→383 µs for eight), and retired read-write first calls also fell. Current-key medians moved in both directions across this single pair of runs (for example current read-only at 24 holders rose) even though the optimized current path already had one key lookup; read that as host/order variance, not an optimization regression claim. The raw optimized CSV also records statement `call_us`, snapshot controls and `request_us`. **No acceptance claim for the 30 µs target:** optimized medians still exceed 30 µs for first verification, especially read-only; this change only removes redundant lookups without changing validation, algorithms, retirement or cleanup.

## Short-circuit before eight candidates

`retired_8` samples had verified `vm.key_history` row counts of 8 (control
`retired_history_rows`, expected 8, 16/16 rounds true), yet `transaction_key`
invocation counts were identical to `retired_1`: **2** for read-write and
**3** for read-only, in every round, and attached times did not scale from 1
to 8 rows. Read from source: read-write history lookup uses
`retired_before_xid > pg_current_xact_id()`; read-only uses
`vm.transaction_key() = ANY(h.read_only_transactions)`; both hash the
candidate and use `EXISTS`, which stops at the first matching row. The
identity was attached before all rotations, so its old key is the oldest
retired pair (first inserted); it matched on the first examined row.

**Not measured:** a forced late-match or all-miss scenario that would hash
all 8 candidates, a direct count of hash evaluations, or an `EXPLAIN`
plan. The timing/call-count evidence establishes the observed short-circuit,
not the worst-case cost of eight candidate hashes.

## Controls and limits

- **Verified controls (291/291 pass):** setup/cleanup of 0 and 24 holder
  sessions (24 PIDs × 16 advisory locks = 384; none left afterward), 96
  sample attributions, 64 exact retired-row counts, 68 empty-history
  preconditions, 68 new read-only refusals (64 replayed retired `vm.ctx`
  values + 4 forged values), and 64 new read-write refusals; every refusal
  returned SQLSTATE `VM001`, and `identity_after` returned no identity. All
  288 raw call rows satisfy `attached_calls=1`, positive `key_calls`, one
  backend PID per condition, and the expected capture call
  counts (`capture=1`, `capture_pair=1`, `capture_guard=2` for `rw`; zero for
  `ro`).
- **Limits:** one host, one private PostgreSQL 18.6, one debug build, one
  fixed sequential order (holders 0 current, holders 24 current, then
  retired_1 and retired_8 for holders 0 then 24), 8 rounds per condition,
  `track_functions=all` instrumentation enabled for the whole database, and
  fixed alternating access order within each round. The first request is
  warmed by four unrecorded operations; fresh/cold backends, active
  concurrent writers, remote network/TLS latency, other PostgreSQL versions
  and hardware were not measured. `request_us` in the raw CSV is the
  enclosing request wall time: for current samples it includes fixture/HTTP
  overhead, and for retired samples it additionally includes the coordinated
  wait and API rotations (about 80 ms for 1 rotation and 390 ms for 8), so it
  is context only, not verification latency. The holder groups use one
  reused database and generation grows across retired samples; history is
  pruned by the harness superuser between samples so each retired sample
  starts with an empty `vm.key_history`. Current-key measurements were taken
  before rotations with an empty history; a current-key verification with
  retired rows present was not separately timed (read from source: it matches
  `vm.keys` first and does not enter the history branch).
- **No secrets:** outputs contain timings, counts, backend PIDs, transaction
  ids, state names and pass/fail checks only. No key bytes, `vm.ctx`,
  identity values or SQL query results were written.
