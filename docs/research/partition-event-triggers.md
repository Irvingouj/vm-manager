# Can a PostgreSQL event trigger close the migration capture gap?

The product owner chose strict Change history, including migrations, in
[Which compound migrations should be refused?](https://github.com/Irvingouj/vm-manager/issues/197).
The installation model remains open. This follows the
[original reproduction](history-capture-cost.md#migration-probes-partition-discovery-inside-one-statement).

## What evidence a migration receipt loses

**Verified in isolated PostgreSQL 18.6, Linux x86-64.** Both probes ended with
`(21,7)` and `(31,41)`. The first row went through `(21,8)` before returning
to `(21,7)`. A final snapshot loses both direct updates. A receipt identifying
the Contributor, Version, migration text and outcome also cannot establish
which rows a conditional statement actually changed, their old values or how
often a loop ran. A migration receipt is useful alongside row evidence.

**Read from source.** [ADR 0017](../adr/0017-the-change-history-is-kept-out-of-a-contributors-reach.md)
requires transactional capture and protects historical evidence from a
Contributor. [Migration execution](../../crates/vibe/src/own_db/migrate.rs)
can roll back a learning run and try again. Only the committed attempt
should contribute durable changes. [The schema](../../crates/vibe/src/own_db_schema.sql)
installs capture on newly discovered partitions and records trigger stamps
between statements. A whole `DO` block passes that boundary once.

## Timing experiment

**Verified.** Two disposable clusters used private Unix sockets, no TCP,
5-second statement timeouts and separate 768 MiB scopes. In each, a plain
schema owner ran the following workload with `search_path` set to its schema:

```sql
CREATE TABLE parts(id int PRIMARY KEY, v int) PARTITION BY RANGE(id);
CREATE TABLE low PARTITION OF parts FOR VALUES FROM (0) TO (10);
INSERT INTO parts VALUES (1,7);
DO $$ BEGIN
  CREATE TABLE high PARTITION OF parts FOR VALUES FROM (20) TO (30);
  UPDATE parts SET id=21 WHERE id=1;
  UPDATE high SET v=8 WHERE id=21;
  UPDATE high SET v=7 WHERE id=21;
END $$;
DO $$ BEGIN
  CREATE TABLE extra(id int PRIMARY KEY, v int);
  INSERT INTO extra VALUES (31,40);
  EXECUTE 'ALTER TABLE parts ATTACH PARTITION extra FOR VALUES FROM (30) TO (40)';
  EXECUTE 'UPDATE extra SET v=41';
END $$;
```

**Verified, event trigger.** An administrator installed `ddl_command_end`
filtered to `CREATE TABLE` and `ALTER TABLE`. The invoker function logged
`pg_event_trigger_ddl_commands()` and scanned the test schema for ordinary
partitions missing the probe trigger. It installed `AFTER UPDATE FOR EACH
STATEMENT` with old and new transition tables. A separate platform-owned
function wrote changes to a test table using the unchanged `id` for these
direct updates. This deliberately narrow probe did not pair changing keys.

| Observation | Result |
|---|---|
| Event inside `DO` | `CREATE TABLE app.high` as the schema owner |
| Direct writes | `high 7→8`, `high 8→7` in order |
| Dynamic attachment | `ALTER TABLE app.parts` identified the parent |
| Next dynamic write | `extra 40→41` |
| Another new partition and update in an explicit transaction | `lastpart 1→2` visible before rollback; both partition and entry gone after rollback; prior three entries remained |

**Verified, ordinary trigger control.** In the second cluster the tables had
no primary keys. Before creating children the schema owner installed an
`AFTER UPDATE FOR EACH STATEMENT` observer and an `AFTER INSERT OR UPDATE OR
DELETE FOR EACH ROW` observer on `parts`, without an event trigger. The row
observer saw `low INSERT`, `low DELETE`, `high INSERT`, both `high UPDATE`s
and `extra UPDATE`. The statement observer saw only the parent update.
Attaching the populated table produced no row insertion event. The automatic
row trigger clones are useful for direct writes. Counting all these events
alongside the parent would record a single move more than once.

**Read from PostgreSQL:** [automatic clones](https://www.postgresql.org/docs/18/sql-createtrigger.html),
[parent and child firing rules](https://www.postgresql.org/docs/18/trigger-definition.html),
[event timing and rollback](https://www.postgresql.org/docs/18/event-trigger-definition.html),
[DDL command identities](https://www.postgresql.org/docs/18/functions-event-triggers.html).
The event runs after DDL. Neither observer reconstructs actions already
completed inside that DDL. Capturing pre-existing rows at attachment needs
an explicit read under the appropriate authority before subsequent changes.

## Installation and decision

**Verified on stock PostgreSQL.** A role with `CREATEDB` and `CREATEROLE`
received SQLSTATE `42501` creating the event trigger. An administrator
created it in a seed database owned by that role. The role then created
two databases. The copy of `template0` had zero event triggers; the copy
of the seed had one and ran the probe. The administrator was not needed
for each copy. This tests a provisioning possibility only.

**Read from source.** [Provisioning](../../crates/vibe/src/own_db/provision.rs)
explicitly uses `template0`. A dedicated seed changes that trust boundary.
[PostgreSQL](https://www.postgresql.org/docs/18/sql-createdatabase.html)
requires the source database to have no connected sessions during copying.
[Event trigger creation](https://www.postgresql.org/docs/18/sql-createeventtrigger.html)
requires a superuser on stock PostgreSQL; event triggers can be disabled.
[Amazon RDS](https://docs.aws.amazon.com/AmazonRDS/latest/UserGuide/PostgreSQL.Concepts.General.FeatureSupport.EventTriggers.html)
documents main-account support and removal before a major version upgrade.
**Not verified:** actual managed deployments, restoration from backups,
existing database upgrades, or a secure distribution mechanism for the seed.

**Recommendation, not verified in Vibe Manager.** Keep current privileges.
Require separate statements whenever complete capture cannot be established.
Test cloned row guards as a way to refuse premature writes. They cannot
cover populated attachment alone. Do not infer safety from a `DO` keyword
filter, successful final-state comparison or the presence of a named trigger.
Before accepting a hook design, demonstrate protected installation and
verification before migration, safe failure on missing hooks, capture of
populated and nested attachments exactly once, no duplicate parent writes,
correct attribution and rollback on retries, and bounded cost. Avoid the
probe's schema-wide scan in production. The separate
[partition pairing decision](https://github.com/Irvingouj/vm-manager/issues/204)
still applies. Neither probe establishes end-to-end strict audit.
