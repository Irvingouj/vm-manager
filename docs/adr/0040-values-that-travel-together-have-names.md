---
status: accepted
---

# Values that travel together have names

Chosen by the agent, in the spirit of ADRs 0036 and 0037 and of the product owner's goal of 2026-11-29 (one formal mechanism per concern, held by a machine check).

## Why

Tuples such as `(String, bool)`, `(Vec<_>, usize)` and `(a, b, c)` passed between functions hid what each member was. Destructuring by position let a caller swap two members of one type without the compiler noticing, and a `bool` in a pair said a state without a name. A scan of `crates/vibe/src` and `crates/authz/src` with `syn` (2026-11-30) found 51 tuples of three or more members, or of two of one type, in 30 files, and 53 public pairs whose members have roles, in 36 files.

## Decision

Rule 32 of `AGENTS.md`:

- A tuple of three or more members, or of two members of one type, is a struct with named fields, in a signature, a field, a type alias, a `const` table or a map key.
- A tuple struct or tuple variant with three or more unnamed fields, or two of one type, is the same (`ApiPath::GroupAccess` and `Opened::Values` became named fields).
- A pair of two different types is a local pairing only. In a `pub` or `pub(crate)` signature or field, where the members have roles, it is a struct. `(HeaderName, HeaderValue)` is exempt where the code is ours end to end.
- A `(bool, ..)` member is an enum as well (rule 29): `Origin`, `GitEnd`, `TaskState`, `Left`.
- A tuple that is serialised keeps its exact encoding: `TableName` and `SentHeader` through `#[serde(from = "[String; 2]", into = "[String; 2]")]`; `FetchedHeader` through a hand `Serialize`, because `into` needs `Clone` and would copy every header of every fetch answer.
- A new type goes in a module that precedes its users in the module map: `TableName` is in `structure`, which precedes `own_db` and the tool.
- `blackbox/tests/structure_shapes.rs` holds it, with a self-test for each spelling and counted exceptions that only shrink.

## What was done

All but eight of the 104 became structs with named fields (for example `TableName`, `Definition`, `GrantsPage`, `FileDone`, `Walked`, `Placed`, `SentHeader`, `CaptureRow`). The wire bytes of every serialised tuple are as they were.

## What is left

Nothing (2026-11-30). When this was decided six tuples and two public pairs waited in the engine, the runner, `boundary.rs`, `ingress.rs`, `tool/project_tools.rs` and `storage/bodies.rs`; they are named structs now (a header the boundary carries is a `HeaderText`, a mask a `Mask`, a taken stream a `TakenStream`, a body taken for sending a `Sending`), and the runner's answer carries `(HeaderName, HeaderValue)`, the one pair the rule allows. `structure_shapes.rs`'s `WIDE` and `ROLES` are empty.

## Consequences

Call sites read by field name. A `bool` in a pair became an enum where it named a state. Nothing an outsider can observe changes: every JSON text, header, log line and exit code is as it was.
