# The next release (notes gathered before it is made)

These are the notes of changes on `main` that no release has shipped yet. When the next release is made, they move into `docs/releases/v<version>.md` (which `scripts/release-check.sh` requires) and this file is left with this heading and paragraph only (`docs/releasing.md`, step 3).

## Upgrading from 0.1.11

Compose: only the image tag changed.

Take a cold backup of the platform database, installation key and Storage tree before starting the new image. At startup the platform brings own databases to form 8 before serving. Existing rows, keys and Change history are preserved. During each migration transaction the platform installs temporary internal partition-touch triggers and removes them before the Version commits, so ordinary Application writes carry no extra trigger. No event trigger, extension, database template or superuser is needed; the installation still requires only `CREATEDB` and `CREATEROLE`, and the migration role gains `EXECUTE` only on the internal partition-audit functions. Rollback after the upgrade requires the pre-upgrade backup.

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

Do not try to evade the check by disabling triggers or using `DO`/dynamic SQL for the write. `DO` blocks that create or attach an empty partition, modify existing captured tables, or perform unrelated work remain allowed. Multi-row partition moves and transition-table pairing remain a separate open limitation.
