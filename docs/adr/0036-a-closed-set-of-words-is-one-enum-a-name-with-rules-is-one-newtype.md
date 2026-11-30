---
status: accepted
---

# A closed set of words is one enum, a name with rules is one newtype

Decided by the product owner's goal (one formal mechanism per concern, and a machine check that stops anyone doing it by hand again). How it is applied below is chosen by the agent.

## Why

Read from the code on 2026-11-30: a set of words (an Access level, an actor, an outcome, a kind of Resource, an operation) was written as a `&'static str` function, a hand `of(&str)` reader and inline literals compared by hand, in several places that could drift apart; the Access level existed twice (`registry::Access` and a pair of string functions). A name with rules (an Application's name, a Resource's name, a Group) was a `&str` checked by `check_name`, `is_resource_name` or `is_group` wherever somebody remembered to call it, and functions took two names of the same type in a row.

## Decision

1. A closed set of words is one enum made by `words!` (`crates/vibe/src/words.rs`): `word()`, `ALL`, `of()` and the serde rename come from one literal. `sql_words!` adds `FromSql` and `ToSql` for a set stored in a column; `Stored<T>` does the same for a set whose type lives in another crate. Callers hold the enum and call `.word()` only at the edge. The words are contract and did not change.
2. A name with rules is a newtype with a private field and one constructor that applies the rule and returns a `thiserror` type: `registry::ApplicationName` (`new` is strict; `shaped` accepts the platform's reserved names), `resources::ResourceName` and `resources::Group`. Serde goes through the constructor. There is `as_str` and `AsRef<str>`, no `Deref`. The old validators are called only by the constructors. Each newtype has a table test of accepted and refused strings.
3. Same-typed positional parameters become distinct types or a struct (`oplog::Pull`, `gateway::wire::Asked`).
4. `blackbox/tests/structure_values.rs` holds it with `syn`: word functions, hand readers, set words compared or matched as literals, functions with two text parameters named as names, the old validators, open fields of the newtypes, and a set written twice. Its exceptions are counted tables with a reason each, and they only shrink.

## Chosen by the agent

- The `authz` crate has no dependence on `vibe`, so `authz::AccessLevel` and `authz::Actor` are written by hand with the same members (`ALL`, `word`, `of`, serde); `structure_values` lists them as the hand sets and `words.rs` implements `Words` for them.
- `Stored<T>` exists because of the orphan rule. Its two `Box<dyn Error>` results are forced by the `FromSql` and `ToSql` traits and counted in `structure_errors.rs`.
- `platform_db::DbError` turns a `words::UnknownWord` into "unexpected answer from the platform database", so `words` stays before `platform_db` in the module order.
- The API's refusal `reason` is `answer::RefusalReason` (45 words, written once; `ApiError::reason` and `storage::directory::Refused::reason` return it). The tool reads a server's reason with `RefusalReason::of`, which is `None` for a word a newer server sent; `Refusal.reason` stays a text for that case and `Refusal::is` and `Ending::refused_for` compare against the enum.
- `migration_text::MigrationRule` is the set of rules a migration's text is refused for, and `own_db::VmState` the SQLSTATE words of the migrator's own exceptions.
- `user::UserId` (at most `MAX_NAME_BYTES`, no control characters), `version_number::VersionNumber` (positive, with `GoBack { from, to }` so the two are not transposed), `structure::Fingerprint` and `resources::connection::DatabaseHost` are newtypes with a constructor, a `thiserror` error and a table test taken from the validators they replace. The outbound `Host` is `outbound::Entry`, which already was the validated type. The oplog `Entry.version` and the runner's `InFlight.version` stay a `u64`: the runner is outside this change.
- The creation form's `name` is read by serde into `ApplicationName`, and the two refusals (`invalid-name`, `reserved-name`) are kept by `CreateIn::into_name`. `tool/test_users.rs` holds `UserId`, `Group` and `ResourceName`, not texts; `Resources::grant` takes `&ResourceName` and `&Group`.
- Kept as text, in the counted tables: `calendar.rs` (an RFC 3339 grammar), `log.rs` (an event's name to its level), `storage/mod.rs` (an open registry of file extensions), and `which(host, application)` in the local server (a request's raw `Host`). The word-literal table is empty. `structure_values.rs` also counts every function with ONE text parameter named `application`, `resource` or `group`; what remains is SQL binding, text read from a request, a path or a form at an edge, and the newtypes' own constructors, listed by file with the reason, and the count only shrinks.
- `ApplicationName` lives in `application_name.rs` (re-exported by `registry`), because `own_db`, `gateway` and others come before the registry in the module order. It is validated once at each edge: the ingress host label, the sign-in's `signs_in_to`, the sealed sign-in state, a row loaded by the registry or the own-database store (an invalid row is skipped), the dashboard and API handlers, the gateway's `application_name(&InFlight)`, and the local run's manifest. The runner and `main.rs` keep text, with a text entry point "after #100".
- `User` is `{ id: String, groups, private marker }` built only by `User::new(UserId, groups)`: the runner reads `in_flight.user.id` as a `String` for `RequestHead.user_id` and cannot be edited here, so construction proves the id valid and the field stays text until #100.
- `structure_values.rs` widened (a word inside `Some(..)`, a tuple, `if let`, `matches!`, a string method or a table of words; `cfg(any(test, ..))` is code; a file is test code only when its `mod` line says `cfg(test)`; `Option<&str>`, `Cow<str>`, `Arc<str>` and `impl AsRef<str>` are text; `access`, `kind` and `level` as text parameters; a text field named like a name). What it found is rowed with a reason per group in the file, and counted: the tables only shrink. A refusal of 409 or 413 that carries any reason word, known or not, ends with exit 1 (`tool/deploy.rs`).
