# The next release (notes gathered before it is made)

These are the notes of changes on `main` that no release has shipped yet. When the next release is made, they move into `docs/releases/v<version>.md` (which `scripts/release-check.sh` requires) and this file is left with this heading and paragraph only (`docs/releasing.md`, step 3).

## Upgrading from 0.1.11

Compose: only the image tag changed.

Take a cold backup of the platform database, installation key and Storage tree before starting the new image. At startup the platform brings own databases to form 10 before serving. Existing rows, keys, key generation and Change history are preserved. During each migration transaction the platform installs temporary internal partition-touch triggers and removes them before the Version commits, so ordinary Application writes carry no extra partition-touch trigger. No event trigger, extension, database template or superuser is needed; the installation still requires only `CREATEDB` and `CREATEROLE`, and the migration role gains `EXECUTE` only on the internal partition-audit functions. Rollback after the upgrade requires the pre-upgrade backup.

### Concrete migration edits for partitioned tables

A migration that creates or attaches a partition under a table with history may no longer change rows in that partition in the same statement. It is refused with `422 migration-refused`, `rule: "partition-capture"`, and the whole Version is rolled back; the previous Version keeps serving. The refusal also catches a table attached with `DO`/dynamic SQL that already has rows, changes made and undone inside the same statement, and a partition created, written and then detached or dropped in the same statement. The fix is to split the work into separate statements (use Drizzle's `--> statement-breakpoint` between them).

Bad, one statement:

```sql
DO $$ BEGIN
  CREATE TABLE events_2026 PARTITION OF events
    FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
  INSERT INTO events (id, happened_at) VALUES (1, '2026-05-01');
END $$;
```

Good, separate statements:

```sql
CREATE TABLE events_2026 PARTITION OF events
  FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
--> statement-breakpoint
INSERT INTO events (id, happened_at) VALUES (1, '2026-05-01');
```

For an existing table with rows, attach it in a standalone `ALTER TABLE ... ATTACH PARTITION` statement, then write rows in later statements:

```sql
ALTER TABLE events ATTACH PARTITION events_2026
  FOR VALUES FROM ('2026-01-01') TO ('2027-01-01');
--> statement-breakpoint
UPDATE events SET happened_at = '2026-05-02' WHERE id = 1;
```

Do not try to evade the check by disabling triggers or using `DO`/dynamic SQL for the write. `DO` blocks that create or attach an empty partition, modify existing captured tables, or perform unrelated work remain allowed.

### Partitioned UPDATEs that move rows

An `UPDATE` of a partitioned table records one paired change per row while every changed row stays in its partition. If it would move any row into another partition, the statement is refused with SQLSTATE `VM007` and changes nothing: at run time the host answers `{ "error": { "kind": "database", "code": "VM007", "message": "..." } }` (the SDK raises `PlatformError` with code `database` and sqlstate `VM007`), and a migration fails the Version with `422 migration-failed`, `code: "VM007"`, rolling back the whole Version. If PostgreSQL refuses the move first for another constraint of the target partition (such as a unique or check constraint), that database error stands and still changes nothing and records nothing. The message names the table and tells the Builder what to change. A mixed statement that updates some rows in place and moves others is refused as a whole.

To change a non-partition value, keep the partition-key columns unchanged:

```sql
UPDATE events SET kind = 'closed' WHERE id = 1;
```

To move a row to another partition, make two changes in one transaction—a delete under the old key and an insert under the new key—instead of one moving `UPDATE`. Keep every other column's value; set the partition-key column to a value in the target partition. A Version's migrations already run in one transaction, and the data-modifying statement below is atomic by itself (in Application code, wrap two separate statements in one transaction):

```sql
WITH removed AS (
  DELETE FROM events WHERE id = 1
  RETURNING id, kind
)
INSERT INTO events (id, happened_at, kind)
SELECT id, '2027-05-01', kind FROM removed;
```

If you write the two operations as separate statements, keep them in one transaction (a Version's migration transaction already does; in Application code use one transaction, and do not put `BEGIN`/`COMMIT` in a migration, which refuses transaction control):

```sql
-- Application code, in one transaction (not inside a migration):
BEGIN;
DELETE FROM events WHERE id = 1;
INSERT INTO events (id, happened_at, kind)
VALUES (1, '2027-05-01', 'closed');
COMMIT;
```

An update that changes a partition-key value but leaves the row in the same partition is recorded as one ordinary update. No new column or permanent row identifier is required.

### Rotating an Application's Change history identity keys

A Platform administrator can rotate one Application's Change history identity keys online without stopping it: `POST /v1/applications/<name>/history-keys/rotate`, with an empty body or `{}`. The answer is `200 {"application":"<name>","generation":<n>}` (the first rotation moves generation 1 to 2), and the program log records `history-keys-rotated` with the Application, administrator and generation. No key is ever in the answer, log or error.

The new key pair is made inside the Application's own database in one atomic change; existing rows, capture triggers, grants and Change history are preserved. Retirement is ordered by PostgreSQL transaction id, not wall-clock time: transactions already in flight continue and commit under their old key, while new read-write transactions cannot use it (`VM001`) even if the system clock moves. At most 8 retired key pairs are retained and checked per identity; a retired pair is pruned when no transaction that could need it is active (on a rotation, key read or start). If all 8 are still needed, another rotation answers `503 unavailable` and changes nothing; in-flight work continues and a later rotation succeeds once older transactions end. The actor and generation of every committed rotation are recorded in the own database with it, so its audit record is written at least once even when an API answer is lost or the program restarts. Draining is bounded: at start each reachable ready own database gets one turn of at most 64 unemitted records before serving (an unreachable one on its next successful use), and any remaining records are written by one bounded turn on later starts or uses until none remain. A committed rotation survives a restart and a lost answer is reconciled without one. For recovery, stop writers before restoring a backup of an own database and the platform database from consistent points, restore them together, and restart the program so cached pooled keys are dropped; Change history rows are independent of the keys. Keep backups as sensitive because they contain identity keys, including retired ones.
