---
status: accepted
---

# Errors are `thiserror` types, and a known library does a known job

Decided by the product owner on 2026-11-29, in the work of the branch `entropy/reduction`: error handling is one way in the whole project, on the `thiserror` crate and never `anyhow`; and where the industry has a de facto library for a problem, the program uses it instead of its own copy. How each is applied below is chosen by the agent. Nothing an outsider can observe changes by this decision: every text that is printed, logged or answered is the text it was.

## Why

Read from the code on 2026-11-29 (the package `vibe` without the engine and the runner, which ADR 0024 is rewriting): 97 functions answered `Result<_, String>`, 25 `Result<_, &'static str>`, 7 `Result<_, ()>`, 3 a tuple; no type implemented `std::error::Error`; about 36 enums and structs were errors in all but name, each with its own word function and no `Display`; and three places compared an error's text. An error that is a `String` cannot be matched, says nothing of where it came from, and is turned into another `String` at each level with `format!`. Each module had found its own way, so nobody writing a new function knew which to follow.

The same question, asked of helpers: the program wrote its own hex, its own percent-encoding, its own constant-time comparison, its own quoting of an SQL identifier and its own reading of DER, each beside a crate already in the build that does it.

## What is decided

### Errors

- **An error is a type that derives `thiserror::Error`**: an enum with a variant for each thing that can fail, or a struct, with `#[error("...")]` giving its words. A conversion between error types is `#[from]`. No `anyhow`; no `Result<_, String>`, `Result<_, &str>` or `Result<_, ()>`; no `Box<dyn Error>` of our own (hyper's bound on a body's error excepted); no `impl std::error::Error` written by hand.
- **A text with no structure is still a type.** Where a module makes dozens of one-off sentences that no caller tells apart (a form's refusals, a certificate's faults), the error has a variant that holds the text (`#[error("{0}")]`). A variant a literal would only move the literal; the day a caller needs to tell one from another, it becomes a variant of its own, in that module.
- **The words an outsider reads are not `Display`.** A refusal's `reason`, the Operation log's `error`, a log record's word are a method of the type (`reason()`, `as_str()`, `why()`), matched exhaustively. `Display` is for a person. Nobody compares an error's text.
- **A refusal that is a normal outcome is not an error.** What the gateway answers Application code (`gateway::Refusal`), the Authorization decision's reason (`authz::Reason`; that crate stays without dependencies), a page that says no, the tool's `Ending` and `Exit`: these are results, and do not implement `Error`, so that nobody sends one up with `?`.
- **An error never shows a secret** (rule 9). A field that could hold a credential, a connection string or a database's own message that its reader is not shown already is neither printed by `#[error]` nor a `#[source]`.
- **Held by a test**: `blackbox/tests/structure_errors.rs` reads the source and fails on the forms above, with the exceptions that remain named in it and counted, so that the list only shrinks.

### Libraries

- **Where a crate is the de facto answer and behaves the same for every input the program handles, the program uses it**, behind the module that is that thing's one home (`docs/architecture/module-map.md`), so that callers do not change and the choice can.
- **Where the crate behaves differently, the program keeps its own and says why beside it.** Read on 2026-11-29: `form_urlencoded` and `percent-encoding` pass on a broken `%` escape that the API refuses; `time` reads a leap second and a long fraction that the API's times refuse; the HTML escapers write `'` another way than the pages do; `postgres-protocol`'s literal quoting writes `E'..'`; `cookie` parses a header the program must pass on byte for byte. Each of these would change what an outsider sees.
- **A framework is not swapped inside a refactor.** A template engine for the pages, `axum` for the routing, `cap-std` for Storage's directory: each changes an outside surface or the shape of a subsystem, and is a decision of its own (`docs/architecture/task-pool.md`, "Waiting for a decision"). The program's log was such a decision and was taken the same day: ADR 0028 puts it on `tracing` with the record's bytes kept.

## What was considered

- **`anyhow`.** Right for a program whose errors are printed and forgotten. Here an error decides an HTTP status and a reason, or an exit code, and the black-box tests assert them: the caller must match the kind. `anyhow` also prints the whole chain of causes, which rule 9 cannot allow unseen.
- **`thiserror` only for new code.** Two ways side by side for years; the point is one.
- **An enum variant for every sentence.** Some six hundred literals moved from where they are said into attributes far from it, with a large chance of changing one by accident and no caller that tells them apart. Taken where a sentence has parts or a caller branches; the text-carrying variant elsewhere.
- **One crate-wide error.** Every module's error would be the same type, which hides who spoke, and it would sit under everything in the module order.

## What this costs and what is left

- `thiserror` is a direct dependency (it was in the build already, through others).
- `main.rs`, the engine, the runner and `tool/project_tools.rs` are being rewritten by ADR 0024 and are not changed here. Where `main.rs` receives a retyped error into its `Result<(), String>`, a `From<TheError> for String` marked `TRANSITIONAL` stands beside the type; the structure test counts them, and they go when `main.rs` is retyped.
- The harness (`blackbox`) is test code and keeps its `Result<_, String>`.
