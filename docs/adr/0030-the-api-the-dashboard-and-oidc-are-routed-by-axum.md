---
status: accepted
---

# The API, the Dashboard and OIDC are routed by axum; the connection and an Application's request stay ours

Decided by the product owner on 2026-11-29: the program stops matching routes and reading queries, forms, bodies and headers by hand where a framework does it. `axum`, with `tower` and `tower-http`, routes the platform's own surfaces. How it is applied below is chosen by the agent, from a design study of the same day (`~/vm-work/entropy/axum-design.md` at the time; this record carries what matters of it).

## Why

Read from the code on 2026-11-29: 30 path patterns of the API in a hand-written `Route` enum (38 pairs of method and path), 14 of the Dashboard and 7 of OIDC matched in `match` statements; the method tested inside each handler; nine hand readers of a query, thirteen of a JSON body and four of a form; a refusal built at about seventy call sites from a status and two strings. Each is a place where a new route can forget a check the others make, and many agents will add routes.

## What is decided

- **`Router` is used as a `tower::Service`, never `axum::serve`.** `server.rs` stays whole: it bounds the connections, bounds the TLS handshake, ends a connection that lives too long (not while a body is being sent), resets a connection whose body was cut, drains with a deadline and owns every task. `axum::serve` does none of these and detaches its tasks (rules 3, 6, 7).
- **A new module `hosts`** (after `dashboard`, before `server`) is the one small service written by hand: it opens the request's span, reads `Host` once, and hands the request to the API's router, the Dashboard's, OIDC's, or the Application path, and writes the `request` record. axum routes on a path and a method; this program routes first on the host, and each host refuses in its own kind of answer (JSON, a page, plain text).
- **An Application's request never enters axum.** `Pump`, `Sent`, `SentControl`, the removal of credentials and cookies and the copying of headers stay as they are: a body of up to 5 GiB is fed from the connection only when the code asks, and is never held whole (the product owner's decision of 2026-11-22).
- **A route is registered once**, in the `routes()` function of its surface, with its method. A handler never tests a method or a path.
- **A handler's input comes through extractors**, written once: who is calling (`Caller`, `Signed`, `Administrator`; on the pages `SessionUser`, `Viewer`), names in the path as types that can only hold a valid name, `ApiQuery<T>`, `ApiJson<T>`, `ApiForm<T>`, each over a type that derives `Deserialize` (ADR 0029).
- **One error type a surface**: `ApiError` (a `thiserror` enum; `status()` and `reason()` are exhaustive matches, rule 12; one `IntoResponse` writes the envelope, `Retry-After` on a `503`, `Allow` on a `405`) and `PageError` for the pages. A status and a `reason` are written there and nowhere else.
- **The order of refusals the contract gives is kept**: the body is read, bounded and timed, by a layer before routing decides anything (so `too-large` comes first, as today); an administrators' path refuses someone else whatever the method; a path under an Application answers `not-found` for an unknown Application before `method-not-allowed`. Each is a unit test on the router (`oneshot`, no socket) beside the black-box files that pin it.

## What stays by hand, and why

| Kept | Why |
|---|---|
| `ApiJson` instead of `axum::Json` | `Json` answers `415` without a content type and `422` for a wrong shape where the contract says `400 malformed`, and its error's text can repeat a value: a password in a Resource's body must never be printed (rule 9). Ours names the member and the place, never the value. |
| `ApiQuery` instead of `axum::extract::Query` | `Query` takes a broken `%` escape as text; the contract refuses it. The raw query is checked by `percent` first; the reading itself is serde's. |
| A name in a path is read as sent | `Path` decodes `%61` to `a`; a name is never written with an escape, and what is not a name stays `not-found`. Segments that may hold an escape (a Group, an outbound entry) are decoded by `percent`, strictly. |
| `UniqueMap` for a map in a body | A derive keeps the last of two members with one name; Declared access with a Resource named twice must be refused, not decided by the last. |
| The readers of `Authorization`, the stand-in's headers, `Cookie`, `Origin` and `Sec-Fetch-*` | Each refuses a repeated or malformed header that a typed-header crate takes; they are security rules, each in one module, now called from an extractor or a layer. |
| No `TraceLayer`, no `TimeoutLayer`, no `RequestBodyLimitLayer` | The log is `crate::log::record` (rule 14); every wait already has its own bound and a layer would add a `408` the contract does not have; our bounded read answers the envelope. |

## Chosen by the agent

- `HEAD` on the API stays `405` (axum would answer it as `GET`): no change for an outsider.
- A panic in a handler is answered `500` `internal` by `CatchPanicLayer` and written as a new log record `handler-panicked`; today the connection just ends. Rule 4 still forbids the panic.
- Unknown members of a body: as ADR 0029 and issue #103 say (refused, as each body moves to its type); unknown query parameters stay ignored.
- The body is still read before authorization (the contract's order). Reading it after would spare the server up to 16 MiB from a caller who will be refused, and swap `413` and `403` where both apply: not done here.
- `Ingress` keeps its fields, and `server::serve` builds `hosts` from it, so that `main.rs` (ADR 0024's, being rewritten) is not edited; taking the API's state out of `Ingress` waits for that.

## Held by a test

`blackbox/tests/structure_http.rs` reads the source and fails on: `.route(` outside a surface's `routes()`; `form_urlencoded`, `split('&')` or `serde_json::from_slice` of a request in `api/`, `dashboard/` and `oidc/` outside the extractors; a refusing `StatusCode::` in `api/` outside the error type; a `reason` word written twice; `axum::Json`, `axum::serve`, `tower_http::trace` anywhere. Exceptions are named and counted in it and only shrink.

## What this costs

- New crates in the build: `axum` (without its server), `axum-core`, `tower`, `tower-http`, `matchit`, `serde_urlencoded`, `serde_path_to_error`, `sync_wrapper`, and the `service` feature of `hyper-util`. The tool is the same binary: the first batch (axum 0.8.9 with `matched-path` only, tower with `util`; eight packages new to the lock) made the debug build 1,315,528 bytes larger, 0.71% (measured by the implementing agent on 2026-11-29; the release build was not measured).
- Nine batches: `hosts` with everything falling through to the old path; the API's identity and extractors; the API in four families; OIDC; the Dashboard; then `api/route.rs`, `api/query.rs` and most of `api/forms.rs` are deleted and the structure test and the rules are added.
- **axum finishes an answer itself**: at the top of a `Router` it adds `Content-Length` when the body's size is known and the header is absent, and gives `HEAD` an empty body. While a surface still falls through to the old path (the first batch), `hosts` puts the old path's answer back as it was (`restore`), so nothing changes. A route that has moved to an axum handler takes axum's behaviour: a `HEAD` whose answer has no body then carries `Content-Length: 0`, where hyper alone wrote none. That is a header nobody was promised the absence of; the contract says so when the first route moves, and `restore` goes with the last fallback.
- What axum does that this record assumes (the `405` fallback and its layers, the form of `Allow`, how `Path` decodes) was written from its documentation; the first batch pinned each with a unit test against the real crate (`hosts.rs`, `axum_facts`), and each was as assumed. `Query` on a broken escape and `CatchPanicLayer` are pinned when their features are switched on.
