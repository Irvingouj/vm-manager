---
status: accepted
---

# An expired Application's data is permanently deleted

For [#198](https://github.com/Irvingouj/vm-manager/issues/198), the product
owner confirmed that when a deleted Application's restoration period ends,
its associated data is permanently deleted, not merely hidden from a
replacement Application. The Operation log remains under its independent
audit retention policy. Shared Resources and external Git repositories
are unaffected.

## Decision

- **At expiry, delete all of the Application's data.** The retired
  Application's own database, Application private Storage, Application
  Secrets, Jobs and their history, Application Logs, Change history,
  Versions, static files and staged pieces, platform-hosted source
  repository and push records, platform records of external Git pushes,
  Contributors and sharing entries, Application usage, and Application
  session and one-time sign-in rows are permanently deleted. The
  `applications` row itself is removed only when the rest of the cleanup
  is complete.
- **No quarantined copy remains.** Cleanup no longer renames these rows
  to `:<id>:<name>`; a replacement starts with no old data. Already
  quarantined rows from earlier versions are not a retiring Application
  and are left untouched.
- **Bounded, retryable cleanup.** Deletes are committed in bounded batches.
  A failed or interrupted batch, or a failed Storage removal, keeps the
  Application claimed, keeps its name reserved, and is retried. The name
  becomes available only after all associated rows and files are gone.
- **Existing User-scoped files are not erased.** There is no built-in
  User-owned Storage ([ADR 0046](0046-private-storage-belongs-to-the-application-or-the-current-user.md)).
  Files written in the old User scope before this decision stay on disk,
  untouched by upgrades, expiry or name reuse, and are unreachable.
- **Operation log and shared data stay.** The Operation log keeps its own
  audit retention policy. Shared Resources and external Git repositories
  are untouched.
