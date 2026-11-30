---
status: accepted
---

# A JSON shape is a type, read and written by serde

Decided by the product owner on 2026-11-29: no JSON is read by walking a `serde_json::Value` (`.get("x").and_then(Value::as_str)`) and none is written as an ad hoc `json!({..})`. Every JSON shape the program reads or writes is a Rust type that derives `Serialize` and `Deserialize`, and its writer and its reader share that type. All of it, not a part. How it is applied below is chosen by the agent.

The same day the product owner loosened what a change may touch, because nobody uses the product yet and the more robust code is preferred: the order of an object's members, the words of a message a person reads, and leniency that was an accident (a member given twice, a member nobody knows) may change. A status, a `reason`, an exit code, the name of a log event or of a member, an Operation log field, stored data and every security property may not, without a decision of their own.

## Why

Read from the code on 2026-11-29 (the package `vibe` without what ADR 0024 is rewriting): 463 `json!` and about 448 hand reads beside some 130 derived types; 145 shapes in all (`~/vm-work/entropy/json-inventory.md` at the time; the task pool carries what matters of it). The API's answers were mostly types already, and the tool and the Dashboard took them apart by member name again: one contract written twice, as strings, where the compiler sees neither. The Operation log's entry was a map of eighteen members built in one file and read by hand in three. One answer (`POST /v1/tool-credentials`) had two writers that disagreed about its bytes.

## What is decided

- **A shape is a type, in the module that writes it.** An answer's body is `*View`, a request's body `*Body`, a file `*File`, what Application code passes `*Args`, a token's part `*Claims` or `*Header`, a log record `*Record`. The reader imports the writer's type; a reader that needs fewer members still names it. The API's shapes are in `api::wire`, the gateway's in `gateway::wire`, OIDC's in `oidc::wire`, the log's in `log::records`, what only the tool writes in `tool::wire`.
- **The members are in the order the type declares**, which is the order a reader of the contract would expect, not sorted. A black-box test reads an answer as JSON and never compares its bytes.
- **A closed set of words is an enum** with `#[serde(rename_all = ..)]`, never a `String` (the access levels, the outcomes, the kinds, the reasons): the wire's word is written once, on the variant.
- **Reading what is not trusted** (what Application code passes, a request's body, a provider's token, a file a person edits) is `Deserialize` too: derived, with `#[serde(deny_unknown_fields)]` unless the shape is somebody else's (a provider's token carries members we do not know), and with a name's or a bound's check in the member's own type (`TryFrom`, a newtype), so that a value that was read is a value that is valid. A member given twice is refused. The refusal an outsider gets keeps its status and its `reason`; its sentence comes from the module's error type (rule 12) and may name the member and what was wrong in serde's words, never the value.
- **Content that is passed through is a member typed `Open`** (one type, in `crates/vibe/src/open.rs`): a row's cell, a column of type `json`, a value an Application stored. It is never a parameter or an answer of its own, and its doc comment says why it is open.
- **A log record is a type** that says its event's name and its level (`log::report(&impl Record)`, with `const EVENT` and `const LEVEL`), one type for each event name. The table of levels by name in `log.rs` stays only for the nine call sites of four files still naming their events until #100 (ADR 0028); nothing else in the program writes a record with `json!`.
- **One reader.** A struct is read from JSON the program did not just make through `crate::open::read` (an object only: a derived struct reader also takes a sequence, so `["storage", "read"]` would read as a Resource) or, from a held value, `Open::to_object`; a list or an `Open` through `read_any`. `structure_json.rs` counts every other `serde_json` reader by name, which only shrinks.
- **A file the tool writes and reads** (`dev.json`, `state.json`, the Storage marker) is read strictly, and every file the first release wrote reads (a test holds the bytes of v0.1.4). A file a person edits (`storage.json`) is read by one reader (`tool::pull::read_storage_file`) with the leniency the contract gives it: members it does not name are ignored and a member that is not text is not there.
- **Held by a test**: `blackbox/tests/structure_json.rs` reads the source and fails on `json!`, on `serde_json::Value` and `Map`, and on `.get("..")` beside them, outside `open.rs` and a list of exceptions named and counted in it, which only shrinks.

## What was considered

- **Keep hand reading where a refusal's sentence is pinned by a test.** That was the agent's first proposal; the product owner refused it. The sentences are not a contract anybody depends on, and each hand reader is a place where a member's name is a string.
- **Keep every byte** (sorted members, as `json!` wrote them). It forces every type to declare its members alphabetically and forbids tagged enums and `flatten`; it buys nothing while the only reader of those bytes is a test that parses them.
- **A schema language** (JSON Schema, with types generated from it). The types are the schema; what the SDK needs of them is generated from the Rust types (the SDK's own decision record).

## What this costs and what is left

- About fifteen batches, each a subsystem, each reviewed by an agent that did not write it.
- `boundary.rs`, the engine and the runner pass a `Value` between Application code and the gateway, and `main.rs` and the runner make log records with `json!`: they are being rewritten by ADR 0024 and are exceptions the test counts until then. `tool/project_tools.rs` is the other end of the tool's child-process protocol, which waits for the same reason.
- **Named exceptions (counted in `structure_json.rs`, outside the folders another effort converts), each a value of no fixed shape or the evidence that a type cannot do it:**
  - `check.rs` (the statement check, 12 `Value`, 9 `.get`, 1 `to_value`): it walks `pg_query`'s whole parse tree by node kind and key (`SelectStmt`, `funcname`, `relname`..) as JSON. A typed walk is not feasible: read from `pg_query-18.1.0`, `NodeEnum::nodes()` is a hand-written walk that descends only into a chosen set of nodes (`_ => ()` for the rest, `node_enum.rs`), so it would miss calls in nodes it does not list, and an exhaustive walk of its own would be some 170 variants with all their fields, which prost's generated structs give no reflection to write. The walk fails closed (a key it expects and does not find refuses the statement), `pg_query` is pinned (`=18.1.0`), and a test asserts every key it reads is in the tree of a statement that has it.
  - `tool/test_users.rs` (`vibe.dev.json`, 13 `.get`, 1 `Value`, 2 readers): the contract wants every key a person put there kept in its place and unknown members written back; a typed struct drops both, so the file is held as an ordered tree and each member read by name, with the exact sentences the contract pins.
  - `outbound/request.rs` (1 `Value`): the one parameter of `read`, the arguments the engine's boundary hands over; they are read as types there (a struct with `deny_unknown_fields` through `ObjectOnly`, member readers that give a `Given`, one reader that chooses the problem in the order of the members), as `gateway/args.rs` reads the other operations, and `structure_json.rs` holds that file to the same checks as the gateway's. The `Value` goes when `boundary.rs` and the engine are typed.
  - `executor/{mod,wire}.rs`, `structure/catalogs.rs`, `own_db/history.rs`: the cells of a database's rows are values; the cell readers are in `open.rs` (`cell_text`, `cell_flag`, `first_row_texts`). `own_db/history.rs` still gives the gateway a `Value` (`HistoryAnswer`, one `into_value`) until the gateway holds `Open`.
  - `registry/admin.rs` (`AdminApplication.declared_access`) waits for the API's merge; `tool/client.rs` and `tool/mod.rs` (`Reply.json`) are read as a `Value` by `tool/browser.rs` and its tests, until that file is converted.
  - `tool/data_loss.rs` reads a drizzle snapshot as a stream with a visitor, never holding it; `tool/drizzle.rs` only checks that a file is JSON; `resources/connection.rs` and `tool/credential_file.rs` read what is sealed or secret and wait for the secrets' effort.
- Where a request's body is read on a route that moves to `axum` (its own decision record), the reading is the extractor's and is done once, there.
