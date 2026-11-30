---
status: accepted
---

# One mechanism for each recurring concern, held by a structure test

Decided by the product owner's goal of 2026-11-29 (one formal mechanism per concern, nothing done by hand where a mechanism exists). How it is applied below is chosen by the agent. Each class is enforced by `blackbox/tests/structure_classes.rs`, which reads files only, keeps a count of exceptions that can only shrink, and has a unit test on sample text for each reader.

## What is decided

- **A secret is a `hidden::Hidden<T>`** (over `zeroize::Zeroizing`): it does not print, is wiped on drop, and is compared in constant time (`subtle`) inside `hidden`. Stored shapes use its serde-transparent form. No hand `Debug` that shows a secret, no hand overwrite, no `==` on secret bytes outside `hidden.rs`, no bare `String` field named like a secret.
- **The session MAC is `IdentityKey::tag`**, once for each domain; a Postgres-backed library test holds it equal to the SQL expression.
- **Sealed sign-in state has a layout type** (`oidc/under_way.rs`: `ApplicationLayout`, `ToolLayout`) with writer and reader together.
- **Randomness comes from `random`** (getrandom), with one `NoRandomness` error; a v4 uuid is built from its bytes.
- **A conversion is a crate's or a home's**: base64 by the `base64` crate, Crockford base32 by `data-encoding`, `host:port` by `host_port::split`. `http::uri::Authority` and `url::Url` were tried and accept what the strict parsers refuse, so ours stays (evidence in the tests of `host_port` and `outbound/entry.rs`).
- **The never-called address ranges are two tables** in `outbound/address.rs`, checked against an oracle built for each family in the tests. Ranges the IANA registry lists and the tables do not refuse are written from knowledge, not fetched, and are not verified.
- **A file lands through `disk`**: named modes, and `write_atomic` (the strongest promise of the four writers that existed).
- **A lock is `parking_lot`'s**: no poisoning, no hand recovery; waits use `try_lock_for`.
- **"At most once in this time" is `throttle::Throttle`.** Left as they are, with the reason that they keep more than one mark: the shares, server and directory throttles.

## What is left, and why

Not done because the files are outside what this change may touch (listed with file and line in the report of the change): the remaining std locks and conversions in `tool/local/dev.rs`, `tool/local/control.rs`, `tool/local/postgres.rs`, `tool/local/run.rs`, `tool/local/download.rs`. These are counted exceptions in `structure_classes.rs` and only shrink.

Not done: one HTTP client helper for `oidc/http.rs`, `tool/client.rs`, `tool/local/download.rs`, `tool/local/control.rs`, `outbound/wire.rs` (the shared part is the handshake, the send, `http_drive::until_answered` and a `Limited` body read; the errors, timeouts, streaming bodies and redirects differ), and the hyper server for `tool/browser.rs`. Both are still to do.
