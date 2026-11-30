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
- Still text, in the counted tables: protocol words that other crates or the SDK read (the engine, runner and boundary compare operation names), the API's create form body, and deep `&str` plumbing of names behind the constructors and extractors. User ids, hosts and version numbers are not newtypes yet.
