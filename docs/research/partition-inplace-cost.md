# Runtime cost of paired in-place partitioned updates (#204)

**Verified on PostgreSQL 18.6 through the real debug `vibe` program and the
Application's runtime role.** This measures the runtime difference an
in-place `UPDATE` of a partitioned table carries in own database form 9
(row-trigger pairs, ADR 0050) against form 7 (statement transition-table
pairing). It is separate from the temporary partition-touch trigger cost
measured in [partition-touch-cost.md](partition-touch-cost.md): both arms
here have **no** `vm.capture_touch()` trigger and every sample records zero
`capture_touch` calls.

## What was measured

The probe is [partition-inplace-cost.rs](partition-inplace-cost.rs), run
with the real form 7 binary (`33423fbd6581b2a5a057f7d6365c1724c3336d71`)
and the current form 9 program at commit `358f4ba1`. It used two fresh
platform databases and own databases on one private PostgreSQL 18.6
instance. Each arm's migration made:

- `probe.items (id int PRIMARY KEY, v int NOT NULL) PARTITION BY RANGE (id)`
  with two leaf partitions (`0..128`, `128..300`) and 256 seed rows;
- an explicit `probe.measure(k, turn)` function and runtime grants;
- the harness made `probe.samples` after installation (outside capture) so
  the probe could read its sample result.

The probe checked on both databases that no `vm.capture_touch()` trigger is
present on `probe.items` or its partitions (`0`), that both partition leaves
have `vm.capture_pair()` triggers (`2`), and that the database form is 7 and
9 respectively. `track_functions = all` was set for each own database.

Each sample called `probe.measure(k, turn)` through the real host as Alice
in an ordinary Application operation. Inside that SQL function, the timed
section was one `UPDATE probe.items SET v = v + 1 WHERE id <= k`, using
`clock_timestamp()` around it. Before and after the update the function read
`pg_stat_xact_user_functions` for `vm.capture_pair`, `vm.capture` and
`vm.capture_touch`; it also checked exactly `k` rows were affected. The
probe asserted for every sample that both arms had `pair_calls = k`,
`capture_calls = 1` and `touch_calls = 0`, and that all times were finite
and positive.

There were two warm-up rounds at each size, then 12 measured pairs for each
of `k = 1`, `32`, `256`. Within a pair, the arm measured first alternated by
parity (`form 7 first` on even pairs, `form 9 first` on odd pairs). Three
fresh independent runs were recorded because timing varied across runs;
all raw rows are kept without trimming.

## Results

All times are microseconds. `Δ` is `form 9 - form 7` per paired sample;
positive means form 9 (form-9 row-trigger pairing) was slower. Medians are
over the 12 pairs for each size and run.

| Run | Rows | form 7 median | form 9 median | Δ median | Δ mean | Δ range | Pairs form 9 slower | `capture_pair` time median (f7 → f9) | `capture` time median (f7 → f9) |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| A | 1 | 959.5 | 1,227.0 | +254.0 | +227.3 | −725 to +798 | 11/12 | 58.0 → 160.1 | 798.2 → 966.7 |
| A | 32 | 1,586.0 | 2,443.5 | +1,033.5 | +972.6 | −14 to +1,648 | 11/12 | 213.3 → 594.5 | 1,129.8 → 1,672.1 |
| A | 256 | 5,069.5 | 7,417.5 | +3,206.0 | +4,147.6 | +360 to +8,618 | 12/12 | 1,484.1 → 2,534.6 | 2,614.5 → 4,244.6 |
| B | 1 | 1,022.5 | 1,557.0 | +502.0 | +472.9 | −108 to +1,361 | 10/12 | 61.2 → 204.3 | 850.4 → 1,207.8 |
| B | 32 | 1,222.0 | 2,950.5 | +1,527.5 | +1,596.1 | +129 to +3,052 | 12/12 | 149.3 → 847.5 | 912.0 → 1,825.7 |
| B | 256 | 4,118.0 | 11,763.5 | +8,075.5 | +7,766.8 | +5,742 to +9,520 | 12/12 | 1,134.9 → 4,737.7 | 2,252.7 → 5,920.6 |
| C | 1 | 981.5 | 1,514.5 | +542.5 | +664.7 | −212 to +1,739 | 11/12 | 64.6 → 194.7 | 800.7 → 1,208.6 |
| C | 32 | 1,657.5 | 2,794.0 | +1,330.5 | +1,435.2 | +280 to +2,958 | 12/12 | 244.3 → 729.8 | 1,126.3 → 1,836.7 |
| C | 256 | 4,991.0 | 11,504.0 | +6,435.5 | +5,853.1 | +968 to +11,286 | 12/12 | 1,489.7 → 4,530.2 | 2,587.1 → 5,943.2 |

Raw observations: [run A](partition-inplace-cost-a.csv),
[run B](partition-inplace-cost-b.csv), [run C](partition-inplace-cost-c.csv).
Every row records calls and function times as well as wall time.

## What this says

- In-place updates are slower in form 9 than form 7 in all three runs. The
  paired median increment ranged from **+254 to +542 µs at 1 row**, **+1.03
  to +1.53 ms at 32 rows** (about 32–48 µs per row), and **+3.21 to +8.08
  ms at 256 rows** (about 12.5–31.5 µs per row). Between-run variation was
  substantial (the second and third runs were slower on the same machine),
  so the ranges are reported rather than a single point estimate.
- The extra work is visible in both the row trigger (`capture_pair` time)
  and the statement trigger (`capture` time): form 9 serializes the pair
  through the row trigger and staging table and consumes it in the
  statement trigger, while form 7 skipped the partition-leaf row trigger
  and paired the transition tables directly.
- The temporary partition-touch trigger is not involved: no runtime
  `vm.capture_touch()` trigger is installed in either arm and every sample
  recorded `touch_calls = 0`. The earlier persistent touch-trigger cost
  (~3.5 µs/row, [partition-touch-cost.md](partition-touch-cost.md)) is
  therefore excluded from these numbers.

## Replay

The probe needs `INPLACE_COST_OUT` naming a new CSV file and the form 7
earlier binary cache built by the blackbox harness. From the repository
root:

```bash
cp docs/research/partition-inplace-cost.rs blackbox/tests/partition_inplace_cost.rs
CARGO_BUILD_JOBS=2 VIBE_TEST_THREADS=1 nice -n 19 \
  env INPLACE_COST_OUT=/tmp/partition-inplace-cost.csv \
  scripts/test-capped.sh partition_inplace_cost
rm blackbox/tests/partition_inplace_cost.rs
```

The probe uses `blackbox::history_earlier::with_programs` and
`FORM_SEVEN`; the cached earlier binary is
`target/t62-earlier/vibe-33423fbd6581b2a5a057f7d6365c1724c3336d71`.
