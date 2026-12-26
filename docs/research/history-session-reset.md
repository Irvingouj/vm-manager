# Session reset: keeping function plans only where they pay

2026-12-26 · [Review findings: identity and capture](https://github.com/Irvingouj/vm-manager/issues/59)

An own database's runtime pool now resets a returned connection with a
selective reset: the sequence of `DISCARD ALL` except `DISCARD PLANS`:
`SET SESSION AUTHORIZATION DEFAULT`, `RESET ALL`, `DEALLOCATE ALL`,
`CLOSE ALL`, `UNLISTEN *`, `pg_advisory_unlock_all()`, `DISCARD TEMP`,
`DISCARD SEQUENCES`. Settings, search path, temp tables, prepared
statements, cursors, advisory locks, `LISTEN` and role changes still go;
cached function plans stay.

A shared database's Resource pools keep `DISCARD ALL`. The selective reset
is chosen in `Pool::new` from the pool's source (`Source::OwnDatabase` vs
`Source::Resource`), and `Connection::end_transaction` sends the chosen
statement with `COMMIT` or `ROLLBACK`. Measurements below show the selective
reset pays on own-database writes (`vm.attached` and identity plans) but not
on shared Resource queries, where its extra reset cost is not offset by any
plan-cache saving. Schema changes still invalidate plans through Postgres's
shared cache, as verified under pooled cached-plan tests.

## In-process `vm.attached` measurements (excluding reset cost)

The two arms use the [session cost probe](history-session-cost/) and the real
debug program on disposable own databases, under the probe's capped scope
(`CARGO_BUILD_JOBS=1`, `VIBE_TEST_THREADS=1`, `nice -n 19`). The only
difference between the runs is the reset query after `COMMIT`/`ROLLBACK`.
Raw samples: [selective](history-session-reset-selective.csv) and
[discard](history-session-reset-discard.csv).

Median inclusive `vm.attached` time, in microseconds; each transaction runs
three single-row UPDATEs, and call 1/2/3 are those verifications:

| Extra holders | Condition | Reset | Call 1 | Call 2 | Call 3 |
|---:|---|---|---:|---:|---:|
| 0 | same backend | `DISCARD ALL` | 95.5 | 28.6 | 22.8 |
| 0 | same backend | selective reset | 41.2 | 23.8 | 19.8 |
| 24 | same backend | `DISCARD ALL` | 112.5 | 31.7 | 26.9 |
| 24 | same backend | selective reset | 56.4 | 27.1 | 25.0 |
| 0 | fresh backend | `DISCARD ALL` | 387.8 | 41.0 | 35.1 |
| 0 | fresh backend | selective reset | 392.1 | 41.5 | 35.9 |
| 24 | fresh backend | `DISCARD ALL` | 393.8 | 41.9 | 36.5 |
| 24 | fresh backend | selective reset | 396.0 | 43.3 | 37.1 |

The first call on a reused backend, which was the expensive `DISCARD PLANS`
path, fell from 95.5/112.5 µs to 41.2/56.4 µs (57%/50% lower). Later calls
also fell slightly. Fresh backends are unchanged: their cost is backend
startup, not re-planning. These numbers measure only the function call and
exclude the reset statement, network and HTTP/server work; the end-to-end
measurement below includes them.

**Still above the 30 µs budget.** The first verification on a reused backend
and every cold-backend verification remain above the
[Milestone 1](https://github.com/Irvingouj/vm-manager/issues/22) target of
about 30 µs per changed row. The remaining first-call difference is not a
plan reset; it is the per-transaction first call and our test environment.

## End-to-end comparison, including reset and server work

`docs/research/history-session-reset-probe.rs` drives the real debug `vibe`
binary through HTTP on a post-`#203` tree. Two experimental binaries were
built from the same commit, differing only in whether every pool used the
selective reset or `DISCARD ALL`, so each arm measured the same product code
with only the reset query changed. Each arm ran three times in interleaved
order (`selective s1`, `discard d1`, `discard d2`, `selective s2`,
`selective s3`, `discard d3`), on a private Postgres 18.6 under capped scope
(`CARGO_BUILD_JOBS=1`, `VIBE_TEST_THREADS=1`, `nice -n 19`).

Kinds (all use the same own read/write pool or shared Resource read/write
pool respectively):

- `own_query`: `query` of `SELECT pg_backend_pid()` on the own database.
- `own_execute`: single-row captured UPDATE on the own database (exercises
  identity attachment and Change history).
- `shared_query`: `query` of `SELECT pg_backend_pid()` on the shared Resource.
- `shared_execute`: single-row UPDATE with `RETURNING pg_backend_pid()` on the
  shared Resource's write login.

Each run made 3 warmup and 60 measured single-operation HTTP requests per
kind, followed by 1 warmup and 8 measured bursts of 64 sequential operations
in one HTTP request per kind. Every answer carried its backend PID and the
probe failed unless one backend was reused for all operations of a kind.
`SINGLE` is full per-request wall time including HTTP, one transaction, one
reset and the next pool reuse; `BURST` is wall time per 64 operations in one
HTTP request divided by 64, including each operation's transaction and
server-side reset work but amortizing the HTTP framing. Raw rows:
[selective](history-session-reset-e2e-selective.csv) and
[discard](history-session-reset-e2e-discard.csv).

Medians over the three runs (single-request medians in ms; bursts in
ms/operation and operations/s; run medians in brackets):

| Kind | Reset | Single median | Single run medians | Burst median | Burst ops/s | Burst run medians |
|---|---|---:|---|---:|---:|---|
| `own_query` | selective | 11.75 | 10.80 / 12.42 / 12.87 | 1.95 | 513 | 1.75 / 3.48 / 1.58 |
| `own_query` | `DISCARD ALL` | 11.48 | 11.94 / 12.37 / 10.44 | 3.10 | 323 | 1.85 / 3.10 / 3.26 |
| `own_execute` | selective | 11.68 | 11.22 / 11.38 / 14.28 | 2.68 | 374 | 2.61 / 2.75 / 2.93 |
| `own_execute` | `DISCARD ALL` | 13.08 | 12.29 / 13.29 / 14.13 | 4.32 | 232 | 4.81 / 4.28 / 3.81 |
| `shared_query` | selective | 11.94 | 11.88 / 13.33 / 10.24 | 1.87 | 534 | 2.02 / 1.77 / 1.97 |
| `shared_query` | `DISCARD ALL` | 11.33 | 12.18 / 11.08 / 11.47 | 1.85 | 540 | 1.48 / 1.83 / 2.68 |
| `shared_execute` | selective | 12.94 | 13.63 / 11.70 / 13.13 | 2.45 | 408 | 3.13 / 2.17 / 2.09 |
| `shared_execute` | `DISCARD ALL` | 11.99 | 12.51 / 11.23 / 12.65 | 1.61 | 623 | 1.58 / 1.63 / 1.59 |

The direct reset tail was also timed on one Postgres connection, alternating
the two statements for 400 pairs after `BEGIN; SELECT 1; COMMIT`: median
selective reset 47 µs vs `DISCARD ALL` 29 µs (all 400 paired differences
positive; +18 µs). Raw rows: [tail](history-session-reset-tail.csv). The
selective reset is therefore itself slower than one `DISCARD ALL` statement;
the extra cost must be recovered by retained plans.

What the comparison shows under these conditions:

- **Own writes gain clearly.** `own_execute` is faster with selective reset
  in both the full HTTP median (11.68 vs 13.08 ms) and every burst run
  (2.61/2.75/2.93 vs 4.81/4.28/3.81 ms/operation), consistent with keeping
  the cached plans of `vm.attached()`/identity helpers.
- **Shared queries show no benefit.** Shared query is essentially tied in
  bursts (1.87 vs 1.85 ms/operation) and slower with selective reset in the
  aggregate single-request median (11.94 vs 11.33 ms). Shared execute is
  slower with selective reset in both (12.94 vs 11.99 ms; burst 2.45 vs
  1.61 ms/operation, every run). There is no measured benefit on shared
  Resource pools, so they keep `DISCARD ALL`.
- **Own queries are not independently resolved by end-to-end timing.**
  Their single-request medians overlap (11.75 vs 11.48 ms) and burst runs
  vary widely (selective 1.75/3.48/1.58 vs discard 1.85/3.10/3.26
  ms/operation), although the aggregate burst median favors selective. Own
  reads and writes share one runtime pool and the same host identity setup;
  the proven saving is on own-database identity/capture plans, so the pool's
  reset stays selective rather than changing between reads and writes.

## Pooled isolation under cached plans

`blackbox/tests/session_reset.rs` exercises real HTTP operations on reused
backends (it checks one PID per pool) with both reset strategies:

- **Shared Resource pools use `DISCARD ALL`.** After one User's operation
  changes session-level `search_path` and a leftover custom setting and warms
  a PL/pgSQL function plan, the next User on the same backend sees the
  default search path plan and empty setting; replacing a function
  definition and renaming a table column are observed by the next operation
  (including a `42703` error for the stale column reference), and the server
  log counts `DISCARD ALL` for both read and write pools.
- **Own runtime pools clear session state while preserving plans.** On the
  same reused runtime backend, a search-path/setting-dirtying operation is
  followed by a clean next User, who sees no leftover state; PL/pgSQL
  identity calls return the current User and actor (user vs application),
  captured writes record the right `user_id`, and after a later Version
  replaces a function and renames a column the same backend sees the new
  function and a `42703` for the old column. The server log shows the
  selective reset sequence and no `DISCARD ALL`/`DISCARD PLANS` on that
  runtime role.

The behavior rests on Postgres's invalidation of cached plans when settings,
roles, search path, function definitions or table definitions change; the
tests verify it on the real program rather than assuming it. A connection
whose reset cannot be shown complete is still closed, never reused.

## Limits

- **Host and scope:** one Linux host, one Postgres 18.6 binary, a debug
  build, one client at a time, `nice -n 19` with `CARGO_BUILD_JOBS=1`.
  Measurements were taken while other work loaded the host; wall time varied
  substantially between runs, so the medians are observations, not
  production latency or a statistically precise estimate.
- **What the arms measure:** the two experimental binaries compare reset
  choices globally on the same post-`#203` code; the product now applies
  selective reset only to own pools and `DISCARD ALL` to shared pools.
  `SINGLE` includes client HTTP and server work; `BURST` amortizes HTTP
  framing across 64 operations in one request (so it excludes per-operation
  network round trips but includes every transaction and reset statement).
  The old `vm.attached` table excludes reset and network/server work. The
  direct tail measures one local connection and excludes HTTP/server work.
- **Coverage:** only same-backend reuse was measured here (the earlier
  `history-session-cost` study measured fresh backends for `vm.attached`);
  no fresh-backend end-to-end latency, concurrent pools, networked server,
  TLS, other Postgres versions or hardware were measured. Own-query
  end-to-end gain is below the host noise, as stated above.
- **Secrets:** raw files hold timings, PIDs, run names, kinds and counts
  only; no credentials, keys, identity values or SQL results are recorded.

## Verification

Passed with the scoped reset on the final branch: `session_reset` (2),
`boundary_session_state` (2), `boundary_roles` (2),
`own_database_like_shared` (7), `structure_sql` (18), `structure_http` (37),
`structure_log` (14), `structure_states` (8), `structure_classes` (31),
`structure_rig` (12), `executor::` (9), `own_db::tests` (5),
`api::routes_tests` (23), `cargo fmt --all --check`, and workspace Clippy
with warnings denied. No schema, contract or permission changes beyond the
documented pool reset choice.
