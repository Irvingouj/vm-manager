---
status: accepted
---

# The program's log is made through `tracing`

Decided by the product owner on 2026-11-29: observability is unified and improved on the de facto `tracing` library. How, below, is chosen by the agent. It amends ADR 0027, which had left `tracing` as a decision of its own: this is that decision.

## Why

The program's log is a contract (`blackbox/CONTRACT.md`): one JSON object a line on standard error, written whole and in order, never dropped; the black-box tests read it. It was written by 125 lines of its own (`log.rs`) from some 107 call sites. That left three things undone that the ecosystem does for whoever is on it: a record had no level, so an operator could not ask for the failures alone; a record made on a request's way through the program named its request only where a programmer had passed the id by hand (four kinds of record of some eighty); and what the libraries the program is built on report (the JavaScript runtime through `tracing`, rustls and the Postgres client through `log`) went nowhere, because no subscriber existed.

## What is decided

- **`log::report(&impl Record)` is the front door** for the program's own records: a record is a type in the module that makes it, which says its event's name and its level (`const EVENT`, `const LEVEL`, written by `log::record_type!`), with one type for each event name. There is no other door: the by-name `log::record(event, fields)` and its table of levels `log::level_of` were removed on 2026-11-30, when their last callers (`main.rs`, the engine and the runner) became record types, and `structure_log.rs` refuses a by-name call in any file, in any form of import. Behind it a record is a `tracing` event of the target `vibe::record`, at a level, and **one `tracing_subscriber` layer writes every line**: it puts `event`, `time_ms`, the record's fields and (below) a span's fields together, keys in byte order as before, and writes the line on the thread that made it, under the same lock, to standard error or to the local run's bounded file. No writer thread and no queue: the contract's order and its backpressure are kept by writing in place.
- **The fields do not travel as text.** `tracing`'s fields are scalars; a record's are any JSON. The record's object is left in a slot of the thread and taken by the layer, which runs on that thread before the event returns; it is serialized once. Measured in a debug build, 200,000 records into a sink that discards: 6.4 to 6.6 µs a record before, 6.6 after (through text and back it was 12.7).
- **Each record has a level**: its type's, and `VIBE_LOG` names the least level written; unset, everything is, as before. `listening` is always written.
- **The level of an event is chosen, and the table of them is the record.** The contract gives the levels in prose (a failure is `error`, something refused or dropped and lived through is `warn`, the ordinary course is `info`), which no test can apply to a name. `structure_log.rs` holds the table `EVENTS` (every event the program makes, with its level) and reads it both ways against the source (syntax trees: every `record_type!` and `impl Record`); adding an event or changing a level is a line of that table, seen in review. A record that cannot be read there fails the test and is never skipped, a record may not write a member called `event` or `time_ms` (the line puts its own and would drop it), and an event the contract does not name is in the table `UNDESCRIBED`, which only shrinks.
- **A request is a span.** Ingress opens it with the request's id, and the layer gives `request` to every record made inside it that does not carry one. Records made on the engine's threads carry theirs by hand, as before: a span does not cross to another thread or, after ADR 0024, another process.
- **No formatter of `tracing-subscriber` is ever installed**: a line on standard error that is not a record breaks the contract. The Builder's tool gets no tracing of its own: what it prints is a contract of another kind.
- **Dependencies**: `tracing` (in the build already), `tracing-subscriber` with `registry` and `std` only (it brought `sharded-slab` and `thread_local`).

## What was considered

- **`tracing-subscriber`'s JSON formatter.** Another shape (`fields` nested, `timestamp`, `level`), so every reader of the log would change.
- **Native `tracing` fields at each call site.** The nested values would need `valuable`, which is behind an unstable flag, or be turned to text; and 107 sites would be rewritten to say what they say now.
- **Passing the finished line through one event.** A pipe with nothing in it: the level filter, the span's fields and other sources' events would each have had to be built beside it.
- **A non-blocking writer.** Records could be lost or come out of order; the contract says they are not.

## What a dependency says is not written (chosen by the agent, 2026-12-01)

The layer writes the events of the target `vibe::record` and nothing else; an event of any other target (hyper's, rustls's, a library's with no target of ours) is dropped, and no `log` bridge is installed. This stays.

- **Why.** The log is a contract of named events: each has a name the contract gives, typed fields and a level fixed in `structure_log.rs`'s `EVENTS`, and a new name is not added without a product decision. A dependency's event has none of that: its target and its text are the dependency's, change with its version, and may carry values (the Postgres client prints statements and their values at `debug`). Writing them as they come would put lines on standard error that the contract does not name; writing them as a record would be a new event name.
- **What there is to drop today** (run 2026-12-01, `cargo tree -p vibe -e normal,build --target all -i tracing --depth 1`): only the vendored runtime and the program itself use `tracing`. hyper 1.12 is built without its `tracing` feature (the root `Cargo.toml` asks for `server`, `client`, `http1`); axum without its default features. rustls and the Postgres client speak through `log`, not `tracing`; rustls's `logging` feature is not on in the program's build (`cargo tree -p vibe -e features,normal,build -i rustls` names no `logging`; only the black-box rig's `ureq` turns it on), and `tracing-log`, the bridge, is not in `Cargo.lock`. So hyper and rustls give the layer nothing to drop now; the guard is for the day a feature or a new dependency starts to.
- **What it costs.** A warning a dependency gives through `tracing` or `log` is not seen in the log, by an operator or by a test.
- **What holds it.** The unit test `log::tests::an_event_of_another_target_writes_nothing` (`crates/vibe/src/log.rs`): a `warn` of target `rustls`, an `error` of target `vibe::elsewhere` and an `info` with no target of ours write no line.
- **What would change it.** A record `dependency` with its own contract text and level, a bound on what its message may hold, and the product owner's word for the new event name; for the libraries that speak through `log`, the bridge `tracing-log` as a dependency.

## What is left

- **What the vendored runtime reports** is the one part of the section above still to be looked at again: its events are made in the engine, which ADR 0024 moves into a process of its own with its own standard error; whether that process writes them is decided with that work (`docs/architecture/task-pool.md`, L4).
- Nothing of the by-name records: every record is a type (2026-11-30), `main.rs`'s, the engine's and the runner's included.
- A record whose fields cannot be written as JSON (not expected: the types hold text and numbers) is written with the one member `unwritten`, never empty.
