# Can an Application isolate plan invalidation during identity verification?

**Verified: the statement check refused `DISCARD PLANS` in a write
transaction.** This stops the proposed paired experiment for
[Review findings: identity and capture](https://github.com/Irvingouj/vm-manager/issues/59).
The [earlier observations](history-capture-repeat.md) establish a difference
between consecutive executions. Its cause remains unknown.

## Preflight

[Source](history-capture-plans.rs) · [Raw result](history-capture-plans.log) ·
[Replay script](history-capture-plans.sh)

**Verified** on `011899fe5f88f611cb31e80f0495ccbab9870ddf` with private
Postgres 18.6. Alice made one request through the
[transaction fixture](../../blackbox/fixtures/transactions.js) and the real
debug `vibe`. The Application opened a write transaction on its own database
as the User. Three `execute` calls used that same transaction:

1. Counting the rows of `vm.identity()` returned 1.
2. `DISCARD PLANS` returned `error.kind = statement` and
   `error.reason = kind-not-allowed`.
3. Counting the rows of `vm.identity()` again returned 1.

Commit succeeded. The controls show that the transaction was usable on both
sides of the refusal. The result file records only the server version number,
outcome categories and counts. A passing replay means the controls passed
and the command had a recognized outcome; check the `plans` line for which.

**Read from source.** PostgreSQL 18.6 [implements both `DISCARD PLANS` and
`DISCARD ALL`](https://github.com/postgres/postgres/blob/REL_18_6/src/backend/commands/discard.c)
with a call to `ResetPlanCache()`. Only `ALL` has the transaction-block
restriction there. The [platform check](../../crates/vibe/src/check.rs)
admits only SELECT, INSERT, UPDATE and DELETE statement kinds. The
[transaction contract](../../blackbox/CONTRACT.md#L780) applies that check
to each operation. The refusal occurs before sending the command to Postgres.
The [executor](../../crates/vibe/src/executor/wire.rs#L953) still performs
its usual cleanup at transaction end.

## Consequence for measurement

**Not measured.** A was the first UPDATE in a transaction, B a warm UPDATE
and C a warm UPDATE after explicit plan invalidation in the same transaction.
The required intervention for C was unavailable. Treating a refused call as
C would measure the effect of a refusal. A separate connection would discard
its own plans. No wrapper or privileged substitute was used.

The preflight used zero experimental UPDATEs. S0 (wall time), S1 (function
statistics) and S2 (planning statistics) did not run. No extension was
preloaded. There is no C−B estimate or measurement of planning time.
An outside observer reading cumulative counters only before and after this
request would see a request-wide interval, with no individual UPDATE
boundaries. The harness connection here only read the server version.

## Replay

From the repository root with user systemd and the normal black-box build
prerequisites (including [libclang setup](history-capture-repeat.md#replay)
if needed):

```bash
bash docs/research/history-capture-plans.sh
```

The script temporarily copies the probe into `blackbox/tests`, runs one
test at nice 18 with one Cargo job, one test thread and a 6 GiB scope,
then removes the copy. A successful run replaces the result file. The
[rig](../../blackbox/src/postgres.rs) creates and cleans up a private cluster.
