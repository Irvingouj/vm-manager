---
status: accepted
---

# Every Rust rule has a record and a machine check

Rules 1 to 3 are the product owner's. Rules 4 to 10, their wording and the way each is held were chosen by the agent, in the spirit of the product owner's goal of 2026-11-29: one formal mechanism for each concern, and a machine check that stops anyone doing it by hand again.

## Why

AGENTS.md has 32 Rust rules. Rules 11 to 32 each came with a decision record (0027 to 0040) and a structure test. Rules 1 to 10 were older: they were written into AGENTS.md and into the workspace's lint table, and no record said which lint holds which rule or what part of a rule only review holds. Many agents build here in parallel, and a rule that only review holds is a rule an agent can break without anything failing. This record is the one place that says, for every rule, where it was decided and what fails when it is broken.

## Decision

Rules 1 to 10 are held as the table says. A rule is changed by changing this record (or the record the table names) in the same commit as AGENTS.md and the check.

| Rule | What fails when it is broken | What only review holds |
|---|---|---|
| 1. Never `unsafe` | `unsafe_code = "forbid"` in `[workspace.lints.rust]` (a `forbid` cannot be lifted by an attribute). | nothing |
| 2. Minimize `clone` | Clippy, denied in `[workspace.lints.clippy]`: `clone_on_ref_ptr` (a cheap clone is written `Arc::clone(&x)`), `redundant_clone`, `implicit_clone`, `unnecessary_to_owned`, `needless_pass_by_value`. | The comment that says why owned data is copied on a request's path: no lint can tell a request's path from another. |
| 3. Never an unbounded channel | `disallowed_methods` and `disallowed_types` in `clippy.toml`: the unbounded constructors and types of `tokio`, `std`, `futures`, `crossbeam`, `flume` and `async_channel`. | That a bounded queue's bound and its behaviour when full are stated beside it. |
| 4. No panic on the serving path | Clippy, denied: `unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented`, `indexing_slicing`, `string_slice`, `exit`; tests are let through by `clippy.toml` (`allow-*-in-tests`). `Row::get` and `Uuid::new_v4`, which panic, are banned by `clippy.toml` and `structure_classes.rs`. | nothing |
| 5. No lock held across an `await`, no blocking call on an async worker | Clippy, denied: `await_holding_lock`, `await_holding_refcell_ref`. `std::thread::sleep` is banned in the program by `clippy.toml` (added with this record; the one test that needs it says `#[expect]`). The locks are `parking_lot`'s (rule 23). | A blocking call other than a sleep (a long computation, a synchronous file read) on an async worker: the program sends those through `spawn_blocking` or the Storage backend's own threads (ADR 0019), and nothing but review tells a slow call from a fast one. |
| 6. Every spawned task has an owner | `clippy.toml` bans `tokio::task::spawn` and `spawn_local`; a task is started by `task::OwnedTask::spawn` or a `JoinSet` its owner holds (ADR 0033). `let_underscore_future` and `let_underscore_must_use` are denied, so a handle is not dropped by `let _`. | nothing |
| 7. Every wait has a timeout | `structure_classes.rs` fails on a loop around a sleep outside `wait.rs` (`SLEEP_LOOPS_ALLOWED`, counted); a body is read by `body::read` with its time (rule 17, `structure_http.rs`); an HTTP client call is `crate::client`'s (rule 25); a database wait is the pool's (ADR 0038). In the rig, `structure_rig.rs` holds the same for `blackbox::wait`. | That a new kind of wait (a new socket, a new child process) is given its bound: no check knows every future that can wait. |
| 8. No `as` cast that can truncate or change sign | Clippy, denied: `cast_possible_truncation`, `cast_possible_wrap`, `cast_sign_loss`. | nothing |
| 9. A credential is a type that does not print | Rule 18 and `structure_classes.rs` (ADR 0033): a secret-named field is a `Hidden`, no hand `Debug` or `Display` over one, counted `expose` calls. | That a new secret is named like one; the check reads names. |
| 10. No `#[allow]` without a reason | Clippy, denied: `allow_attributes_without_reason`. In the rig, `structure_rig.rs` fails on any `allow` attribute. | nothing |

Rules 11 to 32, for completeness (each row is decided in the record it names and held by the test it names; AGENTS.md says what the test reads):

| Rules | Record | Machine check |
|---|---|---|
| 11, 12, 13 | 0027 | `structure_errors.rs` |
| 14 | 0028 | `structure_log.rs` |
| 15 | 0029 | `structure_json.rs`, `clippy.toml` (axum's `Json`) |
| 16 | 0032 | `structure_rows.rs`, `clippy.toml` (`Row::get`) |
| 17 | 0030 | `structure_http.rs`, `clippy.toml` (axum's readers) |
| 18 to 25 | 0033 | `structure_classes.rs`, `clippy.toml` (randomness, `std` locks, `tokio::fs`) |
| 26 | 0034 | `structure_html.rs` |
| 27 | 0035 | `structure_config.rs`, `clippy.toml` (`std::env`) |
| 28 | 0036 | `structure_values.rs` |
| 29 | 0037 | `structure_states.rs` |
| 30 | 0038 | `structure_sql.rs` |
| 31 | 0039 | `structure_time.rs` |
| 32 | 0040 | `structure_shapes.rs` |
| The modules depend one way | 0026 | `structure_modules.rs` |
| The SDK is one TypeScript program | 0031 | `sdk/check.js` (run by `npm test`), `structure_facts.rs` |
| The rig: waits, lints, people, helpers (a top-level function of two test files with the same body of 12 tokens or more has one home in `blackbox/src/`) | this record | `structure_rig.rs` (`HELPERS_TWICE_ALLOWED`, counted, empty) |

Rule 12 (a word an outsider reads is a method, not `Display`) and rule 13 (a known library does a known job) are held in part: `structure_errors.rs` and `structure_values.rs` hold the forms a check can read (a hand `impl Error`, a set word compared as a literal, a reason written twice), and which library is the de facto one is a judgement recorded in ADR 0027 and ADR 0033 for each case.

Each lint of the first table was seen to fail on 2026-11-30: a probe module with one violation of each (an `unsafe` block, a clone of an `Arc` by `.clone()`, a redundant clone, an argument taken by value and not consumed, an unbounded channel, `unwrap`, `expect`, `panic!`, `todo!`, `unimplemented!`, `process::exit`, an index, a string slice, a `parking_lot` guard held across an `await`, `std::thread::sleep`, `tokio::spawn`, `let _ =` on a future, the three casts, an `#[allow]` with no reason, and also `std::sync::Mutex`, `Uuid::new_v4` and `std::env::var`) was added to `crates/vibe`, and `cargo clippy -p vibe --lib -- -D warnings` refused it with 26 errors, one or more for each. The probe was not committed.

## What was considered

- **A record for each of rules 1 to 10.** Ten records that each say "clippy lint X is denied" would be ten files to keep true. One record with one table is read at once and changed in one place.
- **Leaving rules 1 to 10 in AGENTS.md only.** Then nothing says what part of a rule is not machine-held, and an agent takes a green run for the whole rule.
- **Banning every blocking call for rule 5.** Clippy has no lint for "blocks"; a list of banned functions (`std::fs::*`, `std::net::*`) would ban what `crate::disk` and the tool, which is not async, rightly call. The sleep is banned because nothing in the program has a reason to call it.

## Consequences

- A new rule is not added to AGENTS.md without a row here or a record of its own, and a check.
- The column "What only review holds" is the honest list of what a green run does not prove. It is expected to shrink, not to grow.
