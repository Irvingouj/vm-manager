---
status: accepted
---

# SQL text with a hole is a typed statement

Decided by the product owner's goal (one formal mechanism per concern, and a machine check that stops anyone doing it by hand again). How it is applied below is chosen by the agent.

## Why

Read from the code on 2026-11-30, measured with the structure test's own scanner on the tree before the work: 41 calls sent a statement that was not a literal, a constant or a typed statement; 54 string literals that read as a statement sat in a `format!`, `write!` or `push_str` in `crates/vibe/src`; 6 places quoted by hand with `.replace('"'` or `.replace('\'')`. There were two hand quoters of identifiers (`platform_db::quote_identifier` and the stand-in's `ident`), a hand `quote_literal`, a quoted name put inside a literal by yet another `.replace`, constants formatted into statements at run time (`{COLUMNS}`, `lock_timeout = '{ROW_LOCK_WAIT}'`), and an identifier or a number in a `format!` in the provisioning of own databases, the Resource and own-database sealing, the test rows and the stand-ins. A `String` could be pasted into a statement anywhere and nothing said so. SQL that a person wrote (a Builder's migration, test rows and `standin.sql`, an Application's statement) was passed on as a `&str` under function-level exceptions that a new caller could walk round. A password's verifier was copied through `String`s that were never wiped.

## Decision

1. The one home is `crates/vibe/src/platform_db/sql.rs`. `Ident` is made only by quoting a name (`Ident::quote`, the crate's `escape_identifier`; `Ident::printable` for the stand-in's text). `Literal` is made only by quoting a text (`Literal::quote`, ours; `Literal::printable` for the stand-in's text). `Statement` is made by `sql!` (a format string that is a literal or a `concat!`, and holes that are written arguments), `Statement::join`, `Statement::of` or `Statement::fixed`. A hole takes an `Ident`, a `Literal`, an integer, a `&'static str` or a `Statement` (a sealed trait, `Piece`); a `String` does not compile, and the format string reads no variable by name (it goes through `concat!`).
2. A value Postgres can take as a parameter is `$n`. A format whose pieces were all constants is a `concat!` of literals and SQL macros, or a `const`. `SET LOCAL statement_timeout` and `lock_timeout` keep an integer hole: `set_config` would not be the same statement for a transaction that sets two in one text.
3. SQL a person wrote and the program only passes on is a `Verbatim`, made by `Verbatim::as_written` or `Verbatim::quoted_by_postgres` (the statements Postgres composes with `format(%I)`). The senders of such text take its `.sql()`; the rows of the exception table are the constructor's call sites.
4. `Literal` and `Statement` may hold a verifier: no `Debug` that shows it, no `Display`, no `PartialEq`, no `Clone`, wiped on drop (`Zeroizing`), and written once into a buffer of the exact size (the pieces are written twice, the first time only to measure), so that no half-grown copy is left by a reallocation. `Literal::quote` has no `replace`. `sql!` binds its result with `let`, so that its `format_args!` temporaries are not held across a caller's `.await`.
5. `blackbox/tests/structure_sql.rs` holds it with `syn`: every sender of SQL (`query`, `query_one`, `query_opt`, `query_raw`, `query_typed*`, `execute`, `execute_raw`, `batch_execute`, `simple_query`, `prepare`, `prepare_typed`, `copy_in`, `copy_out`, the executor's `simple`, a Held's `run` by its four arguments, also as a path call and inside a macro read by tokens) takes a literal, a `concat!` of literals and the named SQL macros, a `const` seen declared so, a name bound to one of those (scoped as Rust scopes it) or `.sql()` of a typed statement; no `format!`, `write!`, `push_str`, `+`, `+=`, `.concat()` or `.join(..)` of a text that reads as a statement outside the home; no `.replace` of a quote outside it; `Verbatim` made only in the counted places; nothing outside the home names `escape_identifier`, `escape_literal`, `__made` or `__shown`. Its exceptions are counted tables with a reason each, and they only shrink.

## What stays by hand, and why

The rows of `structure_sql.rs`, at the time of this decision:

- **A statement that is not a literal (6 rows):** four in `executor/wire.rs` (the wire writer frames a caller's `&str`, which the callers took from a `Verbatim` or a `Statement`; `end_transaction` chooses `COMMIT`, `ROLLBACK` and `DISCARD ALL` among literals by a `match`), `ingress.rs` `serve` (the request runner's `run` has four arguments too: not SQL) and `platform_db/steps.rs` `next_step` (`Step.sql` is a `&'static str` field, and the scanner does not trust a field name that is another type elsewhere).
- **`Verbatim` made (7 rows):** the gateway's Application statement, the Builder's migration statement, `TAKE_OVER_VM`'s statements composed by Postgres, the test rows file (two) and `standin.sql`, and the stand-in's own statement handed to the one sender.
- **Statement-like `format!` (6 rows, 14 sites):** three messages that are not SQL (a page title that begins `Revoke`, two messages that begin with a word that is also a verb), the stand-in file's text in `structure/standin.rs` (a column's default is the catalog's own SQL text; names go through `Ident::printable` and `Literal::printable`), and `tool/data_loss.rs`, which parses a text with `pg_query` and sends nothing.
- **A quote `.replace` (1 row):** `tool/mod.rs` `shell_word`, shell quoting, not SQL.

## Chosen by the agent

- `quote_literal` stays ours and not the crate's `escape_literal`, which for a text holding a backslash writes ` E'..'` where ours writes `'..'`: the statement's bytes would change. It is right on a connection whose `standard_conforming_strings` is on, which every connection of the program's own sets.
- The `&'static str` piece (a constant column name a `match` gives, a role's name), and `include_str!` of a repository file counting as a literal.
- The `printable` forms keep the stand-in's bytes: a control character in a name is `U&"..\XXXX"`, in a text `E'..\uXXXX'`.
- Passwords' columns: `credentials::Password::column` returns an `Ident`.
- The scanner trusts a `const`, a function or a field by its name only when every declaration of that name agrees.

## Statement texts that changed

Only the quoting of a name that was written bare or from a word:

- `tool/local/postgres.rs` (the local run's first set-up): `CREATE ROLE vm` and `ALTER ROLE vm PASSWORD '..'` are now `CREATE ROLE "vm"` and `ALTER ROLE "vm" PASSWORD '..'`. The role is the same, `vm` being lower case; the verifier is quoted by `Literal::quote` and a SCRAM verifier holds no `'`.
- `credentials.rs` (sealing an own database's passwords): `UPDATE own_databases SET platform_password = $2 ..` is now `SET "platform_password" = $2 ..`, and likewise `runtime_password` and `owner_password`: the same columns, quoted.

Every other statement is byte for byte what it was (the fingerprint of `own_db_schema.sql` and `vm_grants` in `own_db/mod.rs` is a unit test that holds it).

## Decided: prepared statements

**Chosen by the agent.** Measured, then built. Before the change every `client.query("text", ..)` of the platform database prepared the text again on each call (`tokio-postgres` 0.7.18, `to_statement.rs`: Parse and Describe, then Bind and Execute, two round trips).

**Measured** on 2026-11-30 with `platform_db/measure.rs`, an `#[ignore]`d test: `cargo test -p vibe --lib prepared_measure -- --ignored` writes `target/prepared-measure.txt` of the workspace. Conditions: the harness's Postgres 18 on the same machine over loopback, the dev profile, one connection, a statement of the shape of `tool_credentials::user_of`'s (against a table the test creates; the first run used `user_of`'s own text on the empty `tool_credentials`), 5000 sequential calls each after 500 warm-up calls, two rounds. Two runs of it, one of the first version (`~/vm-work/entropy/prepared-measure.txt`) and one with the three arms (`prepared-measure-2.txt`); the table is the second run's rounds 0 and 1, which differ by a few per cent:

| | mean | p50 | p99 |
|---|---|---|---|
| text sent each time | 420 us | 412 us | 543 us |
| prepared once on the connection | 180 us | 174 us | 252 us |
| through `platform_db::Client` | 184 us | 178 us | 251 us |

About 2.3 times as fast, 240 us a call. On a Postgres that is not on loopback the saving should be larger (a round trip less each call); not measured.

**The mechanism** is `platform_db/prepared.rs`: `Client` (what `Pool::run` and `Connection::client()` hand out) and `Transaction` (made by `Client::transaction()` and `build_transaction()`; `read_only_within` returns it). Both answer `query`, `query_one`, `query_opt` and `execute` with a text that is a `&'static str` (a literal or a `const`), prepare it once on the connection and send the prepared statement after that; the trait `Prepared` is those four methods, and a helper that runs on either takes `&impl Prepared` (`registry/rows.rs`, `own_db`'s `read_key` and `structure_rows`). There is no `Deref` to `tokio_postgres`: what a caller may do besides the four is written out (`batch_execute`, `simple_query`, `transaction`, `build_transaction` (with `Access`, an enum), `commit`, `rollback`, `is_closed`, `cancel_token`), and no module outside `prepared.rs` names `tokio_postgres`'s `Client`, `Transaction`, `TransactionBuilder` or `GenericClient` (`structure_sql.rs`). A text built at run time (a `Statement` with holes, a `Verbatim`) is not `'static` and does not compile in the four methods; it goes through `Transaction::unprepared()`, which prepares it for the one call and keeps nothing, so a verifier is never kept. `structure_sql.rs` also holds that nothing outside `prepared.rs` calls `prepare`, `prepare_typed` or `prepare_cached`, and that the program leaks nothing (`Box::leak`, `.leak()`).

- **Bound.** `MOST_PREPARED` = 512 texts a connection, at most 16 connections in the pool; every text is a `&'static str` of the program, so the number that can be asked for is the number of statements in it. When the cache is full a further text is prepared for that one call and not kept, which is what happened before.
- **Shared by the transactions of a connection.** The cache is an `Arc` held by the client and by each transaction it makes, behind a `parking_lot::Mutex` taken only to read or change the map, never across an `await`. A statement prepared in a transaction stays after a rollback (Postgres keeps prepared statements across it) and the client sends the same one. A prepare that fails in a transaction ends it as an unprepared call would have.
- **Gone with the connection.** The cache is the connection's field; a connection that is dropped (a timed-out operation, a closed one) or replaced takes it along, and a new connection starts empty.
- **A schema change.** A migration that changes the columns a kept `SELECT *` returns makes Postgres answer `0A000` "cached plan must not change result type" at Bind, before anything ran. Outside a transaction, and only for a statement that has result columns, the client forgets the text, prepares it again and sends once more; when preparing again fails the first error is the answer, and a second `0A000` is the caller's. The SQLSTATE is matched, not the message. **In a transaction there is no retry:** Postgres has ended the transaction with that error (every later statement is refused until the rollback; a test holds it), so the text is only forgotten and the error returned; the next transaction prepares it afresh. The program migrates its own platform database when it opens, before it serves, so this happens only for a connection opened before a step that changed the columns of a `SELECT *` it had already run (not found in the program today), and to one request at most. It cannot be shown that a preparing which fails after a first `0A000` is reachable (both analyse the same catalog), so that branch is held by reading, and the predicate (`again`) by a unit test.
- **What is still not prepared, and why.** A text built at run time: `oplog::whole`'s filtered select (a `sql!` with the filters in it), the one `UPDATE own_databases SET {column}` of `credentials.rs`, the migration run's `query_typed` of a Builder's own statement (`own_db/migrate.rs`). The simple protocol (`batch_execute`, `simple_query`), which has nothing to prepare: the `SET LOCAL` of `read_only_within`, the probe, the Builder's test rows. A text past the 512th of a connection. The executor's wire client for Applications' databases, which is separate and writes the protocol itself (no `prepare`).

**Coverage, read from the call chains** (before: the commit that first built the cache, which kept a statement only for a caller holding a `Client`; after: this one). Every text below is a literal or a `const`.

| statement | before | after |
|---|---|---|
| session create, refresh and sign-out (`oidc/sessions.rs`, in a transaction) | not (transaction) | cached |
| session lookups and renewal state (`oidc/sessions.rs`, on the client) | cached | cached |
| `tool_credentials::user_of` | cached | cached |
| tool-credential mint (`tool_credentials.rs`, transaction) | not | cached |
| Operation log `begin`, `finish`, `finish_refused` (`oplog.rs`) | cached | cached |
| Operation log `whole` (filters built with `sql!`) | not | not (run-time text) |
| usage batch (`usage.rs`, transaction) | not | cached |
| Application-log batch (`app_logs.rs`, transaction) | not | cached |
| own-database relay: batch write to the platform database (transaction) | not | cached |
| own-database relay: `read_mark`, `read_batch`, `delete_batch` on the relay's own connection | not (bare `tokio_postgres::Client`) | cached (the connection is long-lived and the texts are constants) |
| `registry::applications::standing` | cached | cached |
| `record_of` and the `registry/rows.rs` helpers (`GenericClient`) | not | cached (`Prepared`) |

**The pool stays ours.** `platform_db::Pool` (`platform_db/pool.rs`, 169 lines) is hand-written, and until now no record said why beyond its header and one line of `docs/architecture/task-pool.md` ("kept as the program's own ... the pools"); `deadpool-postgres` is not in `Cargo.lock`. Read from the code: the pool gives each connection a driver task owned by the connection and ended when it is dropped (`OwnedTask`, rule 6); every wait has its own timeout (checkout 5 s, connect 5 s, the operation 20 s, rule 7); a connection whose operation timed out is dropped, not handed back, since what it was doing is unknown; and the plan is a pool for each database and Access level with the same small interface. `deadpool-postgres` (its source was not read here, so this is from its documentation as remembered, not verified) has timeouts, a recycle step with a health check and a statement cache (`prepare_cached`); the cache is now built above, in the type the pool hands out. What it would hide or add: a task per connection it owns, its own manager trait to carry our `Client` wrapper and `OwnedTask`, and a recycle policy we would still have to write. **Not detected today (read from code, not run):** an idle connection that died. `take_idle` skips a connection whose `is_closed()` is true, which `tokio-postgres` sets when the connection task ends, so a server that closes or resets the socket is noticed at once; a connection that died with no close or reset (a dropped network) is not, and no probe runs before it is reused: its first request waits until the operation's 20 s timeout and fails with `DbError` (the connection is then dropped, not handed back), and `tokio-postgres`'s TCP keepalive idle default is 2 hours (read in its `config.rs`). A request that lands on such a connection fails once; no retry. This is a finding for a later batch, not changed here. **What would change the answer:** a pool per database and Access level that `deadpool` expresses without hiding the timeouts; or the dead-idle failure above proving to matter in use, where `deadpool`'s recycle check (or ours, a cheap `is_closed` plus a ping after an idle time) would be wanted, and writing it into our pool is smaller than swapping it. Chosen by the agent; rule 13 (a framework is not swapped inside a refactor) held.
