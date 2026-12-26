# Product verification: PL/pgSQL transaction_key on the real program

2026-12-26 · #59 · Verified on Linux with function tracking enabled

The committed product change (`50416f58`, schema/PG function and form-10
fingerprint) was measured with the unchanged existing
[history-current-key-pair-probe.rs](history-current-key-pair-probe.rs) on
the real `vibe` binary, comparing the pre-change product commit `f9b9dcd5`
(`OLD`, binary SHA-256
`a98d4910ddb40f67653d5a9892e07a2eddac075c769fb789f3560077b98a8281`) with
the changed product binary (`NEW`, SHA-256
`a22fd0998fd41a626399199807c96c712c972e8ac2d38aebb88e37779f82c46c`).
The probe creates disposable own databases and changes one row per captured
UPDATE; no product code is overridden by the probe.

- **Schedule:** 8 fresh-process/disposable-database blocks per holder
  condition in order `OLD NEW NEW OLD NEW OLD OLD NEW`; primary 24 holders,
  control 0 holders. Each block runs 2 warm-up and 8 measured transactions
  with three captured single-row UPDATEs; `track_functions=all`, one capped
  low-priority single-threaded scope at a time, single active client.
- **Controls:** all 176/176 passed; every one of 384 raw rows has exact
  `attached=1`, `transaction_key=1`, `capture=1`, `capture_pair=1`,
  `capture_guard=2`; one backend PID across 10 transactions and 8 distinct
  measured xids per block; 30 history rows/block with values `1..30`,
  `old+1=new`, alice/board/user/request attribution; holder setup/end/
  cleanup healthy. Host one-minute load average 2.40–2.95; block wall times
  2.612–3.563 s.
- Raw: [history-transaction-key-plpgsql-product-raw.csv](history-transaction-key-plpgsql-product-raw.csv)
  (384 rows). Controls:
  [history-transaction-key-plpgsql-product-controls.csv](history-transaction-key-plpgsql-product-controls.csv)
  (176 checks). Load:
  [history-transaction-key-plpgsql-product-load.csv](history-transaction-key-plpgsql-product-load.csv).

## Results (medians µs, `OLD` → `NEW`)

`A` is `vm.attached` inclusive, `K` is nested `vm.transaction_key` (not
additive), `S` is the captured UPDATE statement timer.

| Holders | Turn | A OLD → NEW | ΔA | K OLD → NEW | ΔK | S OLD → NEW |
|---:|---:|---|---:|---|---:|---|
| 24 | 1 | 41.51 → 40.27 | −1.24 | 12.71 → 3.67 | **−9.03** | 379.0 → 459.5 |
| 24 | 2 | 21.74 → 16.68 | −5.06 | 11.16 → 2.68 | **−8.48** | 235.5 → 272.5 |
| 24 | 3 | 20.69 → 14.77 | −5.92 | 10.44 → 2.43 | **−8.02** | 217.5 → 252.5 |
| 0 | 1 | 43.30 → 35.81 | −7.49 | 12.93 → 3.50 | **−9.44** | 405.0 → 424.0 |
| 0 | 2 | 23.64 → 16.24 | −7.40 | 11.38 → 2.71 | **−8.67** | 250.0 → 275.0 |
| 0 | 3 | 20.95 → 14.86 | −6.09 | 10.77 → 2.42 | **−8.34** | 220.0 → 252.0 |

Paired adjacent-block turn-1 `NEW − OLD` medians:
- 24 holders: `K` **−9.09 µs** (individual pairs −8.71, −9.47, −12.37,
  −8.27); `A` +1.35 µs (pairs +1.86, +0.84, −18.16, +6.07).
- 0 holders: `K` **−10.13 µs** (pairs −11.09, −9.17, −12.50, −8.24); `A`
  **−6.11 µs** (pairs −8.21, −4.01, −27.27, −2.36).

## Interpretation

The real product confirms the measured nested `transaction_key` gain: about
**8–10 µs per verification** in all six turn/condition comparisons, with every
paired block difference negative. `vm.attached` inclusive medians are lower
in all six cells. Five fell by about 5–7.5 µs. At 24 holders the first
call fell by only 1.24 µs overall and was slower in three of four pairs.
First `vm.attached` remains
above 30 µs at 24 holders (~40 µs) and near 36 µs at 0 holders; responses 2/3
are ~15–17 µs. Thus the 30 µs target remains open.

The `track_functions=all` UPDATE statement timer medians are higher for `NEW`
in this run (with mixed paired signs at 24 holders); this is the same
instrumented-statement caveat as before and is not a clean statement-level
regression claim. The [tracking-disabled comparison](history-current-key-transaction-key-tracking-off.md)
used a replacement function in disposable databases. It did not reproduce
the slowdown. A [second comparison with tracking disabled](history-transaction-key-plpgsql-product-tracking-off.md)
used the two binaries above and found lower UPDATE medians in all six
comparisons. The size of the full statement effect remains uncertain.
