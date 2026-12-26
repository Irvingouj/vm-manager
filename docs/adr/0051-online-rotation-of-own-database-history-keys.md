---
status: accepted
---

# Online rotation of an own database's Change history identity keys

The product owner chose option A on 2026-12-26 for [Who should be able to rotate an own database's Change history identity keys? (#203)](https://github.com/Irvingouj/vm-manager/issues/203): a Platform administrator may rotate the Change history identity keys of one Application online, without stopping it. The operation is authorized, audited and recoverable across restarts, preserves in-flight transactions and existing Change history, and does not change the installation's Postgres privileges or require a migration.

## Decision

**The operation.** `POST /v1/applications/<name>/history-keys/rotate` is an administrators' path with no body (empty, white space or `{}`). It answers `200 {"application":"<name>","generation":<n>}` after one atomic change in the Application's own database. Refusals are the API's administrators' order: `401` not signed in, `403 not-administrator` for a signed-in non-administrator, `400 malformed` for a body, `404 not-found` when the Application or its own database is absent, and `503 unavailable` when the own database is not served or cannot be answered. A successful rotation writes the program log record `history-keys-rotated` at `info` with `application`, `by` and `generation`; refusals and failures log no such record. No key value appears in any answer, log record or error.

**Key generations and retired keys.** The own database keeps the current two 32-byte keys in `vm.keys` with a `generation` (1 for an existing database brought from form 9). A rotation generates a fresh independent pair inside the own database with the same strong random source as the first pair (the keys never travel in SQL text or parameters), records the previous pair in `vm.key_history` with `valid_until = clock_timestamp()` of the rotation, and replaces the current pair and increments the generation in the same transaction. A transaction's `vm.ctx`/rewrite token is accepted under the current pair, or under a historical pair when `transaction_timestamp()` is before that pair's `valid_until`. Thus:
- a transaction begun before a rotation keeps verifying its old identity until it ends, even if further rotations occur meanwhile, and commits normally;
- a transaction begun at or after retirement cannot verify an old key or replay an old `vm.ctx`/rewrite token (`VM001`), so a retired key cannot forge new work;
- existing Change history rows are untouched, new changes use the new key, and no table structure, capture trigger, grant or migration is changed.

Retired entries serve only transactions older than one hour less than the rotation clock (longer than every bounded transaction); each rotation prunes entries whose `valid_until` is more than an hour old. Backups may retain old key material under their own retention, as all database secrets are.

**Online behavior and host cache.** The host keeps each own database's current key and generation in a shared process-wide `IdentityKeys` state, and every runtime Pool and migration uses that state rather than a copied key. A read-side gate guards key use through the transaction's `BEGIN`/identity attachment; a rotation takes the write side, updates the own database and then publishes the new key and generation. An explicit transaction releases the read side after its `BEGIN`, so rotation proceeds while the transaction is open and the database accepts its old key by transaction start time. A single-statement operation or a migration holds the read side through its transaction; rotation waits for it (bounded by the existing operation/migration limits), never cancels it. New own-database work waits briefly for the rotation commit and then uses the new key. Existing explicit transactions are never aborted or failed by rotation.

**Restart and recovery.** The program reads the current key and generation from `vm.keys` when it first uses an own database and never retains a key across a restart. A committed rotation is therefore read as a whole after a restart; no transaction survives a restart, so old keys are no longer accepted by any new transaction. If the own database committed a rotation but the API answer was lost, the database holds the complete new pair and generation and a restart (or re-reading the current row after an uncertain answer) serves normally; the old key remains only historical and cannot be used by new transactions. Restoring a backup brings back the keys and generation that backup held: stop writers before restoring an own database and the platform database from consistent points and restart the program so stale pools and cached keys cannot continue. Change history rows do not depend on the keys and are preserved.

## Alternatives rejected

- **Require stopping the Application or an offline operator procedure.** The product owner chose an online administrator operation; the Application keeps serving and in-flight transactions commit.
- **Update `vm.keys` alone.** Transactions already attached with the old key would fail `VM001` mid-transaction, and a running program's cached pooled keys would make new transactions fail; the two-generation retirement and host key state are required.
- **Keep retired keys accepted indefinitely or derive the new key from the old.** Indefinite acceptance defeats rotation after exposure; an independent random pair and retirement by transaction start time removes old-key validity for new work.
- **Re-encrypt or rewrite Change history.** Rows carry no key-dependent ciphertext; they are preserved untouched.
- **Require a new table migration or new Postgres privileges for keys.** Keys stay in the own database's platform-owned schema; only the platform role creates the own database's key pair and reads the keys, as before.

## Consequences

- The own database schema changes (`vm.keys.generation`, `vm.key_history`), so the own database form rises from 9 to 10. A ready form 9 database is brought to form 10 at the next start before serving; existing rows, keys, generation 1 and Change history are preserved and the upgrade is not an outside change.
- A Platform administrator can rotate a single Application's keys through the API with an audit log record; the tool needs no new command for the operation. In-flight transactions survive rotation; new transactions cannot use a retired key. Restarts read the current generation and preserve history.
- The installation still needs only `CREATEDB` and `CREATEROLE`; no extension, event trigger or superuser is required. The platform role owns and writes `vm.keys` and `vm.key_history`; no Application role gains access to either.
