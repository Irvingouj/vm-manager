# Checking casts during Change history capture

2026-12-24 · [Review findings: identity and capture](https://github.com/Irvingouj/vm-manager/issues/59)

**Verified on Postgres 18.6.** Checking for candidate casts first saved
3.45 ms on the median paired database UPDATE of 256 rows. The HTTP
timings varied too much to claim a consistent improvement. Single-row
identity verification still took about 124 µs in both cases, above the
[Milestone 1](https://github.com/Irvingouj/vm-manager/issues/22) target
of about 30 µs.

## What changed in the experiment

**Read from source.** In [the baseline schema at cc772fea](https://github.com/Irvingouj/vm-manager/blob/cc772fea/crates/vibe/src/own_db_schema.sql),
`vm.capture_guard()` joins `pg_cast`, `pg_proc` and `pg_language` to
refuse a cast to JSON that could run Application code during capture.
For arm B we inserted this check at the start of the same function:

```sql
IF NOT EXISTS (SELECT FROM pg_catalog.pg_cast c
                WHERE c.casttarget IN ('pg_catalog.json'::pg_catalog.regtype,
                                       'pg_catalog.jsonb'::pg_catalog.regtype)
                  AND c.castsource >= 16384) THEN
    RETURN;
END IF;
```

Any candidate still leads to the original check. No result is cached
between rows. The function's owner, attributes and search path stayed
the same. We changed only this function in a disposable own database.

**Verified separately.** With no candidates the preliminary query used
an index-only scan on `pg_cast_source_target_index`. The baseline scanned
`pg_cast` sequentially. In an isolated 257-call batch, excluding the first
call, median time per subsequent call fell from 17.16 to 3.85 µs.
A second run with a different order seed measured 17.30 and 3.82 µs.
Both arms refused the test casts to `json` and `jsonb` with `VM003`
without invoking them. A permitted internal cast alone passed; adding
a refused cast caused both arms to refuse until it was dropped.

## Real HTTP writes

**Verified from [48 samples](history-guard-cost.csv).** We adapted the
[capture cost probe](history-capture-cost.rs) to run the debug program
at `cc772fea` with one CPU quota, a 4 GiB limit and no extra lock holders.
After three one-row warm-up writes, we ran eight pairs per size, four
in each order. The CSV records the order and measurements in µs.

Each sample used two HTTP requests as Alice. The first timed an UPDATE
of `items` followed by the same UPDATE on a synchronized copy without
triggers, using `clock_timestamp()`. We read the deltas of
[`pg_stat_xact_user_functions`](https://www.postgresql.org/docs/18/monitoring-stats.html)
with `track_functions=all`. The second request timed an ordinary write
from the caller. The two measurements cover different requests. Function
times include nested work and must not be added to the UPDATE time.

| Rows | Measurement (µs) | A median | B median | Median paired B − A | Pairs faster with B |
|---:|---|---:|---:|---:|---:|
| 1 | Guard total | 221 | 102 | −102 | 8/8 |
| 1 | Database UPDATE | 1,438 | 1,277 | −53 | 5/8 |
| 1 | HTTP | 17,797 | 17,457 | −480 | 5/8 |
| 32 | Guard total | 965 | 223 | −643 | 8/8 |
| 32 | Database UPDATE | 3,313 | 2,263 | −500 | 8/8 |
| 32 | HTTP | 20,221 | 19,933 | −416 | 5/8 |
| 256 | Guard total | 4,769 | 1,302 | −3,412 | 8/8 |
| 256 | Database UPDATE | 14,749 | 11,246 | −3,453 | 7/8 |
| 256 | HTTP | 31,354 | 32,426 | −4,517 | 6/8 |

At 256 rows the HTTP median rose even though six paired differences
favoured B. The paired column takes the median after subtracting within
each pair. The database control's median paired difference was only 3 µs.

**Verified.** For `k` rows every probe recorded `k + 1` guard calls,
`k` row captures and one call each to `capture`, `attached` and
`transaction_key`. Each sample added `2k` Change history rows. We checked
the sum of changed values and the old and new values of the last two
changes to row 1. The final count including warm-up was 9,251.

**Not verified.** Production latency, concurrent writes, the cost with
many candidate casts and the cost of upgrading an existing installation
were outside this comparison.
