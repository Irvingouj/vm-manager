# Identity and Change history capture: cost of an UPDATE

**Verified on `548285b56ec4d07880e91e825285e0146f244a87`, Postgres 18.6.**
[Spec: Milestone 1](https://github.com/Irvingouj/vm-manager/issues/22) says “Verifying identity in the Change history costs about 30 microseconds per changed row; bulk writes need it done once per statement.” In all 96 instrumented UPDATEs, `vm.capture` called `vm.attached` once, with one nested `vm.transaction_key` call. **The one-row verification alone exceeded 30 µs** (median 298–948 µs across the four conditions). At 32 rows verification averaged 9.6–13.7 µs per row and at 256 rows 1.2–1.7 µs. The full capture increment exceeded 30 µs per row at 1 and 32 rows, and fell below it at 256. These measurements leave the single-row cost item open.

## Verified: two serial runs

Primary evidence: [first log](history-capture-cost-first.log) and [repeat](history-capture-cost.log), both from [this test](history-capture-cost.rs). All times below are µs. A and B denote the first run and repeat. Each started a fresh rig, warmed it with three ordinary writes, measured with no extra sessions, then opened 24 more connections one by one. Each held 16 distinct transaction advisory locks and stayed idle in its transaction. There was one foreground request at a time. The total lock counts are snapshots before and after each phase; the 384 advisory locks plus 24 virtual transactions are the controlled addition. The measuring session, program and Postgres can hold other locks during a sample.

### Per operation and per changed row

`Own::one` ran a single ordinary `UPDATE items SET v=v+1 WHERE id BETWEEN 1 AND k` as Alice through the fixture Application and real debug `vibe`. Wall time includes the HTTP request, execution, database work and reply. In a separate request through the same path, a test function timed two UPDATEs with `clock_timestamp()`, alternating order. One updated the Application's table with capture, the other a copy with the same primary key and rows in a separate test schema without triggers. Both had 256 rows of two integers, changed `v` for `id<=k` and checked the count. A matching untimed control write kept the copy up to date after each ordinary request.

For each size, medians of turns 1–7 (turn 0 warm-up). Δ is the median of paired captured minus plain UPDATE times. It includes the trigger, verification and outbox insert, excluding setup, commit and later copying to the platform database. `attached` and its nested `key` are inclusive Postgres function times during the pair; **do not add them**. The log's numeric lines are turn, rows, ordinary wall time, captured time, plain time, then `function:calls:µs` differences from `pg_stat_xact_user_functions` with `track_functions=all` on the own database. The initial key request precedes this interval; the commit check follows it.

| Run | Extra | Rows | Wall | Δ | Δ/row | attached | nested key | attached/row |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| A | 0 | 1 | 45341 | 3879 | 3879 | 948 | 551 | 948 |
| A | 0 | 32 | 56104 | 6213 | 194.2 | 438 | 247 | 13.7 |
| A | 0 | 256 | 99332 | 4262 | 16.6 | 406 | 238 | 1.6 |
| A | 24 | 1 | 20339 | 1373 | 1373 | 433 | 317 | 433 |
| A | 24 | 32 | 22789 | 1624 | 50.8 | 431 | 315 | 13.5 |
| A | 24 | 256 | 23419 | 3294 | 12.9 | 421 | 299 | 1.6 |
| B | 0 | 1 | 19463 | 1294 | 1294 | 298 | 182 | 298 |
| B | 0 | 32 | 19272 | 1475 | 46.1 | 308 | 192 | 9.6 |
| B | 0 | 256 | 22259 | 3129 | 12.2 | 296 | 183 | 1.2 |
| B | 24 | 1 | 20518 | 1400 | 1400 | 458 | 343 | 458 |
| B | 24 | 32 | 20561 | 1561 | 48.8 | 432 | 321 | 13.5 |
| B | 24 | 256 | 24606 | 3193 | 12.5 | 438 | 316 | 1.7 |

In B, `(Δ256 − Δ1)/255` gives about 7.2 and 7.0 µs per additional row. That estimate excludes most fixed statement work and depends on the control matching the captured table's physical costs. A's unloaded timings were especially variable; even the median Δ at 32 exceeded that at 256.

### Both lock reads and the extra exchange

**Read from source.** [Executor wire protocol](../../crates/vibe/src/executor/wire.rs) requests `vm.transaction_key()` with the initial settings, waits, sends `set_config('vm.ctx', $1, true)` with the statement, and includes `vm.before_commit()` in the commit flight. [Own database schema](../../crates/vibe/src/own_db_schema.sql): both functions read `pg_locks`. Verification calls the key function again. Thus a successful ordinary single-statement write here has three such reads, including the one inside capture. [Postgres 18: pg_locks](https://www.postgresql.org/docs/18/view-pg-locks.html) describes the cluster-wide snapshot and lock manager access; [function statistics](https://www.postgresql.org/docs/18/monitoring-stats.html) describes inclusive timing.

**Verified, isolated SQL measurements.** On the rig's existing superuser connection, median of five means of 50 server-side `PERFORM`s each after one warm-up call per batch. These are entire functions including their lock queries. `set_config` used 192 dummy characters. No identity material was inspected.

| Run | Extra | Locks start/end | PERFORM 1 | transaction_key | before_commit | set_config |
|---|---:|---:|---:|---:|---:|---:|
| A | 0 | 2/2 | 0.90 | 146.42 | 205.48 | 5.10 |
| A | 24 | 410/413 | 0.80 | 139.46 | 254.66 | 1.06 |
| B | 0 | 7/10 | 0.64 | 59.00 | 57.82 | 0.92 |
| B | 24 | 410/418 | 1.56 | 124.56 | 146.84 | 1.00 |

**Verified proxy for attachment and round trip.** Same session, one open transaction, local TCP simple queries via [Sql::batch](../../blackbox/src/sql.rs). Each turn rotates the order of five cases, 25 repetitions each. Medians of turns 1–5 after discarding turn 0. Baseline is `SELECT 1`; key is the real key SELECT; attach sets a dummy local context then runs `SELECT 1` in one message. Joined sends key and attach together; split waits for key first. Extra exchange and attachment overhead are medians of within-turn differences (split − joined and split − baseline). Joined is a timing control only. Real attachment depends on the returned key.

| Run | Extra | Baseline | Key | Attach | Joined | Split | Extra exchange | Attachment overhead |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| A | 0 | 51 | 299 | 68 | 294 | 361 | 44 | 275 |
| A | 24 | 48 | 427 | 53 | 480 | 524 | 34 | 373 |
| B | 0 | 17 | 89 | 23 | 95 | 111 | 16 | 94 |
| B | 24 | 20 | 298 | 28 | 315 | 459 | 174 | 442 |

**Unverified:** isolated host-side identity construction, exact extended-protocol overhead, production latency, contention with active writers, other Postgres versions, wide rows and migrations. The proxy omits the host's identity construction and other initial settings. The actual operation includes them. Scheduling noise, statistics collection, warm caches and fixed phase order limit comparisons. For example B's loaded baseline batches ranged from 17 to 318 µs. The two runs do not establish a per-lock slope or a reliable speedup from any proposed change.

## Verified: ordinary row pairing and read-write transaction ids

[Row pairing, virtual id](history-capture-pairs.log) is `6311b3e3`. [Row pairing, xid8](history-capture-xid.log) changes the read-write transaction key to the top-level transaction id. Same rig and medians as above; to repeat either measurement use the corresponding checkout, include `capture_pair` and `capture_guard` in the `funcname IN` list and change the output filename in the replay source. Each measurement ran separately, first without extra connections, then with the same 24 idle lock holders. Times are µs. `attached` includes `transaction_key`; Δ includes both, the row trigger and the outbox. `Wall` is a separate end-to-end sample.

| Extra | Rows | attached virtual → xid8 | nested key virtual → xid8 | Δ/row virtual → xid8 | Wall virtual → xid8 |
|---:|---:|---:|---:|---:|---:|
| 0 | 1 | 269.6 → 115.1 | 173.5 → 17.6 | 1528 → 1340 | 14470 → 13032 |
| 0 | 32 | 265.1 → 110.4 | 163.6 → 16.7 | 93.0 → 88.3 | 16614 → 16788 |
| 0 | 256 | 272.1 → 113.1 | 173.3 → 17.5 | 53.3 → 52.6 | 26964 → 27867 |
| 24 | 1 | 411.9 → 87.1 | 310.3 → 14.0 | 1702 → 1001 | 15430 → 14784 |
| 24 | 32 | 386.0 → 80.6 | 287.7 → 13.5 | 97.6 → 59.1 | 15109 → 16923 |
| 24 | 256 | 402.4 → 86.3 | 302.1 → 14.2 | 53.9 → 32.6 | 28185 → 26523 |

The isolated read-write key fell from 107.16 to 8.06 µs without extra sessions and from 118.60 to 5.42 µs with them. `before_commit` retained its lock check (105.62 → 105.26 and 164.60 → 146.66). The isolated loop reuses one transaction so it excludes most first-allocation cost. Each measured UPDATE verified once; with xid8 this was 2.5–3.5 µs per row at 32 and 0.34–0.44 at 256. **Single-row verification remains above 30 µs.** Keep the change for the consistently lower verification cost. The wall measurements show no consistent end-to-end improvement. Scheduling and other host activity varied; even the unchanged per-row cast check was faster in the last loaded phase.

Correct pairing has a separate cost. At 256 rows the previous transition-order baseline B added about 12 µs per row. The new row trigger including the cast guard alone took 9,138 µs per 256 rows without extra connections and 5,671 µs with them in the xid8 run. The guard ran 257 times, once before each conversion of a pair and once in the statement trigger. A user trigger can run between rows. Omitting the guard there would require another way to ensure privileged conversion runs no Application code.

## Migration probes: partition discovery inside one statement

**Verified** on `a0a6cf9b` through a fixture Application. Each run started from `CREATE TABLE parts (id int PRIMARY KEY, v int) PARTITION BY RANGE (id); CREATE TABLE low PARTITION OF parts FOR VALUES FROM (0) TO (10); INSERT INTO parts VALUES (1,7);` in the first Version. Each later Version below was accepted (201).

```sql
DO $$ BEGIN
  CREATE TABLE high PARTITION OF parts FOR VALUES FROM (20) TO (30);
  UPDATE parts SET id = 21 WHERE id = 1;
  UPDATE high SET v = 8 WHERE id = 21;
END $$;
```

The row ended at `(21,8)`. History under `parts` had the update from `(1,7)` to `(21,7)` followed by an **insert** of `(21,8)`. The direct update was lost. In a fresh run, replacing both updates by `INSERT INTO parts VALUES (21,7);` yielded two identical inserts with different history ids for one row.

**Read from source:** [migration statement processing](../../crates/vibe/src/own_db/migrate.rs) sees the completed block. [Partition discovery](../../crates/vibe/src/own_db_schema.sql) can inspect the final leaf and the parent capture can see changes through the parent. Neither can reconstruct all intermediate writes through a newly created leaf. For example, two direct updates that return a row to its original value and no updates can leave the same final image. Deduplicating identical images cannot recover this information. [Postgres event triggers](https://www.postgresql.org/docs/18/sql-createeventtrigger.html) require superuser rights. We have not granted them or restricted migration syntax. [Decision pending](https://github.com/Irvingouj/vm-manager/issues/197).

**Verified after correction:** [the permanent tests](../../blackbox/tests/history_capture.rs) failed with an extra insert for both a parent insert and a parent move in the creating block. They pass after limiting the new attachment-only reading to a standalone `ALTER TABLE … ATTACH PARTITION` identified during [statement parsing](../../crates/vibe/src/migration_text.rs). Both standalone populated attachment tests still pass. The existing rewrite path is separate. This correction removes the extra entries in those tests; it cannot observe a direct leaf update inside the block. A populated attachment inside dynamic SQL also lacks the standalone guarantee.

**Read from source, partition pairing:** [Postgres documents](https://www.postgresql.org/docs/18/trigger-definition.html) a move as a row delete and insert with no row-level `AFTER UPDATE` event. A `BEFORE UPDATE` trigger sees a proposed row; later triggers can change it. [Transition relations](https://www.postgresql.org/docs/18/sql-createtrigger.html) expose sets of before and after images with no documented matching position. For two keyless rows whose values all change, the same two sets permit two different pairings. The existing partition path still joins by row number. Passing examples cannot establish its correctness. No new Application column or restriction on triggers was introduced.

## Replay from the repository root

The test writes `docs/research/history-capture-cost.log` on success; preserve a previous run separately if needed. Run once per fresh test process. The temporary test file must be absent beforehand.

```bash
set -eu
test ! -e blackbox/tests/history_capture_cost.rs
cp docs/research/history-capture-cost.rs blackbox/tests/history_capture_cost.rs
trap 'rm -f blackbox/tests/history_capture_cost.rs' EXIT
CARGO_BUILD_JOBS=2 VIBE_TEST_THREADS=1 nice -n 18 scripts/test-capped.sh history_capture_cost
```
