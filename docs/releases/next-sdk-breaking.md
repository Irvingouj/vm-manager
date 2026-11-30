# The SDK's breaking changes, for the next release's notes

A draft section (ADR 0031). Each change says what an Application's author wrote before, and what they write now.

## One error class: `PlatformError`

`Refused` and `OperationFailed` are gone. An operation the platform refuses, an operation that fails, and an answer the SDK cannot read all reject with a `PlatformError`.

Before:

```ts
import { OperationFailed, Refused } from "@vm/sdk";
try { await db.select().from(notes); }
catch (error) {
  if (error instanceof Refused && error.refusal.reason === "no-grant") { /* error.refusal.contact */ }
  if (error instanceof OperationFailed && error.kind === "database") { /* error.code is the SQLSTATE */ }
}
```

After:

```ts
import { PlatformError } from "@vm/sdk";
try { await db.select().from(notes); }
catch (error) {
  if (PlatformError.is(error, "no-grant")) { /* error.detail.contact, error.fix */ }
  if (PlatformError.is(error, "database")) { /* error.sqlstate, error.detail.message */ }
  if (error instanceof PlatformError && error.refused) { /* any refusal */ }
}
```

| Before | After |
| --- | --- |
| `error instanceof Refused` | `error instanceof PlatformError && error.refused` |
| `error instanceof OperationFailed` | `error instanceof PlatformError && !error.refused` |
| `error.refusal.reason` | `error.code` |
| `error.refusal` (the refusal as the host gave it) | `error.detail` (typed for `error.code`; the host's other members are kept) |
| `error.fix` | `error.fix` (a string for a refusal, `undefined` otherwise) |
| `error.kind` | `error.code` |
| `error.code` (the SQLSTATE) | `error.sqlstate` |
| `error.detail` (the host's error object) | `error.detail` (typed for the code) |
| `error.name === "Refused"` or `"OperationFailed"` | `error.name === "PlatformError"` |

`error.code` is a refusal reason or a kind of failure (the host's words, generated into the SDK), or one of the SDK's own: `unreadable` (the platform answered something the contract does not promise) and `unknown` (a word this SDK does not know: the platform is newer than the SDK; `error.detail.word` and `error.detail.raw` have what it said, and the operation is still refused or failed as it said). `PlatformError.is(error, "no-grant", "grants-unknown")` narrows `error.code` and `error.detail` to those codes.

`new PlatformError(...)` in Application code does not compile and throws a `TypeError`. A refusal that escapes `fetch` is still the `403` with `{ refusal, fix }`; any other escaping `PlatformError` is still the fixed `500`.

## Types

- Removed: `Refusal` (now `RefusalDetail`), `OperationError` (now `FailureDetail`), `OperationErrorKind` (now `FailureKind`).
- New: `ErrorCode`, `ErrorDetails`, `UnreadableDetail`, `UnknownDetail`, `UserIdentity`, `RefusalReason`, `ResourceKind`, `StatementReason`, `StructureWord`, `ChangeActor`.
- `LimitWord` and `AccessLevel` are now generated from the host's words; their members are as before.
- `RefusalDetail`: `kind`, `declared_kind` and `registered_kind` of `not-declared` and `not-registered` are `ResourceKind` (`"postgres" | "storage"`), not `string`.
- `FailureDetail` is a union by `kind`: `database` has `code: string`, `limit` has `limit: LimitWord`, `statement` has `reason`, `invalid-key` has `rule`.
- `Change["actor"]` is `ChangeActor`.

## A wrong-shaped answer throws; it no longer continues

The SDK checks every answer of the platform it reads. Where it used to go on with a guess it now rejects with a `PlatformError` of the code `unreadable`:

| An answer with | Before | After |
| --- | --- | --- |
| `ok: null` to a query, an execute or a history | empty rows, or `[]`, or a `TypeError` | `unreadable` |
| rows that are not a list, a row that is not a list of texts | `[]` | `unreadable` |
| no `types`, or not one for each column | values left as text | `unreadable` |
| no `columns` | rows as `{}` | `unreadable` |
| a Storage `list` with `ok: null`, or `folders` that are not strings | an empty page, or `[1, null]` | `unreadable` |
| a Storage `get` with no body | a `TypeError` | `unreadable` |
| a change of the history whose `kind`, `actor` or `structure.change` is not a word of the contract | the word as it came | `unreadable` |
| `tx.begin` with a missing or non-string `tx` | the callback ran, and `tx.commit` was sent with that `tx` | rejects before the callback runs |

An `unreadable` error reaches the code as itself, not inside Drizzle's "Failed query" error.

The bundler (`vm-sdk` tooling's `bundle`) with no output throws an `Error`; it was a `TypeError`.

## A statement is one operation: `sql`

The SDK no longer reads SQL to tell a read from a write. It sends the host one operation, `sql`, and the host's parser decides: a `SELECT` (with or without `WITH`, and a `VALUES` list) is a `query`, anything else an `execute`. The Operation log and the Authorization decision see `query` or `execute` as before. Differences an Application can see:

- A `VALUES (...)` or `TABLE` statement run through `sql` is a read (the old lexer sent it as a write).
- A statement Postgres cannot parse is classified by its first token: one that starts `select`, `with` or `(` is a read and fails at the database with its syntax error, as before; any other is a write. A text of several statements is a write (`select 1; delete from t` with only `read` Access is refused by the grant, as before), and a text with no parse tree is classified from its first 4 KiB.
- The `host-call` record of the log (`vibe logs`) names the operation `sql` for a statement; the Operation log still says `query` or `execute`.
- A host older than the SDK does not know `sql` and refuses it `unknown-operation`: deploy the platform before the Applications that carry this SDK.
- A refusal or failure whose shape the SDK does not know but whose word it knows rejects with the code `unknown` and keeps `refused` as the host said. `JSON.stringify(error)` of a `PlatformError` differs from the old classes'.
- A call with several wrong arguments says the sentence of one of them, and which one may differ from the old host's (the old order was fixed: `{sql: 1, values: 1}` said `values`; `{own: true, resource: 5}` said the target sentence; `{tx: "a", as: "bad"}` said the tx-with-target sentence; a Storage call with a wrong `key` and no `resource` said `resource`). The reason is `malformed` throughout; only the sentence may change.
- A call whose arguments are a list where an object belongs, or whose `body` is a list, is `malformed` (a derived reader took a list as the object).
- The host refuses arguments with an unknown member as `malformed` (it ignored them before); the SDK sends none.

Versions already deployed carry the old SDK in their bundle and go on sending `query` and `execute`, which the platform accepts as before.

## Package

`vocabulary.js` and `wire.js` are new files of the package; `types.js` (an empty module nobody imported) is no longer shipped. `@vm/sdk`'s exports are unchanged: `.` and `./runtime`.

## Stricter project settings

The `tsconfig.json` `vibe new` writes (and the SDK's own, and every fixture's) now has, besides `strict`: `noUncheckedIndexedAccess`, `exactOptionalPropertyTypes`, `noImplicitOverride`, `noFallthroughCasesInSwitch`, `noPropertyAccessFromIndexSignature` and `useUnknownInCatchVariables` (the last is part of `strict`, written out). An existing project is not changed; to take them copy the `compilerOptions` of a new project's file. What they ask of the code: an index into an array or a record is `T | undefined` (`rows[0]?.id`), an optional member is not given `undefined` on purpose, a member of a type with an index signature is read as `row["name"]`. The SDK's own types and exports are unchanged by this.
