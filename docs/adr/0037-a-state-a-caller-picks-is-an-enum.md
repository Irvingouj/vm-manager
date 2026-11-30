---
status: accepted
---

# A state a caller picks is an enum, never a bool

Decided by the product owner's goal (one formal mechanism per concern, and a machine check that stops anyone doing it by hand again). How it is applied below is chosen by the agent.

## Why

A `bool` parameter says nothing at the call site (`end(held, true)`, `switched(user, name, false, body)`), two of them in a row can be transposed without the compiler noticing, and a struct of two bools that depend on each other can say a state that is not one. Measured on 2026-11-30 with a rough `git grep` (single-line signatures only, so a floor): 63 functions took a `bool` parameter and 163 lines were a `bool` member in `crates/vibe/src` and `crates/authz/src` before the work; 16 and 96 after it, the rest being wire shapes, independent facts and the files that are not ours to edit yet (below). The part the grep cannot see (closures, aliases, generics, variants, `Option<bool>`) is what the test reads.

## Decision

1. A state a caller picks is an enum whose variants name the cases (`Switch::{Disable, Enable}`, `Finish::{Commit, Rollback}`, `Start::{Resume, Fresh}`, `Format::{Words, Json}`, `Loss::{Allowed, Refused}`, ...). The words, the JSON, the log fields, the SQL and the stored data did not change: an enum converts to and from the bool or text at the edge, and a wire shape that is a bool stays one in its serde type.
2. A `const X: bool` generic is replaced by a marker type with an associated enum (`ChangeIn<OfContributors>`, `ChangeIn<OfSharing>`).
3. The wrappers made only to let an old caller keep passing a bool (`Held::end`, `OwnDatabases::pool_or_problem`, `percent::decode`) are deleted with their last caller.
4. `blackbox/tests/structure_states.rs` holds it with `syn`: bool parameters (closures, `fn` types, `impl Fn`), aliases of bool, `Vec<bool>`, slices and arrays, tuples, `Option<bool>`, generic bounds, `const X: bool`, enum variants and structs with two or more bools and `#[serde(skip)]` members. Its exceptions are counted tables (`PARAMS`, `OPTIONS`, `STRUCTS`) with a reason each, that fail both ways, so they only shrink. It has a self-test for each spelling.

## What stays and why

- `PARAMS`: the `Gateway` trait's `operate` and `fetch` and `Activity::of`, `app_logs::Collected::printed`, `engine/host.rs`, `runner/host.rs` and the `watch` channels of `bool` made by `runner/mod.rs` (`engine/mod.rs`, `ingress.rs`): all are called by or give a type to the runner, which the work on a process per Application (#100) owns. They go with it.
- `STRUCTS`: independent facts (`authz::Question`, `ApiRoute`, `Live`, `Facts`, `PageRoute`, `Probed`, `Written`), clap `Args` flags that are the command line's contract (`LoginsArgs`, `GenerateArgs`), `Itself` and `PendingCallBody` (built by files after #100), and `ChangeArgs<const EVERYONE: bool>`, named as `ChangeArgs<true>` by main.rs; it is the clap surface only and converts to `Entries` at once.
- `OPTIONS` is empty.

## Chosen by the agent

- The enums are written by hand where they are a parameter the program alone picks; a closed set of words that is on the wire or in a column is a `words!` enum (ADR 0036), and where both exist the `words!` one is the one kept (`dashboard::pages::Relation`, `executor::Limit`).
- Marker types, and not enum const generics (not stable), carry the `ChangeIn` list.
- The test reads syntax and not types, so a bool hidden behind a type from another crate is not seen; an alias in the program is.
