---
status: accepted
---

# The Change history is kept in the platform database, captured through an outbox the platform owns

ADR 0005 put the Change history "beside the data", and ADR 0013 gave an Application's own database one role that "owns every object and applies migrations". Together they meant that a Contributor's migration, which arrives with any Version, ran as the owner of the history: it could delete or rewrite history rows, read the keys identity is signed with, and remove the capture. The product owner decided on 2026-11-12 that the Change history must not live in a database a Contributor can migrate, and that "a change and its history row stand or fall together" is to be kept as well as it can be by other means. This ADR amends ADR 0005 and ADR 0013 accordingly. The evidence is `docs/research/change-history-out-of-reach.md`.

## The decision

**Three roles in an own database, not two.** The platform's own role for that database owns the database and the schema `vm` with everything in it: the keys, the outbox, the record of migrations, the capture and identity functions. The migration role owns only what the migrations make, and cannot log in except while the platform runs a migration. The runtime role is as before. The platform still needs only `CREATEDB` and `CREATEROLE`.

**Capture is a transactional outbox.** The capture triggers write each changed row to `vm.outbox` in the same transaction as the change, so a change and its captured row commit or roll back together, as before. The capture runs with the platform's role's rights, so it must never run code a migration wrote: it reads only transition tables, pins its settings, and refuses while a user-made cast to `json` exists (Postgres would call it inside `to_jsonb`).

**The history itself is in the platform database.** A relay in the host ships outbox rows there, at least once and idempotently (one row per Application and change id), then deletes what it shipped. It runs after every write (the write is answered first), before every read of the history, and at start. So every committed change is in the history exactly once, also across a crash or an unreachable platform database, and an Application reads its own changes. No role of any own database can connect to the platform database.

**A migration cannot take the capture away unseen.** A table's owner may disable or drop a trigger on its own table, and no role without superuser can take that right away, so the platform checks instead, before a migration's transaction commits:

- migration text is split by the host's Postgres parser and sent one statement at a time; a statement that controls the transaction is refused before it is sent, so the migration cannot commit behind the platform's back;
- the capture triggers' catalog rows are the very same rows as before the migration (a digest of their identity kept in the host's memory): disabling, dropping, renaming or replacing one changes it, also when undone;
- nothing of the migration's can still run at commit: deferred constraints are made immediate and cursors closed before the checks, and deferrable triggers and constraints are refused;
- every table has its capture whole; `vm` holds nothing but the platform's;
- `TRUNCATE` of a table with history is refused by a capture trigger of its own.

A Version that fails a check is refused and nothing it did is kept.

**Nor can what a migration leaves behind** (added 2026-11-13, part F of the research). The migration role cannot log in between migrations, but Postgres runs code with its rights without a login: a `SECURITY DEFINER` function; a trigger, a constraint or an index expression on a table while Postgres carries out a foreign key's action, analyzes the table or refreshes a materialized view, all of which it does as the table's owner. Such code could switch the capture off, change rows and switch it on again at run time. A table's owner cannot be stopped from doing that, and the ways code comes to run as the owner cannot all be listed, so the platform holds run time to the same discipline as a migration:

- every read-write transaction the host runs for an Application ends with deferred constraints made immediate, cursors closed, and a check that it changed no table's structure and no capture: whether it holds a lock that only such a change takes. One that did is rolled back, and with it everything it did. A read is in a read-only transaction, where Postgres refuses such a change itself;
- a migration is refused when it leaves a `SECURITY DEFINER` function, or an index, an extended statistic or a range type that calls code of the Application's (autovacuum would run it as the owner, in a transaction that is not the host's);
- the host sets the migration role's password to null as its last act in a migration's transaction, so that no password a migration gave the role is ever good;
- what something outside the host's transactions changed cannot be undone. The platform keeps a digest of each own database's structure and capture in the platform database, compares it when it first uses the own database, when a Version is sent and every 30 seconds of use, and when it no longer matches, says so in the Operation log, puts the capture back and goes on.

**Changes of structure are entries of the history too.** DDL that rewrites or removes data fires no row trigger: a column's type changed with `USING`, a column or a table dropped, a table replaced under its name. The platform sees each from the catalogs before commit and records it as an entry of the table's history, with the Contributor and the migration's name. A migration that rewrites values this way additionally has each changed row recorded (its own ticket).

**Reading** is a host operation of its own, for the Application in flight only: it ships first, reads the platform database, and shapes the rows into the table's present row type in the own database, as the runtime role in a read-only transaction. The history is given to nobody the Application's own code does not give it to: it has no place in any API for Platform administrators, so that, as ADR 0005 requires, reading the Operation log gives no view of the data.

## Considered Options

- **Keep the history in `vm`, owned by the third role, without shipping.** The research found no way for the migration role to reach it. Rejected by the product owner's decision: the history's integrity would rest for ever on no privilege mistake being made in a database where a Contributor runs arbitrary DDL; outside it, a breach of an own database cannot rewrite the past.
- **Logical decoding of the write-ahead log.** It would see changes made with the triggers off, but not those to a table its owner set `UNLOGGED`, nor old values under `REPLICA IDENTITY NOTHING`, both the table owner's to set. It needs `wal_level = logical`, a role with `REPLICATION` (which a `CREATEROLE` role cannot make) and a slot per own database against a default of ten for the instance. Rejected: it breaks "a Postgres IT supplies, `CREATEDB` and `CREATEROLE`" and still needs the same catalog checks.
- **Two-phase commit across the two databases.** Needs `max_prepared_transactions` above its default of 0 and a recovery process, and buys what the outbox already gives. Rejected.
- **Refusing, when a migration is applied, every way its code could later run as the owner.** Besides `SECURITY DEFINER` these are ordinary things: a `BEFORE` trigger or a `CHECK` on a table that a cascading foreign key points from. Rejected as the only defence: it would refuse common, honest schemas, and the list cannot be shown complete. Kept for the two ways the check before commit does not make harmless or does not see.
- **A role per table, or holding locks on every table from a session of the platform's**, so that code running as one table's owner could not alter another. Rejected: a role per table for every Application in one cluster, ownership handed over inside every migration; a lock lasts only as long as a session.
- **Comparing the transaction's row counters with the captured rows**, to catch a capture switched off and on again. Rejected: the counters include earlier transactions, miscount savepoints and partitions, see neither `TRUNCATE` nor rewrites, and were defeated through an inheritance child.

## Consequences

- The platform database now holds Application data (old and new rows). It grows with every change in every own database; its capacity is planned with the instance's, like the own databases beside it.
- A write is followed by a shipment (about 10 ms in the research's set-up), after its answer. Between the commit and the shipment the captured rows are in the own database's outbox, which only the platform's role can touch.
- Application SQL no longer reads the history: `vm.history` is gone from the own database, and the SDK's `history(...)` is the way.
- Every write on an own database pays for the check before its commit (about 0.1 ms measured alone and 0.2 ms on a write of 6.4 ms end to end in the research's set-up; the whole digest, at 1.5 ms for a hundred tables, is too dear for every write). The check reads Postgres's table of locks, so it grows with the locks held in the whole instance (about 0.3 us each: 1.4 ms with 200 other transactions open holding 20 locks each) and caps an instance at some tens of thousands of checked commits a second, far above what the host's own request path carries. And an Application cannot change its tables' structure at run time, by any means, nor lock a table, analyze it or refresh a materialized view: structure changes in migrations only.
- `SECURITY DEFINER` functions, and indexes, extended statistics or range types that call the Application's own functions, are refused in migrations.
- After the Postgres under the platform is replaced (a restore, `pg_upgrade`), every own database is found changed once, and the Operation log says so.
- Deferrable constraints and triggers, a user-made cast to `json` or `jsonb`, an extension placed in `vm`, and `TRUNCATE` of a table with history are refused in migrations. Each refusal says what to do instead.
- Migrations are parsed by the host: text the host's parser cannot split is refused.
- What a Contributor can still do, and the history shows: change structure, and with it data, under their own name; make the Application's own triggers change rows, which are recorded under the User in flight like any change the Application makes.
- Row-level rules that trust the platform's identity (Milestone 3) keep working: `vm.identity()` and the keys stay in the own database, out of the migration role's reach.

## Addendum: ordinary updates in own database form 5

Postgres supplies [OLD and NEW to a row trigger](https://www.postgresql.org/docs/18/plpgsql-trigger.html) for one update, including a change of every key column. A pair of transition tables supplies two sets without a correspondence guarantee. On an ordinary table `vm_capture_update_pair` takes both images from the same `AFTER UPDATE FOR EACH ROW` call. It checks the cast rule before conversion, including when another trigger ran between rows. It records SQL and JSON null separately. The existing statement trigger verifies identity once for a nonempty update, checks the number of pairs against the old rows and writes the outbox. A mismatch aborts the statement.

The private unlogged table `vm.update_pairs` (chosen by the agent) holds pairs until that statement trigger consumes them. Transaction id, trigger depth and physical relation separate concurrent and nested updates. An inherited update projects child rows onto the named parent's columns. The sequence orders complete pairs. PostgreSQL handles spill and rollback; staging takes space proportional to the changed rows and adds index and vacuum work. A crash discards staging; committed changes are already in the logged outbox. No Application role gains access.

**Upgrade.** When bringing an earlier form to form 5 before serving, the platform installs the new functions, staging table and missing row triggers in the own database's schema transaction. The existing statement triggers keep their names. A repeated installation skips existing triggers. Form 5 requires the row trigger on ordinary tables in the same integrity and repair checks as the statement triggers. No Application columns, platform database step or change to the stored history format is required.

**Remaining limits.** [Postgres trigger behavior](https://www.postgresql.org/docs/18/trigger-definition.html) excludes a partition move from row-level `AFTER UPDATE`: it fires row-level delete and insert events instead. Neither event supplies the other half. The partition path still uses transition order and lacks the ordinary-table guarantee. Discovering partitions between migration statements also cannot observe all changes inside one `DO` block. See [the measurements and migration probes](../research/history-capture-cost.md).

## Addendum: the transaction key in form 5

Read-write setup uses [pg_current_xact_id()](https://www.postgresql.org/docs/18/functions-info.html#FUNCTIONS-PG-SNAPSHOT) for the top-level transaction id, together with the backend pid and transaction start. This avoids a cluster-wide lock snapshot for each key lookup, including those during a migration. Read-only transactions retain the virtual id. The check before commit still inspects locks for changes of authority or structure. The host's single-operation statement deadline covers key lookup, any stale connection replacement and execution. Commit and rollback keep their existing time bounds.

**Operational cost.** Each read-write transaction that would otherwise finish without an xid now consumes one, even if it writes no rows or rolls back. Transactions already assigning an xid do so earlier. At 100 such otherwise empty transactions per second this adds 8,640,000 ids per day across the cluster. The 64-bit representation does not remove [Postgres's vacuum and freezing requirements](https://www.postgresql.org/docs/18/routine-vacuuming.html#VACUUM-FOR-WRAPAROUND). Monitor `age(datfrozenxid)` across databases and autovacuum progress, especially when read workloads use write transactions. Use read-only transactions for reads. No historical entry depends on the choice of transaction id. Reverting the lookup requires coordinated installation between transactions; existing rows need no conversion.

### Existing key lifetime and recovery constraints

The transaction id above is separate from the own database's long-lived identity keys. [Schema installation](../../crates/vibe/src/own_db_schema.sql) creates the one `vm.keys` row if absent and preserves it on upgrade. The platform role owns that table. The database reads it when checking an attached identity or authorizing a rewrite. Runtime and migration roles have no direct read grant.

In the program, [`Known`](../../crates/vibe/src/own_db/known.rs) keeps the first successful read in a `OnceLock`. [Pool construction](../../crates/vibe/src/own_db/mod.rs) shares the same `Arc<IdentityKey>` with the [executor](../../crates/vibe/src/executor/mod.rs). Opening a new connection in that pool does not refresh it. A [deployment](../../crates/vibe/src/own_db/migrate.rs) uses the cached key or reads one with the platform role and holds it through its migrations. These references live independently of the rows in Postgres. In-flight transactions can still need the identity attached at their start.

Treat backups of an own database as sensitive: they contain its identity keys. Recover the own database, its `vm` schema, pending outbox, migration records and corresponding platform database history from consistent recovery points. Preserve the installation's separate credential-sealing key for opening the stored logins. A restore can bring back older identity keys. Stop writers before such a restore and restart the program against the restored databases so stale pools and deployments cannot continue using the previous values. This is a recovery constraint, not a tested online rotation procedure. The platform's Change history rows carry their recorded attribution independently of those keys. **Online key rotation remains unmet**: replacing the row alone can invalidate active work and future requests using cached keys. Form 5 adds no management operation or overlapping key versions.
