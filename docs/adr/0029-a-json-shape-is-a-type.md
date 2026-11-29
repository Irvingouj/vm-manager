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
- **A log record is a type** that says its event's name and its level: `log::record(&impl Record)`. The table of levels by name in `log.rs` goes; a record's level is beside its members.
- **Held by a test**: `blackbox/tests/structure_json.rs` reads the source and fails on `json!`, on `serde_json::Value` and `Map`, and on `.get("..")` beside them, outside `open.rs` and a list of exceptions named and counted in it, which only shrinks.

## What was considered

- **Keep hand reading where a refusal's sentence is pinned by a test.** That was the agent's first proposal; the product owner refused it. The sentences are not a contract anybody depends on, and each hand reader is a place where a member's name is a string.
- **Keep every byte** (sorted members, as `json!` wrote them). It forces every type to declare its members alphabetically and forbids tagged enums and `flatten`; it buys nothing while the only reader of those bytes is a test that parses them.
- **A schema language** (JSON Schema, with types generated from it). The types are the schema; what the SDK needs of them is generated from the Rust types (the SDK's own decision record).

## What this costs and what is left

- About fifteen batches, each a subsystem, each reviewed by an agent that did not write it.
- `boundary.rs`, the engine and the runner pass a `Value` between Application code and the gateway, and `main.rs` and the runner make log records with `json!`: they are being rewritten by ADR 0024 and are exceptions the test counts until then. `tool/project_tools.rs` is the other end of the tool's child-process protocol, which waits for the same reason.
- Where a request's body is read on a route that moves to `axum` (its own decision record), the reading is the extractor's and is done once, there.
