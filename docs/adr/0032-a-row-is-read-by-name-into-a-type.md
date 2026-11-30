---
status: accepted
---

# A row is read by the names of its columns, into a type that reads itself

Decided by the product owner's goal of 2026-11-29 (one formal mechanism per concern, nothing done by hand where a mechanism exists). How it is applied below is chosen by the agent.

## Why

Read from the code on 2026-11-29, at commit f2714da: 317 reads of a `tokio_postgres::Row` outside the engine, the runner and the files ADR 0024 is rewriting. What was counted, by a script (`~/vm-work/rows/count.py` at the time; the definition is here): in each file of `crates/vibe/src` outside those, with everything from the first `#[cfg(test)]` on and line comments left out, each `.try_get(` whose first argument is not a string literal, each `column(` whose second argument is not one, and each `row.get(N)` (also `found`, `made`, `counted`, `r`) by a number. After the change the same count is 1: the name `platform_db::column` passes on. Another measure gives another number: a grep of the lines with `try_get` or `column(` at f2714da gives 293, because it counts reads by a literal name too and does not count `.get(N)`. Neither is the number of reads in the program. A position breaks silently when a statement gains a column; `Row::get` panics on a wrong type (rule 4); a row's columns were read in the middle of the function that used them, so a second reader of the same statement copied the positions.

Reading by label has one trap: a bare name in `ORDER BY` resolves to the statement's output column before the input column. One statement had it, and it was there before this change: `recorded` in `own_db/history.rs` selected `id::text AS id` and ordered by bare `id`, so its tie-break among changes of one instant was by text (`'9'` after `'10'`). Qualifying it (`change_history.at DESC, change_history.id DESC`) fixes that. The other labels this change adds (`oplog`'s `time`, `resources`' `created_at` and the rest) were chosen not to collide while writing it. Every labelled statement was audited for a bare `ORDER BY`, `GROUP BY`, `HAVING`, `DISTINCT ON` and window clause, by reading, and no test holds it.

## What is decided

- **A column is read by a string literal naming its label**, through `platform_db::column(row, "name")` or `row.try_get("name")`. A column the statement computes, or that would repeat in a join, gets an `AS` label.
- **`Row::get` is forbidden by type**: `clippy.toml` disallows `tokio_postgres::Row::get`. A simple query's row (`SimpleQueryRow::get` and `try_get`, a position only) cannot be banned by clippy for the program alone, because the `blackbox` harness in the same workspace reads them; `structure_rows.rs` bans the names `SimpleQueryRow` and `SimpleQueryMessage::Row` in the program instead.
- **A function that reads two columns or more is the body of an `impl platform_db::FromRow for` a row type**, beside the statement that makes it, and a function outside such an impl takes no `Row` (`row: &Row`, `|row: &Row|`, `: &[Row]`): what remains allowed is one read of a named column of a row the function got from its own query, and the three places of `platform_db/mod.rs` that are the reader itself (`column`, `all`, and the trait's `from_row`). `FromRow` is our own trait: `fn from_row(&Row) -> Result<Self, Self::Error>`, where `Error: From<tokio_postgres::Error>` (`DbError` for the platform's tables, `tokio_postgres::Error` for the Applications' own databases). `all`, `Count` and `Id` are its three helpers. About 64 types implement it.
- **A closed set of words read from a column is an enum that implements `FromSql`** once, through its one reader of words: `oplog::Actor` and `Outcome`, `resources::ResourceKind` and `StoredLevel` (a newtype, because `authz::AccessLevel` is foreign and the orphan rule forbids the impl), `registry::List` and `EntryKind` (the kind of an entry of a list), and, in the own database's migrations, `CaptureRule`. An unknown word is a `DbError` ("unexpected answer from the platform database"), which `From<tokio_postgres::Error> for DbError` unwraps from the driver's error. Two keep what the program did (`EntryKind`, whose unknown kind was already an error, and `CaptureRule`, below) and two change it: `ResourceKind` used to send an unknown stored kind to the `postgres` branch (`_ =>`), and `ListedEntry` took any list word but `contributors` for `shared_with`; both now fail the read. No stored row can differ: `application_entries.list` and `.kind` have a CHECK, and `resources.kind` has none but only `ResourceKind::name`'s two words are ever written (`register.rs`, the only insert). `CaptureRule` keeps what happened before: the rules are those `own_db_schema.sql` (part of the program) writes, a word outside them reads as `Unknown` and is refused as an internal problem. What is free text stays `String`: names, descriptions, emails, hosts, digests, and the `kind` and `actor` of a recorded change, which the history writes into its answer as they are stored.
- Bare names in `ORDER BY`, `GROUP BY` and `HAVING` of a labelled statement are qualified.

## What stays by hand, and why

| Kept | Why |
|---|---|
| Our own `FromRow` instead of `postgres-from-row` 0.5.2 | Checked with `cargo fetch` and a lock diff: it adds 7 packages (`darling` x3, `fnv`, `ident_case`, `postgres-from-row`, `postgres-from-row-derive`) and its `from_row` panics on a bad column, where ours returns the error (rule 4). Our trait is ten lines and needs no derive. `Cargo.lock` is unchanged by this record. |
| `FromSql` impls return `Box<dyn std::error::Error + Sync + Send>` | The trait forces that type (rule 11 allows none of our own). `structure_errors.rs` names the files and counts that exception: `oplog.rs` 2, `resources/mod.rs` 2, `registry/types.rs` 2, `own_db/migrate.rs` 1, one for each `FromSql` impl. |
| The one `try_get(name)` in `platform_db::column`, and `column`, `all` and `from_row` taking a row | They are the reader itself: `NAME_PASSED_ON` and `ROW_TAKERS_ALLOWED` in `structure_rows.rs` name them, and the test fails if one stops being there. |
| The engine, the runner, `main.rs`, `boundary.rs`, `tool/project_tools.rs` | ADR 0024 is rewriting them; they are not read by the test until it is done. |

## Held by a test

`blackbox/tests/structure_rows.rs` reads the source (files only; comments, strings and `'"'` are masked at character level) and fails on: a `try_get` (as `.try_get(` or `Row::try_get(&row, ..)`) whose name argument, or a `column(` whose second argument, is not a string literal (the one body that passes its name on is `platform_db::column`, and the test fails if it no longer does); `column as ..` on an import; a function that reads two columns or more outside an `impl FromRow for` (the header matched exactly: `FromRow`, `platform_db::FromRow` or `crate::platform_db::FromRow`, generics allowed); a typed `Row` binding outside such an impl, outside the three named places; `SimpleQueryRow` and `SimpleQueryMessage::Row`; and brackets it cannot follow. `MANY_READS_ALLOWED` and `ROW_TAKERS_ALLOWED` name an exception with its exact count and only shrink (the first is empty, the second holds the three places). The test's own unit tests have a sample for each of these. `Row::get` is `clippy.toml`'s. Unit tests in `oplog.rs` and `resources/mod.rs` read an unknown actor, outcome, Resource kind and Access level from a real row and assert the `DbError`. That `ORDER BY` is qualified is not held by a test.

## What this costs

- Counts: positional or variable-named reads 317 to 1 (the one in `column`, passed on; defined above); functions reading many columns outside a `FromRow`, none.
- Behaviour that changes, both of no consequence to an outsider: the order of the changes of one instant in `vibe local change-history` is by number and no longer by text (a defect fixed); and the text of a failed column read is tokio-postgres's own, which is for a person to read, not a word anyone compares (rule 12).
- No new crates. The binary grows by the code of about 64 small impls.
- A new statement is written with a row type beside it: a line or two more than `row.get(0)`, once.
