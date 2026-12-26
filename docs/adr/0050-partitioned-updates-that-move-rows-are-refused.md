---
status: accepted
---

# Partitioned updates that move rows between partitions are refused

The product owner chose option A on 2026-12-26 for [How should Change history handle partition moves that cannot be paired reliably? (#204)](https://github.com/Irvingouj/vm-manager/issues/204): preserve the guarantee that every recorded `UPDATE` pairs each row's old and new images correctly, and refuse writes whose rows cannot be paired reliably. Builders must change only writes that would move rows between partitions. No permanent row identifier is imposed and moves are not silently recorded as separate removals and insertions.

## Context

Postgres fires row-level `AFTER UPDATE` triggers with the same row's `OLD` and `NEW` images for an update that keeps the row in its partition, including when every primary key column changes or the table has no primary key. A move between partitions is performed as a delete and an insert; Postgres does not fire a row-level `AFTER UPDATE` trigger for it. Statement-level transition tables expose two sets without a documented correspondence, and a `BEFORE` trigger can see a proposed row that later triggers change. Matching by value or by the order of the transition tables therefore cannot establish the pairing guarantee ([the research](../research/history-capture-cost.md)).

## Decision

**Pair partitioned updates by the row trigger, never by transition-table order.** An in-place partitioned update consumes the `OLD`/`NEW` pair captured by the row-level `AFTER UPDATE` trigger on its partition, projecting descendant rows onto the named table's columns and primary key exactly as for an ordinary inherited table. A multi-row in-place update, a key-changing in-place update and an update of a keyless partitioned table each record one correctly paired `update` per changed row.

**Refuse any partitioned update that moves a row.** When the row-trigger pairs for a statement do not cover every row in its `OLD` and `NEW` transition sets, the statement moved at least one row between partitions. The capture raises SQLSTATE `VM007`, rolling back the whole statement (including any in-place rows it also updated) with no row or history row kept. The message names the affected `schema.table` and explains the change a Builder must make: keep the partition-key columns unchanged in an `UPDATE`, or move the row with separate `DELETE` and `INSERT` statements, which record a delete under the old key and an insert under the new key. A row whose partition-key value changes but remains in the same partition is an ordinary in-place update and is recorded once.

The refusal is the same at every partition depth, for mixed statements with both in-place and moved rows, for direct updates of a partitioned table or subpartitioned partition, and inside explicit transactions (the statement fails and leaves the transaction aborted until rollback). If PostgreSQL refuses the move earlier for another constraint of the target partition (unique, check or another), that database error stands and still changes nothing and records nothing. Through the host a `VM007` refusal is a database failure `{ error: { kind: "database", code: "VM007", message } }`, with the failed Operation log entry carrying `error` `VM007`; the SDK surfaces `PlatformError` code `database` and sqlstate `VM007`.

In a migration, a statement that moves rows fails the Version with `422 migration-failed`, `code` `VM007`, and rolls back the whole Version exactly like any other migration statement failure. If that same statement also creates or attaches a partition and writes its rows, the platform's post-statement partition audit answers first with `422 migration-refused`, rule `partition-capture` (ADR 0049), preserving the more specific partition and split guidance; a move in a later statement, after capture is installed, is refused `VM007`. The privilege model and installation requirements do not change: only the existing capture triggers are used, and the migration role gains no new rights.

The check observes the statement's effects through the capture triggers, not SQL keywords. A `DO` block, function, `CTE`, `ON CONFLICT DO UPDATE` or other statement that moves a row is refused the same way; its text or comments do not exempt or trigger anything. A write that changes values without moving a row, including changing a partition-key value without crossing a partition boundary, is recorded reliably.

## Alternatives rejected

- **Keep pairing by transition-table order or by matching values/keys.** Postgres does not promise an order or correspondence between old and new transition tables, and changing every key or using a keyless table makes matching ambiguous. The guarantee in issue #59 forbids guessing a pair.
- **Silently record a move as a delete and an insert.** That changes the history contract without the Builder's knowledge and makes one `UPDATE` appear as two unrelated changes.
- **Require a new durable row identifier.** The product owner rejected imposing a schema migration on affected Applications; existing primary keys are not required to be immutable and keyless tables remain supported.
- **Refuse every update of a partitioned table.** In-place updates can be paired reliably by Postgres's row trigger and remain supported; only moves cannot.

## Consequences

- A Builder changes an `UPDATE` that moves a row between partitions: update only columns that keep the row in its partition, or split the move into explicit `DELETE` and `INSERT` statements (two recorded changes). Applications that never move rows need no change. The refusal message names the table and gives this guidance.
- Triggers and capture functions in `own_db_schema.sql` change, so the own database form rises from 8 to 9. A ready form 8 database is brought to form 9 at the next start before serving; existing rows, keys and Change history are preserved, and installing the updated schema is not an outside change. The form fingerprint is held to the schema and grants.
- Transition-table pairing is no longer used for any update. Statement-level triggers still record inserts and deletes and verify identity once per statement; row triggers supply update pairs for partitioned as well as ordinary tables.
- The row-trigger pair staging path costs more than form 7's transition-table pairing on in-place partitioned updates. Paired measurements through the real program and runtime role (distinct from the temporary partition-touch trigger cost) are recorded in [the runtime cost evidence](../research/partition-inplace-cost.md): median paired increases ranged from +254 to +542 µs at one row, +1.03 to +1.53 ms at 32 rows and +3.21 to +8.08 ms at 256 rows across three runs, with no runtime touch calls.
- The product decision in #204 is implemented; #59's partitioned-update pairing criterion is verified for in-place updates and moves are explicitly refused.
