# Reading one row of a million changes

**Verified locally, 2026-12-24.** [The black-box test](../../blackbox/tests/history_million.rs)
installed an Application with `public.items(id integer PRIMARY KEY)` and loaded
one million inserts for distinct keys directly into the platform database's
`change_history`. This isolates reading from capture and shipment. After
`ANALYZE`, the table and its indexes occupied 301 MB in each run.

| Run | Load and analyze | One HTTP read | Row index scans | Index entries read | Sequential scans |
| --- | ---: | ---: | ---: | ---: | ---: |
| Before the SDK and key conversion fixes | 5.93 s | 64.64 ms | 1 | 1 | 0 |
| After the fixes | 6.19 s | 69.19 ms | 1 | 1 | 0 |

The timer surrounds the [HTTP request and response check](../../blackbox/src/history_reading.rs)
for `history` as a User, with key `{"id":413017}`. The host returned only
change `413017` with the expected row. The counts are differences in
`pg_stat_user_indexes` and `pg_stat_user_tables` across that request, with
no other requests or writes. `change_history_row` supplied the one entry.
`change_history_structure` was also scanned once and returned none. The
test waits separately for Postgres to publish its counters.

These are two individual observations on fresh local installations. Sustained
throughput, cold disk latency and concurrent reads were **not measured**.

## Reproduce

```sh
nice -n 18 env CARGO_BUILD_JOBS=2 VIBE_TEST_THREADS=1 RUST_TEST_NOCAPTURE=1 \
  scripts/test-capped.sh history_million
```

The test ran in a 6 GiB scope with swap disabled. The loader uses 40 batches
of 25,000 rows, disables parallel query for its session, checks elapsed time
before each batch (90 seconds) and relation size after each batch (768 MiB).
