# Keeping function plans when a connection returns to its pool

2026-12-26 · [Review findings: identity and capture](https://github.com/Irvingouj/vm-manager/issues/59)

`Connection::end_transaction` now resets a connection with the sequence of
`DISCARD ALL` except `DISCARD PLANS`: `SET SESSION AUTHORIZATION DEFAULT`,
`RESET ALL`, `DEALLOCATE ALL`, `CLOSE ALL`, `UNLISTEN *`,
`pg_advisory_unlock_all()`, `DISCARD TEMP`, `DISCARD SEQUENCES`. Settings,
search path, temp tables, prepared statements, cursors, advisory locks,
`LISTEN` and role changes still go; cached function plans stay. Schema
changes still invalidate plans through Postgres's shared invalidation.

## Measurements on Postgres 18.6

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
startup, not re-planning.

**Still above the 30 µs budget.** The first verification on a reused backend
and every cold-backend verification remain above the
[Milestone 1](https://github.com/Irvingouj/vm-manager/issues/22) target of
about 30 µs per changed row. The remaining first-call difference is not a
plan reset; it is the per-transaction first call and our test environment.
This change is kept because it removes the `DISCARD PLANS` penalty without
changing session cleanup.

## Verification

Boundary tests pass with the selective reset: `boundary_session_state` (2),
`own_database_like_shared` (7), `boundary_roles` (2), `tx_raw_server_log` (2),
`identity_server_log` (1), `history_transaction_id` (4), `structure_sql`
(18), and workspace Clippy/format. No schema, contract, or permission
changes are needed.
