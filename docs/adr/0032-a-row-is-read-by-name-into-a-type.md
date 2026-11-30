---
status: accepted
---

# A row is read by the names of its columns, into a type that reads itself

Decided by the product owner's goal of 2026-11-29 (one formal mechanism per concern, nothing done by hand where a mechanism exists). How it is applied below is chosen by the agent.

## Why

Read from the code on 2026-11-29: 317 reads of a `tokio_postgres::Row` outside the engine, the runner and the files ADR 0024 is rewriting, each by the position of a column (`row.get(3)`) or by a name held in a variable. A position breaks silently when a statement gains a column; `Row::get` panics on a wrong type (rule 4); a row's columns were read in the middle of the function that used them, so a second reader of the same statement copied the positions.

Reading by label has one trap, found while doing this: a bare name in `ORDER BY` resolves to the statement's output column before the input column. `oplog`'s `at`, `resources`' `created_at` and `own_db/history.rs`' `id::text AS id` were labels of that kind. The last one already made the history's tie-break sort by text before this change (`'9' > '10'`); qualifying it (`change_history.id DESC`) fixes that. Every labelled statement was audited for a bare `ORDER BY`, `GROUP BY`, `HAVING`, `DISTINCT ON` and window clause.

## What is decided

- **A column is read by a string literal naming its label**, through `platform_db::column(row, "name")` or `row.try_get("name")`. A column the statement computes, or that would repeat in a join, gets an `AS` label.
- **`Row::get` is forbidden by type**: `clippy.toml` disallows `tokio_postgres::Row::get`.
- **A function that reads two columns or more is the body of an `impl platform_db::FromRow for` a row type**, beside the statement that makes it. `FromRow` is our own trait: `fn from_row(&Row) -> Result<Self, Self::Error>`, where `Error: From<tokio_postgres::Error>` (`DbError` for the platform's tables, `tokio_postgres::Error` for the Applications' own databases). `all`, `Count` and `Id` are its three helpers. About 64 types implement it.
- **A closed set of words read from a column is an enum that implements `FromSql`** once, through its one reader of words: `oplog::Actor` and `Outcome`, and `resources::StoredLevel` (a newtype, because `authz::AccessLevel` is foreign and the orphan rule forbids the impl). An unknown word is a `DbError` ("unexpected answer from the platform database"), which `From<tokio_postgres::Error> for DbError` unwraps from the driver's error.
- Bare names in `ORDER BY`, `GROUP BY` and `HAVING` of a labelled statement are qualified.

## What stays by hand, and why

| Kept | Why |
|---|---|
| Our own `FromRow` instead of `postgres-from-row` 0.5.2 | Checked with `cargo fetch` and a lock diff: it adds 7 packages (`darling` x3, `fnv`, `ident_case`, `postgres-from-row`, `postgres-from-row-derive`) and its `from_row` panics on a bad column, where ours returns the error (rule 4). Our trait is ten lines and needs no derive. `Cargo.lock` is unchanged by this record. |
| `FromSql` impls return `Box<dyn std::error::Error + Sync + Send>` | The trait forces that type (rule 11 allows none of our own). `structure_errors.rs` names the four files and the count of that exception (oplog 2, resources 1). |
| The one `try_get(name)` in `platform_db::column` | It passes the caller's literal on; it is the single named exception in `structure_rows.rs`. |
| The engine, the runner, `main.rs`, `boundary.rs`, `tool/project_tools.rs` | ADR 0024 is rewriting them; they are not read by the test until it is done. |

## Held by a test

`blackbox/tests/structure_rows.rs` reads the source (files only) and fails on a `try_get` whose first argument, or a `column(` whose second, is not a string literal (character-level masking of comments, strings and `'"'`), and on a function reading two or more columns outside an `impl FromRow for`. Exceptions are named and counted (none today) and only shrink. `Row::get` is `clippy.toml`'s. Unit tests in `oplog.rs` and `resources/mod.rs` read an unknown actor, outcome and Access level from a real row and assert the `DbError`. That `ORDER BY` is qualified is not held by a test.

## What this costs

- Counts: positional or variable-named reads 317 to 1 (the one in `column`, passed on); functions reading many columns outside a `FromRow`, none.
- No new crates. The binary grows by the code of about 64 small impls.
- A new statement is written with a row type beside it: a line or two more than `row.get(0)`, once.
