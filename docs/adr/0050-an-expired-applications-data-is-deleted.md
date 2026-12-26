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
- **A missing or different storage root is not an absent namespace.**
  Platform database step 32 adds a one-row `private_storage_root` binding
  carrying a durable per-binding identifier chosen once. A portable marker
  inside the reserved private subtree
  (`.vibe-staging/private-v1/.vibe-installation`, included in a Storage
  backup/restore with hidden entries) records both the installation's
  durable identity and that binding identifier, not a path, device or
  inode. First-binding attempts take one narrow nonblocking reservation
  before observing or publishing a candidate: a dedicated PostgreSQL
  transaction advisory lock for the private Storage binding (never a
  table-wide lock or a process-wide await lock), with a bound row needing
  no reservation. An attempt that cannot take the reservation does no
  marker or file work: a private operation fails `unavailable`, and
  cleanup changes nothing and keeps the Application claimed to retry. The
  holder re-reads the row, then, with no row, either adopts an existing
  valid marker for this installation without rewriting it or publishes a
  marker carrying a fresh random identifier; it conditionally inserts that
  identifier as the one row and commits the reservation. Retrying on the
  unchanged original root after a failed first insert therefore either
  adopts its marker when it still holds the reservation or waits for the
  reservation to be free, and remains usable while no competing binding
  won. A cleanup that starts with pre-marker files on the usable original
  root reserves before publishing, so a later competing first operation
  cannot bind another root and leave the original files unreachable; if
  cleanup loses or does not match the recorded binding, it removed nothing
  and keeps the Application claimed and retries. Once the row exists, no
  marker is published or rewritten for it: operations and cleanup accept
  only a root carrying the marker matching both the installation identity
  and the recorded identifier. The marker carries the binding identifier
  explicitly together with the installation identity so an unbound root's
  marker can be adopted by identifier. A
  root carrying a valid marker for a different binding attempt, a partial
  or mismatched marker, or no marker is refused. Concurrent first
  operations, a root substituted while an insert waits, or an uncertain
  or failed first insert followed by substitution therefore leave at most
  one root accepted; no second binding identifier is recorded and the
  losing root's files are never written or reported as removed. Binding
  uses conditional row insertion and the opened base, holding no process
  or database-wide lock across an await. Cleanup follows the same rule:
  when its attempted identifier loses or does not match the recorded row,
  it keeps the Application claimed, removes no files, and retries using
  the recorded binding. A recovered copy of the Storage tree, including
  hidden entries, under new paths, inodes or host carries the same
  identifier and is accepted as the same binding. The binding is made
  lazily when private Storage is first used, or when upgrade first finds
  existing private namespaces on a usable root; it is never adopted
  again after binding. Cleanup deletes private files only through a usable
  configured root whose marker matches the recorded binding. If the root
  is removed, temporarily unavailable or substituted after binding,
  cleanup keeps the Application claimed and retries until that root is
  back; only then does an absent current or legacy Application namespace
  mean no private files remain. Traversal errors on the configured root
  itself are never treated as success. An installation that never used
  private Storage has no binding row and expires Applications without a
  storage root. Pre-step-32 private files can be tied to a root only when
  that original root (with hidden entries) is present at the first use or
  cleanup after upgrade; that limit is documented in the contract and
  deployment guide. If randomness is unavailable for a new binding
  identifier, binding is refused `unavailable`.
- **The marker is opened without blocking and published whole or not at
  all.** A marker that is not a regular file of the exact marker bytes
  (a FIFO, device, link, directory or wrong content) is refused without
  a blocking open: the file work it uses ends, private operations fail
  `unavailable`, cleanup keeps the Application claimed, other Storage
  still works, and shutdown stays bounded. Writing a missing marker first
  publishes it atomically and never replaces any existing entry, so a
  crash or failed write leaves no partial marker that blocks binding
  forever; a later attempt replaces only its own stale temporary and
  publishes the whole marker. A private operation checks the root and
  marker and uses the private directories through the same opened
  root and reserved base, so substituting the path between the check and
  the use cannot create or reach files in an unverified root.
- **The final name-release transaction checks a fresh snapshot.** After the
  bounded deletion batches, the last transaction checks again (after its
  own deletes, in the same snapshot) that no row of the retiring
  Application remains in Versions, static files or pieces, Version static
  files, hosted Git push records, Jobs (including one whose concurrent
  lease settlement or retry update could move it out of a batch), Change
  history, usage, sessions, one-time codes, permissions, Secrets, Logs, or
  own-database records, and that its private namespaces are gone. A
  concurrent update that leaves a matching row keeps the Application
  claimed and its name reserved; no row is released on the strength of a
  batch count alone. The `applications` row is deleted only when the
  fresh check is empty.
- **Existing User-scoped files are not erased.** There is no built-in
  User-owned Storage ([ADR 0046](0046-private-storage-belongs-to-the-application-or-the-current-user.md)).
  Files written in the old User scope before this decision stay on disk,
  untouched by upgrades, expiry or name reuse, and are unreachable.
- **Operation log and shared data stay.** The Operation log keeps its own
  audit retention policy. Shared Resources and external Git repositories
  are untouched.
