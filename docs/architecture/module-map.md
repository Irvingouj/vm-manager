# The modules of the program, and which way they depend

The package `vibe` (`crates/vibe`) is one crate: the platform program (`vibe serve`) and the Builder's tool are the same binary. Inside it the modules have a direction. This file says it, and `blackbox/tests/structure_modules.rs` reads this file and the source and fails when they disagree.

## The rule

**A module depends only on modules listed before it.** The list below is in that order: what is at the top knows nothing of the program, what is at the bottom puts the program together.

- A new module is added to the list at the place its dependences allow. The check fails for a module that is not listed, and for a listed one that no longer exists.
- A new dependence that points down the list (on a later module) fails the check. Either the thing depended on is in the wrong module (move it up to where both can reach it: that is how `hex`, `task`, `answer` and the names in `origin` came to be), or the module's place in the list is wrong and can change without making a cycle.
- What counts as a dependence: a path beginning `crate::<module>` in a module's code, outside comments and outside its `#[cfg(test)]` module at the end of a file.
- `main.rs` is above everything and is not in the list.

## The order

<!-- module-order:begin -->
- `clock`: the one reader of the system clock, microseconds and milliseconds since 1970, an error when it cannot be read.
- `throttle`: "at most once in this time": when something was last done.
- `wait`: waiting for something outside the program (a process, a server, a lock, a file): `until(deadline, pause, probe)`, the one polling loop; what happens inside the program wakes its waiter instead.
- `open`: the one type for a JSON value of no fixed shape, always a member of a typed shape (ADR 0029); a query's cells and rows are made of it (`Open::text`, `integer`, `number`, `TRUE`, `FALSE`, `array`), read by `Open::cell` (`CellRead`) and moved into an answer by `Open::with_member`.
- `words`: the one macro for a closed set of words (`words!`), used by the modules that have one; its `Stored` and `UnknownWord` read a set that lives in another crate (ADR 0036). The names with rules have one home each: `application_name::ApplicationName` (re-exported by `registry`), `resource_name::ResourceName` and `resource_name::Group` (re-exported by `resources`).
- `scheme`: the URL schemes the program speaks (`Scheme`: `https`, `http`), one set, which `origin` re-exports and `config` reads a scheme by.
- `hidden`: a value never shown: the one secret type, overwritten when dropped, and the one comparison of secrets.
- `config`: the one configuration: the environment read once into typed settings (a path, a key that does not print, a level, a pair of files), each a value or an error that names the variable and never its value; no other module reads the environment (ADR 0035).
- `log`: the program's log, one JSON record per line.
- `hex`: bytes as lower-case hex, the one encoder.
- `random`: randomness from the operating system, the one source, and the one error when there is none, and the record of it (`RandomnessFailed`, with what the randomness was for).
- `disk`: the modes of the program's files and folders by name, and the one write that lands whole or not at all.
- `http_drive`: driving a hyper client connection beside the answer read from it.
- `client`: the parts of an HTTP/1.1 client call: TLS with the trust passed in, hyper's handshake, one request and its answer read whole to a bound.
- `calendar`: points in time and lengths of time: `Timestamp` (from the clock, a `timestamptz` column, RFC 3339 text; written as JSON in one form), `Interval` (a `Duration` bound as a Postgres `interval`), seconds to a civil date and back.
- `body`: reading a bounded request body within a time bound.
- `percent`: percent-encoding and strict percent-decoding of UTF-8 text.
- `query`: the one reader of a query's or a form's text as a serde type (`+` a space, a broken escape refused anywhere, a parameter named twice refused, the others ignored), generic over the caller's error; the API's `ApiQuery` and the pages' `PageQuery` and `PageForm` call it (ADR 0030).
- `route_table`: what the API's and the pages' routes are built of: `Taking` (the methods a route takes, the refusal of the others, whether `HEAD` is `GET`'s), `allow_header`, `register` (a path and its forms with an empty segment) and `segment` (a capture as sent, the empty one included) (ADR 0030).
- `api_path`: the API's paths written once: `ApiPattern` (what the server registers, one variant a route), `ApiPath` (the concrete path a client requests, its parts encoded as segments, `pattern()` the variant it is of) and `shape` (the queries those paths take, the one type the server reads and the tool writes, over `query::write`); `api::routes` and the tool both go through it (ADR 0030).
- `host_port`: `host[:port]` split in two, the one splitter, which keeps an IPv6 address in brackets whole.
- `user`: a User, as the platform knows one (`UserId`, and `ProviderGroup`, a Group as the identity provider sent it, kept apart from `resource_name::Group`).
- `version_number`: a Version's number (positive, never 0) and `GoBack`, the two numbers of a going back, named (ADR 0036).
- `task`: a spawned task and the value that owns it; the one place the program calls `tokio::spawn` (`clippy.toml` bans it elsewhere).
- `signals`: the signals that end a run (`SIGINT`, `SIGTERM`, `SIGHUP`), listened for through `tokio::signal::unix`: the one place.
- `statement`: a statement without its values, for the Operation log.
- `origin`: the addresses a browser reaches and the one writer of an address's text (`Address`), the names under the domain that are the platform's own, and the rule that refuses a request from another origin.
- `application_name`: an Application's name, its subdomain, and the one rule of it (`ApplicationName`, `is_dns_label`); `registry` re-exports it.
- `boundary`: the messages shared by the program and an Application's engine, and the words both read (`HostCall`, `PlatformCall`, `FetchCall`, `PrintLevel`, `Activity`; the gateway re-exports `HostCall` and `Activity`).
- `cookies`: the platform's cookies, kept from Application code.
- `theme`: the one theme of every page of the platform's own, and the markup they share (the shell, the marks, the notice), written in `maud::html!` (ADR 0035).
- `page_input`: what a page of the platform's own takes in: a query and a form's body, read strictly as a serde type (`PageQuery`, `PageForm`, over `query` and `body`), and the name in a path.
- `page_routes`: the one way the Dashboard's and the sign-in address's routes are built: `PageRoute` (over `route_table::Taking`: the methods a route takes, `405` for the rest), the gate outside the router, and `Surface`, which each surface fills in with its host, its refusals and whether its `405` says `Allow`.
- `trust`: the certificate authorities the program trusts for the HTTPS connections it makes.
- `migration_text`: a migration's text split into single statements, and the rules on it.
- `check`: the statement check, Application SQL's hygiene before it is sent.
- `sign_in`: who a request's User is, by the development stand-in or the local run's choice; how people sign in to the installation (`SignInWay`, which `GET /v1/installation` writes and the tool reads).
- `shares`: what one Application may hold of a bound the program shares out.
- `open_files`: the limit on open files, raised at start.
- `own_tls`: the program serving HTTPS itself.
- `engine`: the engine that runs Application code.
- `platform_db`: the platform database: connecting, its structure in numbered steps, a bounded pool.
- `resource_name`: a Resource's name and a Group's name, each with its one rule (`ResourceName`, `Group`); `resources` re-exports them (ADR 0036).
- `answer`: an answer of the API, and the one shape of an error's body.
- `credentials`: the installation's key and what it seals.
- `executor`: the Database executor: bounded pools to shared databases, the limits of one statement.
- `oplog`: the Operation log.
- `outbound`: the one list of hosts Applications may call.
- `storage`: Storage: files under the installation's storage root.
- `tool_credentials`: the credentials the tool signs in to the API with.
- `usage`: how many requests each User made of each Application, by day.
- `structure`: the Structure puller, and `TableName` (`schema` and `name` of a table, written as the pair `[schema, name]`), which the Own-database provisioner and the tool name tables with.
- `setup`: the setup credential.
- `own_db`: the Own-database provisioner and migrator.
- `resources`: the Resources and their Grants, in memory in step with the platform database.
- `registry`: the Application registry: Applications, Contributors, Versions, the serving Version.
- `sent`: the body a response sends.
- `app_logs`: Logs: what Applications printed and did not catch.
- `gateway`: where every operation from Application code enters the host, and is decided.
- `runner`: the Request runner.
- `oidc`: OIDC sign-in and sessions.
- `api`: the platform's API at `api.<domain>`. Every route is a handler registered once in `api::routes` through `ApiRoute` (`api/mod.rs`); `extract.rs` is the gate and the extractors, `inputs.rs` the path and query extractors, `queries.rs` the query types, `forms.rs` the body types, `error.rs` the refusals, `wire.rs` the shared views, and `applications.rs`, `resources.rs`, `admin.rs`, `outbound.rs`, `credentials.rs` a family of handlers each. There is no hand router (`route.rs`) and no hand query reader in `api/`: the query is read by the top-level `query.rs`, the one reader of both surfaces.
- `platform`: the parts put together, for `vibe serve` and the local run alike.
- `ingress`: from an HTTP request to an Application and a User, and back.
- `dashboard`: the Dashboard at `dashboard.<domain>`.
- `hosts`: the request service the server drives: a request's host names a surface, and that surface's axum router answers it. The API's, the Dashboard's, the sign-in address's and step 4's `/_vm/session` routers answer every path themselves (the API's an unknown path with its own `404`); what none of them has falls to `ingress` only for the Applications' addresses.
- `server`: the listening socket and the connections.
- `tool`: the same program run as the Builder's command-line tool.
<!-- module-order:end -->

## Cycles that are allowed, and why

The modules of one line may depend on each other in any direction. Nothing else may.

<!-- module-cycles:begin -->
- `app_logs`, `gateway`, `runner`: a request in flight (`runner::InFlight`) is what the gateway decides an operation against and what Logs collects into, and the runner starts both. The runner is being split by ADR 0024 (a process per Application); the cycle is taken apart after that work, not across it.
<!-- module-cycles:end -->

## Who owns which state

State that lives in memory beside the platform database, and the one module that may change it.

| State | Owner | Kept in step by |
|---|---|---|
| Applications, their lists, Versions, the serving Version, disabled | `registry` | a write installs after its commit; a lost answer forgets the entry and the next request reads it back (an epoch and three generations decide whether a reading may be installed) |
| Resources, Grants, a Resource's reach (its pool or its directory) | `resources` | the same outline with one revision a Resource; a writer's turn a Resource |
| The hosts Applications may call | `outbound` | one writer at a time; after a lost answer the whole list is read again |
| The OIDC connection | `oidc::connection` | replaced whole when it is changed |
| Sessions, tool credentials, tool sign-ins | the platform database only (`oidc::sessions`, `tool_credentials`, `oidc::tool`) | nothing is cached |
| Connections to the platform database | `platform_db::Pool` | bounded; a connection whose operation timed out is dropped |
| Which own databases are ready and served (by Application, with their number and role passwords), which are ready and not served (with the reason), each Application's forgetting number | `own_db::OwnDatabases` | read from the platform database at start; a provisioning or a replacement installs only if the Application's forgetting number is the one it began with, and `forget` raises it, deletes the rows and lets go of what is held, before and after the deletion; the locks are taken in the order `known`, `unusable`, `forgotten` and never held across an await |
| How many entries of Logs were dropped and not yet told, by Application | `app_logs::Dropped` | in memory only; added when the queue is full or a batch is not written, taken by the next entry kept for that Application, which carries the count into its record |
| Connections to shared and own databases | `executor`, `own_db` | bounded pools, a share an Application |
| Requests in flight, bodies held | `runner`, `storage::bodies`, `sent` | owned by the request; ended with it |

The first three are three mechanisms on purpose (`task-pool.md`, "Looked at and left as they are").

## Where a thing has its one home

| Thing | Home |
|---|---|
| The environment: every variable the program reads, typed, once | `config::settings` (`config::Settings`) |
| Lower-case hex | `hex` |
| Waiting for a thing outside the program (a look, a pause, a look) | `wait` |
| The tool's exit codes by name | `tool::Exit` |
| The beginning `vibe request` and `vibe local reset` share | `tool::local::open_alone` |
| Driving a hyper client connection beside its answer | `http_drive::until_answered` |
| An HTTP/1.1 client call's handshake, TLS and bounded body | `client` |
| Postgres's identifier limit, 63 bytes | `platform_db::IDENTIFIER_BYTES` |
| A Resource's kind read from its name | `resources::ResourceKind::of` |
| The reserved names as a refusal says them | `origin::reserved_names_text` |
| The `as` argument of a gateway call | `gateway::read_actor` |
| A point in time (the clock, a column, RFC 3339 text and its one JSON form); calendar arithmetic | `calendar::{Timestamp, Interval, civil, rfc3339}` |
| Reading a bounded body within the caller's timeout | `body::read` |
| The largest form body the Dashboard and tool sign-in read, and the time to send it | `body::MAX_FORM_BYTES`, `page_input::FORM_READ_TIMEOUT` |
| Text of 1 to N bytes with no control characters | `resources::fits_text` |
| Reading the storage cursor key into its sealer | `storage::cursor::Sealer::from_database` |
| The own-database connection timeout | `own_db::CONNECT_TIMEOUT` |
| The maximum length of a presented credential, verifier or grant | `tool_credentials::MAX_PRESENTED` |
| Percent-encoding and strict percent-decoding | `percent` |
| The owner of a spawned task (`OwnedTask::spawn`) | `task::OwnedTask` |
| Listening for `SIGINT`, `SIGTERM`, `SIGHUP` (`vibe serve`, the tool) | `signals::Signals` |
| The engine process's first argument, the exit code for out of memory | `engine::ENGINE_ARGUMENT` (and `ENGINE_FLAG`, its name as `main` reads it), `openworkers_runtime_v8::security::OUT_OF_MEMORY_EXIT_CODE` |
| The channels of an engine process: the h2 builders, their windows, budgets and stream allowances, the framing of a message (a typed head, then its bytes as they are), and an exchange on either side (`ask`, `respond`, `Sink`) | `engine::process::wire` |
| The answer of a call that could not be put to the program | `boundary::unavailable_answer` |
| Why an engine process ends by itself (what it writes to standard error) | `engine::EngineProcessError` |
| Why an engine did not take a Version's code, and the word the log says | `boundary::LoadError` |
| The tool's signed request, JSON of an accepted answer, the API's error body | `tool::{call, json_of, error_words}` |
| The tool's kept sign-in, a time's day, a project's resource folders | `tool::{signed_in, day_of, resource_folder, resources_folder}` |
| The names under the domain the platform keeps (`api`, `auth`, `dashboard`, and the reserved ones) | `origin` |
| A URL's text, `<scheme>://<host>[:<port>]<path>` (an origin compared with `Origin`, an Application's `request.url`, the local run's address, the tool's loopback redirect and its policy) | `origin::Address` (`blackbox/tests/structure_classes.rs` fails on a format macro or `push_str` of `://` elsewhere); a `Uri` made of another's parts is `http`'s `Uri::builder` |
| The URL schemes the program speaks | `scheme::Scheme` (re-exported by `origin`) |
| An Application's name read with the rule of `shaped` (a name that may be one of the platform's own) | `application_name::shaped_member` (`#[serde(deserialize_with = ..)]`) |
| An API answer and the error body's shape | `answer::Answer` |
| A refusal of the axum-routed API: its status, `reason`, `Allow` on a `405`, `Retry-After` on a `503` | `api::ApiError` (`api/error.rs`); an `Answer` as a response, `api::answered` |
| Who is calling the API, and the bounded, timed read of its body before routing decides anything | `api::Api::identify` and the gate of `api/extract.rs` (`Signed`, `Administrator`, `Connecting`) |
| A request's JSON body, its query and the names in its path, read for the API | `api::extract::{ApiJson, ApiJsonOrEmpty}` (the handler calls `read`) and the body types of `api/forms.rs` (`AtMost` bounds a list while it is read); `api/inputs.rs` (`ApiQuery`, `Named`, `RawSegment`) and the query types of `api/queries.rs` |
| Which methods a path of the API takes, who may call each, and what is refused first (a lookup) | `api::routes` through `api::extract::ApiRoute` (`.get(Who, handler)` and its kin, `.administrators()`, `.refusing(..)`, `.small()`), each path registered by `Table::register` (`route_table::register`, which also registers the forms with an empty segment); `Who` is `Anyone`, `Users`, `Administrators` or `SetupOrAdministrators`, and an administrators' handler takes the proof `Administrator` first |
| A query's or a form's text read strictly as a serde type | `query::{read, deserialize}`; the API's `ApiQuery` and the pages' `PageQuery` and `PageForm` call it |
| The methods a route takes, the refusal of the others, `HEAD`, the `Allow` header, a path's registration with its forms with an empty segment, a capture as sent | `route_table::{Taking, allow_header, register, Routed, segment}`; `ApiRoute` and `PageRoute` are built of `Taking` |
| What the `request` record says of who asked (the API's gate and the Dashboard's `admit` set it, `hosts::record` reads it) | `log::RequestFacts` |
| The layer that makes a request's id and span and writes the `request` record, for the API and every surface of pages | `hosts::record` (the surface only says what a request with no randomness is answered with, `hosts::Surfaced`) |
| The stand-in's headers refused as malformed, and the User they name or nobody | `sign_in::{stated, SignedIn::into_user}` |
| The filters of the Operation log's reading, for the API's query and the Dashboard's page | `api::LogParams` (`api/queries.rs`), checked by `LogQuery::of_filters` |
| A query and a form's body of a page of the platform's own, strictly read as a serde type; the name in a path | `page_input::{PageQuery, PageForm, Name}` |
| How a route of the Dashboard or the sign-in address is built and gated (the methods, the `Allow`, the gate outside the router) | `page_routes::{PageRoute, Surface, gated}` |
| Who is signed in at the Dashboard, the origin rule and the administrators' gate before its routes decide anything, its `405`/`404`/`403` pages | `dashboard::routes::{Dashboard (admit), PageError}` |
| The origin rule and "is OIDC connected" before the sign-in address's routes decide anything, its pages' refusals | `oidc::routes::{SignInAddress (admit), PageError}` |
| Where a request arrived (the `Host`, the name under the domain, the port), read once | `origin::Reached`, put in the request by `hosts` |
| An answer of the platform's own in plain text | `theme::own` |
| The plain-text sentences a request is refused with when its sign-in is malformed or nobody is signed in | `sign_in::{MALFORMED_REFUSAL, NOT_SIGNED_IN_REFUSAL}` |
| The installation's key, sealing, secrets that do not print | `credentials::{key, seal, secret}` |
| `SET LOCAL` of a statement and lock timeout | `platform_db::statement_timeout` |
| A read-only transaction with a statement and lock timeout | `platform_db::read_only_within` |
| Quoting an SQL identifier | `platform_db::Ident::quote` (`Ident::printable` for the stand-in's text) |
| Quoting an SQL string literal | `platform_db::Literal::quote` (`Literal::printable` for the stand-in's text) |
| SQL text with a hole (an identifier, a literal, a number, a constant) | `platform_db::sql!`, `platform_db::Statement` and `platform_db::Verbatim` (SQL a person wrote, passed on as it is) (`platform_db/sql.rs`); nothing else builds a statement |
| Reading a typed column from a platform-database row | `platform_db::column` |
| The line between a migration's statements | `migration_text::BREAKPOINT` |
| One-minute log mention throttling | `log::MENTION_EVERY` and `log::Mention` |
| An Application's name and its rule | `registry::check_name` |
| A Resource's kind, name rule and access level names | `resources` |
| Taking a connection to the platform database, with its three timeouts | `platform_db::Pool::run` |
| A fixed statement prepared once per connection, in a client or a transaction | `platform_db::Client`, `Transaction` and `Prepared` (`platform_db/prepared.rs`); built-at-run-time text through `Transaction::unprepared()` |
| The tool's transport to the installation | `tool::client` |
| Running a child process with a time limit | `tool::child` |
| The pages' stylesheet and shell, the marks and the notice (`maud::html!`, which escapes), shared own-response headers and policy, `Retry-After` of a 503 (`theme::retry_after`) | `theme` |
