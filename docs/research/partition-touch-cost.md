# Partition-touch trigger cost on ordinary writes

2026-12-26 · [Review findings: identity and capture](https://github.com/Irvingouj/vm-manager/issues/59)

**Verified on PostgreSQL 18.6 and the real debug `vibe` program.** Before
making the partition-touch trigger migration-scoped, a paired controlled
workload measured its incremental cost on normal Application UPDATEs through
the runtime role. Raw observations are in [partition-touch-cost.csv](partition-touch-cost.csv).

## What was measured

The probe is [partition-touch-cost.rs](partition-touch-cost.rs), run at commit
`7dc8adfe` where the touch trigger was still installed permanently on
partitioned roots and cloned to their partitions.

A fresh disposable own database and private PostgreSQL 18.6 were made by
`Own::start` / `Own::install`. The migration created two identical range
partitioned tables in `probe`:

- `probe.with_touch` and `probe.plain`, each with two partitions and 256 seed
  rows (`id` 1..256);
- both kept all ordinary Change history capture triggers; only the root
  `vm.capture_touch()` trigger (and its two partition clones) was dropped from
  `probe.plain` as superuser. The probe checked `probe.with_touch` had 3 touch
  triggers and `probe.plain` had 0, and checked both arms had identical
  `capture`/`capture_pair` call counts for every sample.

The database had `track_functions = 'all'`. Each sample called
`probe.measure(k, turn)` through the host as the runtime role in an ordinary
Application operation. The function:

1. ran `UPDATE ... SET v = v + 1 WHERE id <= k` against both tables in an
   order alternating by pair parity (`with_touch` first on even pairs,
   `plain` first on odd pairs);
2. timed each UPDATE with `clock_timestamp()`, checked exactly `k` rows were
   updated, and read the deltas of `pg_stat_xact_user_functions` for
   `vm.capture_touch()` and the fixed capture functions;
3. stored one JSON sample row, checked by the probe: `capture_touch` calls
   were exactly `k` for `with_touch` and `0` for `plain`, capture-function
   calls were equal between arms, and all times were finite and positive.

There were 3 warm-up pairs, then 12 measured pairs (`turn` 0..11) for each of
`k = 1`, `32`, `256`, interleaved across sizes. There were no extra lock
holders or concurrent workloads; times include the real HTTP operation's
runtime-role transaction and capture work, and are not production latency.
The raw CSV has all 36 paired rows.

## Result

All times below are microseconds. `Δ` is the median paired difference
(`with_touch - plain`); negative means touch armed was faster. Medians include
every pair, with no outlier removal.

| Rows | Pairs | `with_touch` median | `plain` median | Median Δ | Mean Δ | Range of Δ | Pairs with touch faster | `capture_touch` time median | Touch calls / capture calls |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|
| 1 | 12 | 814.5 | 761.5 | +75.0 | +52.3 | −216 to +335 | 6/12 | 43.8 | 1 / 2 both |
| 32 | 12 | 1,211.5 | 1,069.5 | +102.0 | +103.9 | −173 to +364 | 6/12 | 129.3 | 32 / 33 both |
| 256 | 12 | 3,924.0 | 3,148.0 | +906.5 | +1,203.5 | −618 to +6,218 | 1/12 | 730.3 | 256 / 257 both |

- At 256 rows the touch-armed UPDATE was slower in 11 of 12 pairs; the median
  paired increment was **906.5 µs, about 3.5 µs per row**. The `capture_touch`
  function's own inclusive time median was 730.3 µs; the rest is trigger
  dispatch and measurement outside that function.
- At 1 and 32 rows the median paired differences were +75 µs and +102 µs
  (about 3.2 µs/row at 32), though order effects moved individual deltas on
  both sides. The 256-row pair 8 (`with_first`) had a +6,218 µs outlier; it is
  retained in the raw data and the median is reported without trimming.
- The fixed capture call counts matched in every pair (2, 33 and 257 calls per
  sample, including the statement and row event captures), so the controlled
  difference is the added touch trigger.

## Change made

The persistent trigger was costing extra work on ordinary Application writes.
Commit `6df7e26b` makes the touch trigger temporary: `vm.rewrite_begin`
installs it on partitioned roots (Postgres clones it to existing and future
partitions) only inside a Version's migration transaction, and
`vm.rewrite_done(..., true)` drops it before commit; rollback drops it with the
transaction. Form 8 upgrades and completed Versions leave no `vm.capture_touch`
trigger (`history_capture` and `history_form_seven` assert this from the
catalog). Thus the normal Application path has no touch trigger at all; the
measured cost above now applies only while a migration transaction is running,
where the trigger is needed to observe row changes before capture is installed.
Migration-time touch cost was not separately timed in this experiment.

## Replay

At commit `7dc8adfe` (the persistent-trigger code measured here), copy the
source into a temporary blackbox test and run it with grouped, capped,
single-thread execution; remove the temporary test after:

```bash
cp docs/research/partition-touch-cost.rs blackbox/tests/partition_touch_cost.rs
CARGO_BUILD_JOBS=2 VIBE_TEST_THREADS=1 nice -n 19 \
  env TOUCH_COST_OUT=/tmp/partition-touch-cost.csv \
  scripts/test-capped.sh partition_touch_cost
rm blackbox/tests/partition_touch_cost.rs
```

The probe creates or replaces the named CSV file. It requires the persistent
touch trigger to be present as in `7dc8adfe`; on current commits the trigger is
migration-scoped, so check the catalog in the permanent migration tests
instead of expecting it outside a migration.
