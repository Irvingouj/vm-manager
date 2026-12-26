---
status: accepted
---

# A migration statement that changes a partition before its capture is refused

The product owner chose option A on 2026-12-25 for [When one migration statement creates a partition and writes to it before capture is ready (#197)](https://github.com/Irvingouj/vm-manager/issues/197): keep the current installation privileges (`CREATEDB` and `CREATEROLE`, no superuser) and refuse migrations when complete Change history cannot be guaranteed. The research in [partition event triggers](../research/partition-event-triggers.md) shows why a mandatory event trigger or database template is not part of this support: an event trigger needs an administrator to install it or a specially prepared template, while a migration statement can create or attach a partition and write its rows before the platform's capture triggers exist. A final-row comparison or a migration receipt cannot reconstruct those row changes.

## Decision

**Audit each migration statement for partition writes before capture.** After a statement, the platform observes what that statement changed. When a statement creates or attaches a partition under a table with history and, in that same statement, changes rows in the new partition or brings populated rows into it other than by a standalone `ALTER TABLE ... ATTACH PARTITION`, the Version is refused with `422 migration-refused`, rule `partition-capture`. The whole migration transaction is rolled back, including earlier statements of the same Version; no partition, row, structure entry, history row or migration record is kept, and the previous Version continues serving.

The message names the statement line and the affected `schema.partition`, and tells the Builder how to split the migration: make or attach the partition in a statement that changes no rows (using a standalone `ALTER TABLE ... ATTACH PARTITION` when the table is populated), then insert, update or delete rows in later statements after capture has been installed. A row inserted and then deleted, or a value restored, in the creating/attaching statement counts as a change and is refused.

**The audit observes database effects, not SQL keywords.** A `DO` block, dynamic `EXECUTE`, or function call that creates or attaches an empty partition, or that changes rows only in already captured tables, is allowed. Text inside strings, comments or identifiers is not a partition operation. Conversely, a statement that performs an unsafe partition write through `DO`, dynamic SQL or a called function is refused even though the partition operation does not appear at the top level of its text. The check must work whether `track_counts` is on or off.

**Safe ordinary migrations keep working.** Standalone `CREATE TABLE ... PARTITION OF`, standalone `ALTER TABLE ... ATTACH PARTITION` (including the existing populated-attachment row recording), unrelated `DO` blocks, and ordinary Drizzle migrations without unsafe partition writes remain accepted. A new partition gets capture installed after the statement that creates or attaches it, before the next statement runs. No event trigger is installed, no extension is required, and the installation's privilege model is unchanged.

## Alternatives rejected

- **Require a superuser-installed event trigger or prepared template.** This changes the installation model and trust boundary, is unavailable in some managed Postgres setups, and the product owner did not choose it.
- **Refuse `DO` blocks, `EXECUTE`, or partition words by a text or keyword filter.** It falsely refuses safe migrations and can be bypassed by dynamic SQL or a function; the research explicitly rejects inferring safety or danger from a `DO` keyword or a named object.
- **Accept the gap or record only migration metadata.** The product owner requires strict Change history for row-level changes inside migrations.
- **Compare only final contents.** It cannot see intermediate direct updates, rows inserted and then deleted, values changed and restored, or populated rows brought in through a dynamic attachment.

## Consequences

- Migrations that create a partition and write rows (or fill and rewrite it) in one `DO` block, and migrations that attach populated rows through dynamic SQL, now fail and must be split into separate statements. Examples in tests and guidance change with the contract.
- The own database schema and grants change, so its form rises from 7 to 8. A ready form 7 database is brought to form 8 at the next start before serving: existing rows and Change history stay as they are, existing partitioned tables and partitions gain the touch trigger for the audit, and installing that trigger is not an outside change. The form fingerprint is held to the schema and grants.
- The migration role can execute the internal partition-touch trigger function because Postgres clones its trigger onto partitions the migration creates or attaches. The function only records internal staging marks for a migration session, and any trigger of the migration's own that calls it is refused as `capture-missing`; no Application role gains access to the history or the outbox.
- A partition-touch trigger remains on partitioned tables and their partitions after installation, so row writes to them invoke it as well as the capture triggers. Its runtime cost is not measured in this slice; measuring and reducing it belongs with the Change history cost work before #59 can close.
- Multi-row partition moves and transition-table pairing remain governed by the separate pairing gap in issue #204; this audit closes only the incomplete-capture gap for partitions created or attached inside a migration statement.
