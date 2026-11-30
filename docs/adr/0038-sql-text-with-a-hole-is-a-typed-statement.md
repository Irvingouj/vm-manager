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

## Not decided: prepared statements

Read from the code, not measured at run time. The platform database's pool (`platform_db::Pool`) holds up to 16 persistent `tokio_postgres::Client`s, and nothing calls `prepare`. In `tokio-postgres` 0.7.18 a `&str` statement is turned into `prepare::prepare(client, text, &[])` on every call (`to_statement.rs`): Parse and Describe, then Bind and Execute, two round trips and a Close when dropped, where `batch_execute` is one round trip on the simple protocol. The statements on a request's path are the session lookups (`oidc/sessions.rs`), `tool_credentials::user_of`, the Operation log's `begin`, `finish` and `whole` (`oplog.rs`), the usage and Application-log batches, the own-database relay's batch write and `registry::applications::standing`. The executor's own wire client for Applications' databases is separate and not covered. Whether to keep a prepared statement per connection is a later batch's to measure and decide; `Statement` and the constants are the texts it would key on.
