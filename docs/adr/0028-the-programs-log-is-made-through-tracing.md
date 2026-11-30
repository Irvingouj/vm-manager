---
status: accepted
---

# The program's log is made through `tracing`

Decided by the product owner on 2026-11-29: observability is unified and improved on the de facto `tracing` library. How, below, is chosen by the agent. It amends ADR 0027, which had left `tracing` as a decision of its own: this is that decision.

## Why

The program's log is a contract (`blackbox/CONTRACT.md`): one JSON object a line on standard error, written whole and in order, never dropped; the black-box tests read it. It was written by 125 lines of its own (`log.rs`) from some 107 call sites. That left three things undone that the ecosystem does for whoever is on it: a record had no level, so an operator could not ask for the failures alone; a record made on a request's way through the program named its request only where a programmer had passed the id by hand (four kinds of record of some eighty); and what the libraries the program is built on report (the JavaScript runtime through `tracing`, rustls and the Postgres client through `log`) went nowhere, because no subscriber existed.

## What is decided

- **`log::report(&impl Record)` is the front door** for the program's own records: a record is a type in the module that makes it, which says its event's name and its level (`const EVENT`, `const LEVEL`, written by `log::record_type!`), with one type for each event name. `log::record(event, fields)` remains only for the callers the work on a process per Application (#100) owns (`main.rs`, `runner/mod.rs`, `runner/host.rs` and `engine/mod.rs`), whose files and counts `structure_log.rs` holds exactly and which it refuses to see in any other file, in any form of import. Behind either door a record is a `tracing` event of the target `vibe::record`, at a level, and **one `tracing_subscriber` layer writes every line**: it puts `event`, `time_ms`, the record's fields and (below) a span's fields together, keys in byte order as before, and writes the line on the thread that made it, under the same lock, to standard error or to the local run's bounded file. No writer thread and no queue: the contract's order and its backpressure are kept by writing in place.
- **The fields do not travel as text.** `tracing`'s fields are scalars; a record's are any JSON. The record's object is left in a slot of the thread and taken by the layer, which runs on that thread before the event returns; it is serialized once. Measured in a debug build, 200,000 records into a sink that discards: 6.4 to 6.6 µs a record before, 6.6 after (through text and back it was 12.7).
- **Each record has a level**: its type's, or for a record made by name a row of `log::level_of` (which holds the events of the counted by-name callers and no others, `structure_log.rs` holds it), and `VIBE_LOG` names the least level written; unset, everything is, as before. `listening` is always written.
- **The level of an event is chosen, and the table of them is the record.** The contract gives the levels in prose (a failure is `error`, something refused or dropped and lived through is `warn`, the ordinary course is `info`), which no test can apply to a name. `structure_log.rs` holds the table `EVENTS` (every event the program makes, with its level) and reads it both ways against the source (syntax trees: every `record_type!` and `impl Record`, and the by-name callers' rows of `level_of`); adding an event or changing a level is a line of that table, seen in review. A record that cannot be read there fails the test and is never skipped, a record may not write a member called `event` or `time_ms` (the line puts its own and would drop it), and an event the contract does not name is in the table `UNDESCRIBED`, which only shrinks.
- **A request is a span.** Ingress opens it with the request's id, and the layer gives `request` to every record made inside it that does not carry one. Records made on the engine's threads carry theirs by hand, as before: a span does not cross to another thread or, after ADR 0024, another process.
- **No formatter of `tracing-subscriber` is ever installed**: a line on standard error that is not a record breaks the contract. The Builder's tool gets no tracing of its own: what it prints is a contract of another kind.
- **Dependencies**: `tracing` (in the build already), `tracing-subscriber` with `registry` and `std` only (it brought `sharded-slab` and `thread_local`).

## What was considered

- **`tracing-subscriber`'s JSON formatter.** Another shape (`fields` nested, `timestamp`, `level`), so every reader of the log would change.
- **Native `tracing` fields at each call site.** The nested values would need `valuable`, which is behind an unstable flag, or be turned to text; and 107 sites would be rewritten to say what they say now.
- **Passing the finished line through one event.** A pipe with nothing in it: the level filter, the span's fields and other sources' events would each have had to be built beside it.
- **A non-blocking writer.** Records could be lost or come out of order; the contract says they are not.

## What is left

- **What the libraries report** is still written nowhere: the layer has the place for it, and the events are refused there. The runtime's events are made in the engine, which ADR 0024 moves into a process of its own with its own standard error; rustls and the Postgres client speak through `log`, which needs the bridge `tracing-log` and a bound on what a message may hold (the Postgres client prints statements and their values at `debug`). To be done after ADR 0024's work, as a record `dependency` with its own contract text (`docs/architecture/task-pool.md`).
- `main.rs`, the engine and the runner call `log::record` by name (nine call sites, eight events), as before, and are not changed until #100. Every other record, in the API, the Dashboard, OIDC, Ingress, credentials, TLS and the rest, is a type (2026-11-30). The function `record` and the table `level_of` are marked for removal after #100 and go with the last of those callers.
- A record whose fields cannot be written as JSON (not expected: the types hold text and numbers) is written with the one member `unwritten`, never empty.
