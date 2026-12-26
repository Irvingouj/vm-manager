# The crates and modules of the program, and which way they depend

The executable `vibe` is built of three crates of ours (and `authz`, the Authorization decision):

1. `vibe-protocol` (`crates/protocol`): what the program and an engine process say to each other, and nothing else: the request boundary (`boundary`), its wire (`wire`) and the few values those name. It depends on no other crate of ours.
2. `vibe-engine` (`crates/engine`): everything that runs inside an Application's engine process: the vendored runtime's worker threads, the host side of the natives, the glue, the engine process's side of the wire. It depends on `vibe-protocol` and never on `vibe`. Its one public entry is `run` (with `EngineProcessError`, what it answers); `has_startup_snapshot` answers `vibe --version`. It keeps the vendored runtime's own table of body streams (`StreamManager`) for the code's streams, and converts between the protocol's request and body messages and the runtime's.
3. `vibe` (`crates/vibe`): the program (`vibe serve`) and the Builder's tool, the same binary. It depends on `vibe-protocol` (with the feature `sql`, so that a name of the protocol is read from a column), and names `vibe-engine` in one place, `main.rs`, which hands the process to `vibe_engine::run` when it is started with the engine flag (`engine_processes::ENGINE_FLAG`). `main.rs` also asks it whether it has a startup snapshot, for `vibe --version` (`vibe_engine::has_startup_snapshot`). It depends on no crate of the vendored runtime (`structure_crates`): its table of body streams is its own (`body_streams`), Ingress hands the runner one `runner::admission::Prepared` (HTTP carries `runner::Incoming` with the protocol's `boundary::RequestMethod`, a Job carries the committed event), and the exit code of an engine process out of memory is the protocol's (`boundary::OUT_OF_MEMORY_EXIT_CODE`, held equal to the runtime's by the engine crate when it is built).

The compiler holds that boundary; `blackbox/tests/structure_crates.rs` holds it too. Inside each crate the modules have a direction. This file says it, and `blackbox/tests/structure_modules.rs` reads this file and the sources and fails when they disagree.

## The rule

**A module depends only on modules listed before it.** The list below is in that order: what is at the top knows nothing of the program, what is at the bottom puts the program together.

- A new module is added to the list at the place its dependences allow. The check fails for a module that is not listed, and for a listed one that no longer exists.
- All three crates follow this order without exceptions. The check refuses new exceptions (ADR 0026).
- A new dependence that points down the list (on a later module) fails the check. Either the thing depended on is in the wrong module (move it up to where both can reach it: that is how `hex`, `task`, `answer` and the names in `origin` came to be), or the module's place in the list is wrong and can change without making a cycle.
- What counts as a dependence: an explicit `crate::<module>` naming another listed top-level module, including scoped and grouped imports and paths in macro tokens. The scanner walks token trees, not expanded code. It does not resolve aliases, globs, `super` paths or names synthesized by macros. Comments and literal contents do not count.
- Skip delimited test items anywhere in the file, then continue scanning. HTTP and module checks share the external-file index: follow unambiguous `mod` declarations from `lib.rs` and `main.rs` through `parent.rs` or `parent/mod.rs`. A `cfg(test)` or `cfg(all(..., test, ...))` declaration marks its subtree. Ambiguous parents, unsupported attributes such as `path` and `cfg_attr`, and undeclared files receive no exemption based on their name.
- Crate roots `lib.rs` and `main.rs` are not vertices. `structure_crates` separately checks dependencies between crates and where the executable names the engine.

## The order of `vibe-protocol`

<!-- protocol-order:begin -->
- `words`: the one macro for a closed set of words (`words!`, exported: the program takes it), and `sql_name!`, which reads a name with rules from a column (ADR 0036).
- `open`: the one type for a JSON value of no fixed shape, always a member of a typed shape (ADR 0029); a query's cells and rows are made of it (`Open::text`, `integer`, `number`, `TRUE`, `FALSE`, `array`), read by `Open::cell` (`CellRead`) and moved into an answer by `Open::with_member`.
- `user`: a User's id (`UserId`, with `fits_text` and `MAX_NAME_BYTES`, the rule of a short text a person gives); the program's `user` re-exports them beside `User`.
- `application_name`: an Application's name, its subdomain, and the one rule of it (`ApplicationName`, `is_dns_label`); the names under the domain that are the platform's own (`API_NAME`, `AUTH_NAME`, `DASHBOARD_NAME`, `RESERVED_NAMES`), which the program's `origin` re-exports; the program's `registry` re-exports the type.
- `task`: a spawned task and the value that owns it; the one place the program calls `tokio::spawn` (`clippy.toml` bans it elsewhere).
- `identifier`: `JobName` for a Job event and the checked spelling (`Identifier`) shared by Job, Resource and Secret names. Checks UUID spelling for run, Job, lease and request ids.
- `job`: the Job event's `RunId` and `AttemptNumber`.
- `boundary`: the messages shared by the program and an Application's engine, and the words both read (`RequestMethod`, `HostCall`, `PlatformCall`, `FetchCall`, `PrintLevel`, `Activity`; the gateway re-exports `HostCall` and `Activity`). `PoolLimits`, what the program asks of an engine process.
- `wire`: the channels of an engine process: the h2 builders over any byte stream, their windows, budgets and stream allowances, the bounded handlers in both directions (`Handlers`), the framing of a message (a typed head, then its bytes as they are), an exchange on either side (`ask`, `respond`, `Sink`), the protocol's version said in the first word, and `retry_after_in`, the one writer of a `retry-after` in whole seconds.
<!-- protocol-order:end -->

<!-- protocol-cycles:begin -->
<!-- protocol-cycles:end -->

## The order of `vibe-engine`

<!-- engine-order:begin -->
- `glue`: the glue an Application's script is wrapped in (`prelude.js`, then the script, then the line that hands it to the runtime; for a load, the line that looks for the handler as a request does, `load_script`).
- `load`: what the load of a bundle ended with (blackbox/CONTRACT.md, "A Version is made only of a bundle that loads"), read from what the runtime said: the reason (`boundary::NotLoaded`), the error with its stack's lines the bundle's, and where in the bundle it is (the prelude's columns taken off the first line, the epilogue's line left out); and how an error of the Application's code is shown, in a load's refusal and in a request's `uncaught` alike (`shown`: the bundle's columns on its first line, `platform code` for a frame of the platform's code). Before `host`, which shows the errors the prelude reports through it.
- `call_bounds`: a request's call count and byte reservations, transferred once from a native to its host and released on drop.
- `host`: the host side of the natives Application code calls, as the vendored runtime's `OperationsHandler`: a call is put to the program (`boundary::Program`).
- `local`: `LocalEngine`, the vendored runtime's worker threads and their bounded queues, the Versions installed and `GiveBack`, which returns freed memory to the system after requests end.
- `child`: the engine process: its two channels on standard input and output, the engine process's side of the wire, `run` and `EngineProcessError`.
<!-- engine-order:end -->

<!-- engine-cycles:begin -->
<!-- engine-cycles:end -->

## The order of `vibe`

The modules `open`, `application_name`, `boundary` and `task` are `vibe-protocol`'s; the program names them `crate::open` and the like through the re-export in `lib.rs`, and they are not in this list.

<!-- module-order:begin -->
- `clock`: the one reader of the system clock, microseconds and milliseconds since 1970, an error when it cannot be read.
- `throttle`: "at most once in this time": when something was last done.
- `wait`: waiting for something outside the program (a process, a server, a lock, a file): `until(deadline, pause, probe)`, the one polling loop; what happens inside the program wakes its waiter instead.
- `read_back`: reading a table back into memory after a write whose answer was lost: one owned task a table, asked again and again until it has an answer (`ReadBack`, `ReadsBack`), and `Unsettled`, the guard a write holds so that dropping it before its answer asks for the table to be read back; the outbound list, the limits, the retention period and the OIDC connection hold their tables this way.
- `words`: a closed set of words as a column stores it: `sql_words!`, `listed!`, and `Stored` and `UnknownWord`, which read a set that lives in another crate; `words!` and `sql_name!` are `vibe-protocol`'s, taken by `#[macro_use] extern crate vibe_protocol` (ADR 0036). The names with rules have one home each: `application_name::ApplicationName` (re-exported by `registry`), `resource_name::ResourceName` and `resource_name::Group` (re-exported by `resources`).
- `scheme`: the URL schemes the program speaks (`Scheme`: `https`, `http`), one set, which `origin` re-exports and `config` reads a scheme by.
- `hidden`: a value never shown: the one secret type, overwritten when dropped, and the one comparison of secrets.
- `config`: the one configuration: the environment read once into typed settings (a path, a key that does not print, a level, a pair of files), each a value or an error that names the variable and never its value; no other module reads the environment (ADR 0035).
- `log`: the program's log, one JSON record per line.
- `hex`: bytes as lower-case hex, the one encoder.
- `random`: randomness from the operating system, the one source, and the one error when there is none, and the record of it (`RandomnessFailed`, with what the randomness was for).
- `request_id`: the `RequestId` that `hosts` makes for each request, shared by API extraction, Ingress and Jobs.
- `job_id`: the queue handle (`JobId`), `LeaseId`, `Revision` and the Job `State` shared with Application deletion. Re-exports the protocol's run id and attempt number.
- `disk`: the modes of the program's files and folders by name, and the one write that lands whole or not at all.
- `http_drive`: driving a hyper client connection beside the answer read from it.
- `client`: the parts of an HTTP/1.1 client call: TLS with the trust passed in, hyper's handshake, one request and its answer read whole to a bound.
- `calendar`: points in time and lengths of time: `Timestamp` (from the clock, a `timestamptz` column, RFC 3339 text; written as JSON in one form), `Interval` (a `Duration` bound as a Postgres `interval`), seconds to a civil date and back.
- `http_read`: reading part of a representation and reading it on a condition, as pure functions of header texts (or the members of an explicit condition) and what the representation is (its size, its entity tag, when it changed): RFC 9110 sections 13 and 14 (`Conditions`, `RangeAsk`, `decide`, `Verdict`); it knows nothing of Storage, so that the files Storage holds and the files Ingress serves are decided by the same code.
- `body`: reading a bounded request body within a time bound.
- `bounded`: a JSON array or object of a body bounded while it is read (`AtMost<N, T>`, `UniqueMap<N, V>`, the words `TOO_MANY`), which the API's bodies and the OIDC connection's body read their lists with.
- `body_streams`: one request's body streams on the program's side (`BodyStreams`): the ones the program feeds (a file a get opened, an outbound call's answer, the request's own body) and the ones it drains (a put's or a call's body the code made), by the number the protocol names them with, each a bounded queue of the protocol's `BodyMessage`; at most `MAX_OPEN` open at once in a request. `take_for_call` transfers the reader with its applicable length. Only a whole stream can use its original length. `take_response` transfers one unread program-fed reader out of the request (ADR 0024). The engine keeps the guest's own streams in the runtime's table.
- `percent`: percent-encoding and strict percent-decoding of UTF-8 text.
- `query`: the one reader of a query's or a form's text as a serde type (`+` a space, a broken escape refused anywhere, a parameter named twice refused, the others ignored), generic over the caller's error; the API's `ApiQuery` and the pages' `PageQuery` and `PageForm` call it (ADR 0030).
- `route_table`: what the API's and the pages' routes are built of: `Taking` (the methods a route takes, the refusal of the others, whether `HEAD` is `GET`'s), `allow_header`, `register` (a path and its forms with an empty segment) and `segment` (a capture as sent, the empty one included) (ADR 0030).
- `api_path`: the API's paths written once: `ApiPattern` (what the server registers, one variant a route), `ApiPath` (the concrete path a client requests, its parts encoded as segments, `pattern()` the variant it is of) and `shape` (the queries those paths take, the one type the server reads and the tool writes, over `query::write`); `api::routes` and the tool both go through it (ADR 0030).
- `host_port`: `host[:port]` split in two, the one splitter, which keeps an IPv6 address in brackets whole.
- `user`: a User, as the platform knows one (`UserId`, and `ProviderGroup`, a Group as the identity provider sent it, kept apart from `resource_name::Group`).
- `version_number`: a Version's positive number and `GoBack::new`, which checks an explicit earlier target or chooses the previous Version for both the tool and API (ADR 0036).
- `signals`: the signals that end a run (`SIGINT`, `SIGTERM`, `SIGHUP`), listened for through `tokio::signal::unix`: the one place.
- `statement`: a statement without its values, for the Operation log.
- `origin`: the addresses a browser reaches and the one writer of an address's text (`Address`), the names under the domain that are the platform's own, and the rule that refuses a request from another origin.
- `cookies`: the platform's cookies, kept from Application code.
- `theme`: the one theme of every page of the platform's own, and the markup they share (the shell, the marks, the notice), written in `maud::html!` (ADR 0035).
- `page_input`: what a page of the platform's own takes in: a query and a form's body, read strictly as a serde type (`PageQuery`, `PageForm`, over `query` and `body`), and the name in a path.
- `page_routes`: the one way the Dashboard's and the sign-in address's routes are built: `PageRoute` (over `route_table::Taking`: the methods a route takes, `405` for the rest), the gate outside the router, and `Surface`, which each surface fills in with its host, its refusals and whether its `405` says `Allow`.
- `trust`: the certificate authorities the program trusts for the HTTPS connections it makes.
- `migration_text`: a migration's text split into single statements, and the rules on it.
- `check`: the statement check, Application SQL's hygiene before it is sent.
- `sign_in`: who a request's User is, by the development stand-in or the local run's choice; how people sign in to the installation (`SignInWay`, which `GET /v1/installation` writes and the tool reads).
- `shares`: what one Application may hold of a bound the program shares out: a share of a count (`Places`: Storage bodies, file jobs, outbound calls, requests, operations under way) and of bytes (`Budget` and its `Holding`, the program's bound and each Application's share under one lock: the arguments of calls not yet answered, the results held), and the one `share-full` record.
- `open_files`: the limit on open files, raised at start.
- `own_tls`: the program serving HTTPS itself.
- `engine_processes`: the program's side of the engine processes: starts and ends each Application's engine process (through the `Spawner`/`Child` seam, `spawn.rs`: the pairs of sockets, the pids, the signals and the exit codes are there), reads its memory (`memory.rs`, `/proc`), and speaks the program's side of the protocol. `recovery` decides restart delays. `requests` owns registration, event delivery and the requests channel exchanges. `invoke` admits a call and holds its answer through delivery. `transfer` moves body messages and handoffs. `ENGINE_FLAG` and `ENGINE_ARGUMENT` name the executable's engine flag.
- `platform_db`: the platform database: connecting, its structure in numbered steps, a bounded pool.
- `limits`: the limits of a request, one table of names, units, defaults, least and most (`LimitName`, `LimitValue`), the installation's set in the platform database and held in memory (`Installation`, `Current`), read once by a request and by a statement as one `LimitSet`.
- `retention`: the installation's Application retention period for future deletions (ADR 0049): one whole number of days in 1 to 365, default 30 (`Days`), held in memory in step with the platform database's `retention` table and read back after a lost write (`Installation`), with the one JSON shape (`View`, `ChangedView`) of `GET /v1/retention` and its writes; a deletion stores its own deadline from the period it reads, and later changes never move it.
- `resource_name`: `ResourceName` and `Group` (re-exported by `resources`), `SecretName` and the protocol's `JobName` (ADR 0036). A Version has a separate bounded list of distinct names in each namespace, `Names<SecretName>` and `Names<JobName>`.
- `platform_groups`: who is in each Group of the platform, as memory holds it (`Members`, a `Membership` taken at each decision, `GroupsMemory`), the description's rule, the bounds, and `Held`, what memory holds of what is followed by a generation (the administrators' list and the Groups of the platform, followed by crate::administrators).
- `who`: who a list names, the one entry of every list (`Named`: a user id, a Group, everyone, an address pending until its person signs in; `Entry` as kept, with who added it and when), its one reader from JSON (`EntryIn`), its one writer (`EntryView`), the one resolution of an address against the people who signed in (`person_of`), and the one binding of a pending address at a sign-in or renewal (`bind_at_sign_in`).
- `administrators`: the administrators' list (ADR 0025), the database's, followed in memory: who is a Platform administrator (`Administrators::standing`, one function of the list, the User and the stand-in's Group), a change of the list (`apply`), and the task that reads the list's generation again every second.
- `answer`: an answer of the API, and the one shape of an error's body.
- `load`: the load of a bundle with no request (blackbox/CONTRACT.md, "A Version is made only of a bundle that loads"): its one result (`Loading`: loaded, refused, cannot load now), the refusal's sentence and its members as JSON (`LoadMembers`, which the API writes and the tool reads), and `Loader`, through which the registry asks the runner for a load.
- `storage`: shared Resources and private files under the storage root (ADR 0046). `gateway::request::Facts` supplies the Application to `directory::Namespace` for Application private files; old User-scoped directories are neither exposed nor erased. Step 29 preserves name-based private namespaces for existing Applications; new ones use the immutable Application id, carried with the serving declarations. Step 32 adds `private_storage_root`, a one-row binding carrying a durable random per-binding identifier. `PrivateRoot` binds the configured root lazily on first private use or pre-marker cleanup: a bound row needs no reservation, while first-binding attempts take one dedicated narrow nonblocking transaction advisory reservation key (distinct from every other advisory key in the program) before observing or publishing a candidate, never a table-wide lock or process-wide await lock. If `.vibe-staging/private-v1/.vibe-installation` is absent it publishes a marker atomically (without replacing any existing entry) recording the installation identity derived from the durable cursor key and a fresh candidate binding identifier, otherwise it adopts a valid existing marker for this installation without rewriting it, then conditionally inserts that identifier and accepts the root only when the recorded row matches; an attempt without the reservation does no marker or file work and private operations fail `unavailable` while cleanup keeps the Application claimed. Once bound it never publishes a marker and accepts only a root whose existing marker matches both the installation identity and recorded binding identifier; it verifies the marker through the same opened root and reserved private base pinned for each private operation or cleanup turn, never adopts a missing, different, invalid or substituted root, opens marker entries without blocking, and clears only its own stale temporaries. At expiry `directory::Root::remove_bound_private` deletes both Application namespaces on file threads in bounded turns without following links, leaving old User-scoped directories and the marker untouched; traversal errors, a missing or different root, or a cleanup first binding whose identifier loses keep the Application claimed. `cursor::Binding` separates private lists from Resource lists. `directory::FileBackend` opens the private namespace on a file worker under that pinned base and keeps it for one operation. The first private put sweeps the separate staging area there. `tool::local::standins` preserves this tree until local reset.
- `static_site`: the static files of a Version as a request is matched to them and answered (blackbox/CONTRACT.md, "Static files"): the rules of a path (`path_fault`, `refusal` of a list), a Version's `Site` (`lookup`: the exact match after one percent-decoding, the `index.html` of a path that ends in `/`, the single-page application's fall back to `index.html`), and the status and headers of a file's answer (`reply`, over `http_read::decide`, with no date). Pure: where the bytes are is `registry` (the database) or the tool's disk, so that `vibe serve` and the local run answer the same.
- `serving`: the serving Version and its declarations, including Resource kinds. The registry issues an immutable request subject from the selected Version. The sender checks its origin before using a Secret.
- `outbound`: the one list of hosts Applications may call. A checked destination owns its target and policy. Only `wire` resolves, connects, builds the request and adds authentication.
- `credentials`: the installation's key and what it seals. `application` manages Application Secrets (ADR 0043). Its sender checks a fresh binding and consumes the approved hop. The management interface reads only metadata.
- `executor`: the Database executor: bounded pools to shared databases, the limits of one statement.
- `oplog`: the Operation log.
- `tool_credentials`: the credentials the tool signs in to the API with.
- `usage`: how many requests each User made of each Application, by day.
- `structure`: the Structure puller, and `TableName` (`schema` and `name` of a table, written as the pair `[schema, name]`), which the Own-database provisioner and the tool name tables with. `snapshot` summarizes the visible catalogs and compares two summaries by schema, relation and column. Only object names, relation kinds, positions and digests survive.
- `setup`: the setup credential.
- `own_db`: the Own-database provisioner and migrator. `first_difference` compares a recorded migration prefix with a Version or the project's migrations. `migrate::plan` pairs checked statements with the Version and rechecks the record under lock. `migrate` runs migration statements and tracks rewrites. `migrate::transaction` owns the transaction through rollback or verified commit and settlement. On a lost reply it checks the durable record under the migration lock. `structure` shares the digest-conditional settlement with restart recovery.
- `resources`: the Resources and their Grants, in memory in step with the platform database. `GrantLevel` checks a level for its Resource. A setting consumes a `Confirmed` with that target and holder. Both surfaces write Grants under an `administrators::Approval`.
- `child`: owned process groups and bounded pipes for the tool and hosted Git.
- `hosted_git`: isolated Git commands, Smart HTTP and tool pack verification. `external` validates installer files and publishes a verified pack to a create-only ref over Smart HTTPS. `store` checks installation and repository ownership for both Git and expiry. `repository` owns the bare repository, incremental object journal and recovery from a committed push; its `refs` child checks the fixed legal refs directories and symbolic-main `HEAD` read-only while borrowing the repository lock through the whole scan. `cleanup` takes the same directory lock for expiry. After Version removal commits, `registry::retention` records the completed drain before removing the directory and deletes push records by Application id before releasing the name. Bounds chosen by the agent: two concurrent Git workers, 5 MiB per tool pack, 50,000 objects and 64 MiB of expanded objects. One separate cleanup worker visits up to 256 directory entries per turn, followed on completion by up to 256 push deletions per turn.
- `registry`: keeps Applications, Contributors, Versions, the serving Version and static files. `git_bindings` persists external Git destinations by Application id and checks receipts against the active generation. `commands::source` checks Contributor access to source under the Application lock, publishes the Git tip and signed-in push record together, and supplies the committed state for recovery. `versions` checks the push receipt against the Application, commit and signed-in User before migrations. `retention` checks deletion under the Contributor lock, cancels unfinished Jobs and invalidates serving snapshots. Restoration requires administrator approval and a deadline still in the future under lock. One installed worker claims expired rows. `own_db::retirement` closes logins, checks the immutable id and database owner, ships one final `relay` batch per turn and fences connections before dropping the empty-outbox database. The registry then removes Versions and quarantines linked rows under an invalid Application name before releasing the address. Bounds chosen by the agent: one Application per second, 32 Versions and 256 rows per linked table per turn, rotating by id and retrying after failures or restart. `static_files` stages files by name and sweeps files an hour after upload when no Version lists them. `ForRequest::Known` pairs the Application, Version selection and stop signal under the same registry lock. `visibility` decides access to details and sharing. `commands::Editor` admits a User for one list change, go-back or Version submission and records the outcome. `contributor` binds the rechecked User to the locked Application and transaction. Recording also requires continuity with the latest Version's migrations. `Registry::switch` requires the Platform administrator's approval. `drift` selects serving Versions and their latest pulls in one query. `api::drift` checks access before comparing and again before answering. Bounds chosen by the agent: ten seconds per report, one pair of snapshots at a time per report, two pairs across the process, 16 MiB per stored snapshot. A busy comparison returns an unavailable response.
- `static_serve`: the body of a static file, sent as it is read in chunks of at most 64 KiB through a bounded queue and a task the body owns: from the platform database a piece at a time (`vibe serve`), or from the project's disk (`Disk`, the local run's folder, read as it is at each request).
- `groups`: the Groups of the platform as Platform administrators keep them: made, described, their members changed and removed with every entry that names them, each in one transaction, and put in the memories that decide by them (`platform_groups`, `administrators`, `resources`, `registry`) once committed.
- `sent`: the body a response sends. `ResponseStream` keeps the original reader, source and length together. `SentStream` owns the sending and connection watchdog for Application and static responses.
- `app_logs`: Logs and the bounded collector. `Observation` gives the writer only the request id, User id, Application, Version and collected records.
- `oidc`: OIDC sign-in and sessions. Only a cookie checked for its Application produces a `Browser`.
- `api_login`: authenticate an API caller, with the Authorization header taking precedence. A presented tool credential or the checked stand-in produces a `Manager`. A renewal by stored digest can return only the User. The installation gate issues an `Approval` only for a verified Platform administrator.
- `resource_access`: Resource discovery, readings of Grants and authorized structure pulls. The holder recorded in the Operation log and the level shown to the User come from the same Grant decision. A database pull starts only with a place on that Resource and an entry in the log (ADR 0025). After encoding succeeds, `pull` saves one snapshot per Resource and fingerprint for future builds and go-backs. The highest successful Operation log id wins when pulls overlap. Removing the Resource deletes its history.
- `resource_changes`: a Platform administrator's registration, edit, removal, login replacement and change of directory. Commands borrow the gate's `Approval`. A checked connection keeps its target and its probe place. One recovery task settles uncertain Storage writes with the original directory claims (ADR 0022).
- `opening`: the registry lookup and shared access decision for HTTP requests and Jobs. Pin a serving Version with its stop signal. Keep the original User and declaration together in the evidence for foreground enqueue.
- `jobs`: durable User-bound Jobs (ADR 0044). The API and gateway share the same queue. `schedule::Every` checks recurring intervals. `model::Workflow` decides which transition is legal, the occurrence to continue and when to run. `store` maps rows and owns capacity, authority checks, leases and fenced writes. A committed start supplies an `Event` with the scheduled `Timestamp` until the Request runner asks for the engine message.
- `gateway`: where every operation from Application code enters the host, and is decided; `NoRequestGateway`, which refuses every operation `no-request`, for the load on the Builder's machine. `request` separates fixed `Facts` from `InFlight` resources. `RequestEnd` borrows a disable signal and a read-only view of the request's end. `CommandKind` classifies a binding at the call head. `access` decides Resource access and `accounting` admits the resulting work or its refusal. `database` handles statements, transactions and Change history. For Change history, `accounting` owns up to 512 outstanding reads, 128 per Application, including Operation log writes. Each read begins its entry before shipment and takes operation places only after shipment, through completion of that entry. `storage` handles file operations, `fetch` the checks and places for outbound calls, and `enqueue` Job submission.
- `runner`: the Request runner, and the load of a bundle with no request (`load.rs`: `RequestRunner::load_bundle`, the one place a bundle is loaded, which the registry asks through `load::Loader` and the tool calls for `vibe check`). `admission` binds the source, request id, serving Version and stop signal. It delegates lookup and Resource read-back to `opening`. For a Job the checked dispatch verifies the declaration and commits the start before the runner constructs the Trusted context. Only a consumed `Prepared` can run (ADR 0045). The host adapter shares the bounded collector with the presentation. The runner returns the outcome and presentation together in `Completed`.
- `api`: the platform's API at `api.<domain>`. Every route is a handler registered once in `api::routes` through `ApiRoute` (`api/mod.rs`); `extract.rs` is the gate and the extractors, `inputs.rs` the path and query extractors, `queries.rs` the query types, `forms.rs` the body types, `error.rs` the refusals, `wire.rs` the shared views, and `applications.rs`, `resources.rs`, `admin.rs`, `outbound.rs`, `credentials.rs` a family of handlers each. There is no hand router (`route.rs`) and no hand query reader in `api/`: the query is read by the top-level `query.rs`, the one reader of both surfaces.
- `ingress`: `request` identifies an HTTP request, asks `runner::admission` for access, then checks the method, body bound and static files before preparing a handler. `response` frames HTTP answers and transfers stream ownership. `job` uses the same admission and maps typed outcomes to settlement. Both paths account for work given to code.
- `dashboard`: the Dashboard at `dashboard.<domain>`.
- `hosts`: the request service the server drives: a request's host names a surface, and that surface's axum router answers it. The API's, the Dashboard's, the sign-in address's and step 4's `/_vm/session` routers answer every path themselves (the API's an unknown path with its own `404`); what none of them has falls to `ingress` only for the Applications' addresses. `recorded` writes one request record around either an HTTP handler or a typed Job dispatch.
- `server`: the listening socket and the connections. Only the opted-in local front enables upgrades. A hot-update tunnel retains the same connection slot, lifetime and shutdown signal.
- `scheduler`: the installation's bounded Job workers. Revalidate the original sign-in and pass a borrowed `jobs::Dispatch` to `hosts::job`. Settle the typed result while retaining ownership of the claim.
- `platform`: load shared dependencies and assemble execution. `installation` owns the listener, administrator follower, Usage writer and Scheduler. Each stage in `installation::startup` consumes its predecessor: load the platform, bind the listener, configure authentication with the public address, then activate execution through `Ready`. `local` binds stand-ins, Grants and Version loading to the project's private database.
- `tool`: the Builder's command-line tool. The root clap command flattens `ToolCommand`. Each leaf selects its operation and output together. `Output::run` owns the runtime and final printing. `mcp` discovers Builder leaves from that same clap tree and runs the executable with JSON output. Its session owns the foreground command and one local run. `mcp::supervisor` owns the private per-command supervisor for MCP-managed non-sign-in commands on Linux: hidden entry, single private control connection and fixed bounded terminal record, child-subreaper ownership and continuous reaping, stop grace and forced cleanup, and the parent-side reentry-safe completion state; non-Linux keeps the direct child path. Within it, `record.rs` is the shared terminal-record codec, accumulator and expected-exit mapping, `linux/control.rs` validates the private connected Unix stream control input, duplicates it close-on-exec and nonblocking, and bounds the terminal-record send, `linux/child.rs` is the child-side subreaper supervisor, `linux/parent.rs` is the MCP's reentry-safe owner, and `unsupported.rs` is the non-Linux capability boundary; the shared `CleanupFailure` and `within` deadline helper live in `supervisor/mod.rs`. `child::guard` is the private process-group guard for MCP-owned child commands: it inherits the CLI's group, refuses if already a leader, makes and verifies a new private group with `setpgid`, sends one bounded ready byte over its private readiness socket, waits on the CLI-only lifeline, and kills only its own verified group on EOF; the CLI then starts the tool or Postgres in that group and reaps the guard bounded. `check::Checks` reads the Manifest, then finishes the Resource, migration, type, load and static file checks for both commands. `deploy` supplies the Git check, Application lookup, Resource pulls and final checks for data loss and migration continuity. Only its private `Ready` can be sent.
<!-- module-order:end -->

## Dependencies against the order in `vibe`

None. `structure_modules` requires this list to stay empty (ADR 0026).

<!-- module-cycles:begin -->
<!-- module-cycles:end -->

## Who owns which state

`resource_access` saves at most 16 MiB per snapshot (bounds chosen by the agent).
Disk use grows with distinct fingerprints; there is no expiry because an earlier
Version can serve again. A drift report has a ten-second deadline and compares
one pair at a time, with two comparisons at most across the process. A busy
comparison slot counts until the worker exits, even after a timeout.

Each snapshot keeps schema, relation and column names visible at pull time.
A Platform administrator or a Contributor with a current Grant can therefore
see a removed name that appeared only in the build snapshot. The report
compares digests for expressions, types, constraints and enum definitions
without disclosing their text.

State that lives in memory beside the platform database, and the one module that may change it.

| State | Owner | Kept in step by |
|---|---|---|
| Applications, their lists, Versions, the serving Version, disabled | `registry` | a write installs after its commit; a lost answer forgets the entry and the next request reads it back (an epoch and three generations decide whether a reading may be installed) |
| Resources, Grants, a Resource's reach (its pool or its directory) | `resources` | one revision and one writer's turn per Resource. The original Storage claim follows an uncertain write to `resource_changes::recovery` |
| The hosts Applications may call | `outbound` | one writer at a time; after a lost answer the whole list is read again |
| The OIDC connection | `oidc::connection` | `Live` publishes settings by generation. A lost reply triggers bounded read-back. `sessions::Binding` owns the transaction that checks the pinned connection before a sign-in takes effect (ADR 0018) |
| The installation's Application retention period | `retention::Installation` | one writer at a time, then memory; a lost answer leaves memory what it was and reads the `retention` table back until it has an answer |
| The directory asked for a person's Groups, a Google key's token, the directory Groups seen | `oidc::directory` (the asking and its throttles in the connection in use; the token in memory under one lock, one asker at a time; the Groups seen in the table `directory_groups`) | the token is asked again a minute before it ends and forgotten on a `401`; the seen Groups are written after a sign-in's or a renewal's transaction, never in it |
| The administrators' list | `administrators::Administrators` | a generation in the platform database, raised by every change under a row lock; a change installs after its commit, a binding at a sign-in or renewal after its own, and a follower reads the generation every second and the list again when it moved (a change by `vibe setup administrator` from another process); a lost answer makes the list unknown, and a decision refused with `503`, until it is read again |
| Sessions, tool credentials, tool sign-ins | the platform database (`oidc::sessions`, `tool_credentials`, `oidc::tool`); in memory only the renewals under way and the marks of those not answered (`oidc::sessions`, at most `MAX_UNANSWERED`) | nothing is cached; a mark goes when the `Retry-After` of a `503` has passed |
| Jobs and their attempts | the platform database (`jobs`); `scheduler` holds only claimed work | A lease reserves a place through renewal and execution. Its random id fences recovery, and a revision fences pause, resume and cancellation. A checked dispatch verifies the original sign-in, membership, sharing, stop signal and serving Version under the final locks before committing the start. |
| Connections to the platform database | `platform_db::Pool` | bounded; a connection whose operation timed out is dropped |
| Which own databases are ready and served (by Application, with their number and role passwords), which are ready and not served (with the reason), each Application's forgetting number | `own_db::OwnDatabases` | read from the platform database at start; a provisioning or a replacement installs only if the Application's forgetting number is the one it began with, and `forget` raises it, deletes the rows and lets go of what is held, before and after the deletion; the locks are taken in the order `known`, `unusable`, `forgotten` and never held across an await |
| How many entries of Logs were dropped and not yet told, by Application | `app_logs::Dropped` | in memory only; added when the queue is full or a batch is not written, taken by the next entry kept for that Application, which carries the count into its record |
| Connections to shared and own databases | `executor`, `own_db` | Five connections per own database runtime pool leave room for a query alongside one request's four transactions. `gateway::accounting` admits up to 16 Application transactions across both kinds of database, from reservation through settlement. |
| Requests in flight, bodies held | `gateway::InFlight`, `storage::bodies`, `sent` | The program task owns its permits and ends request resources. A streamed answer takes its source and stop signal. Only a returned request body takes the input task from Ingress. |
| Gateway budgets and operations | `gateway::accounting` | `platform` creates the argument and result budgets and the operations owner once. Guards release the bytes with the argument or answer. The operations owner drains its tasks. |

The first three are three mechanisms on purpose (`task-pool.md`, "Looked at and left as they are").

## Where a thing has its one home

| Thing | Home |
|---|---|
| The environment: every variable the program reads, typed, once | `config::settings` (`config::Settings`) |
| Lower-case hex | `hex` |
| Waiting for a thing outside the program (a look, a pause, a look) | `wait` |
| The tool's exit codes by name | `tool::Exit` |
| The beginning `vibe request` and `vibe local reset` share | `tool::local::open_alone` |
| The optional Vite process, private socket, browser request policy and locked library optimizer boundary | `tool::local::frontend` and its embedded `frontend.mjs` |
| Driving a hyper client connection beside its answer | `http_drive::until_answered` |
| An HTTP/1.1 client call's handshake, TLS and bounded body | `client` |
| Postgres's identifier limit, 63 bytes | `vibe_protocol::identifier::IDENTIFIER_BYTES`, re-exported as `platform_db::IDENTIFIER_BYTES` |
| The spelling of a Job, run, lease or request id | `vibe_protocol::identifier::check_id` checks the original text with `uuid::Uuid::parse_str`. Comparisons use the original spelling. |
| The spelling of a Job, Secret or Resource name | `vibe_protocol::identifier::Identifier::check` inside each checked name type |
| A Resource's kind read from its name | `resources::ResourceKind::of` |
| The reserved names as a refusal says them | `origin::reserved_names_text` |
| The `as` argument of a gateway call | `gateway::args::actor_member` |
| A point in time (the clock, a column, RFC 3339 text and its one JSON form); calendar arithmetic | `calendar::{Timestamp, Interval, civil, rfc3339}` |
| Reading a bounded body within the caller's timeout | `body::read` |
| The largest form body the Dashboard and tool sign-in read, and the time to send it | `body::MAX_FORM_BYTES`, `page_input::FORM_READ_TIMEOUT` |
| Text of 1 to N bytes with no control characters | `resources::fits_text` |
| Reading the storage cursor key into its sealer | `storage::cursor::Sealer::from_database` |
| The own-database connection timeout | `own_db::CONNECT_TIMEOUT` |
| The maximum length of a presented credential, verifier or grant | `tool_credentials::MAX_PRESENTED` |
| Percent-encoding and strict percent-decoding | `percent` |
| The owner of a spawned task (`OwnedTask::spawn`) | `vibe_protocol::task::OwnedTask` (`crate::task` in the program) |
| Listening for `SIGINT`, `SIGTERM`, `SIGHUP` (`vibe serve`, the tool) | `signals::Signals` |
| The engine process's first argument, the exit code for out of memory | `engine_processes::ENGINE_ARGUMENT` (and `ENGINE_FLAG`, its name as `main` reads it), `boundary::OUT_OF_MEMORY_EXIT_CODE` |
| The channels of an engine process: the h2 builders, their windows, budgets and stream allowances, the bounded handlers in both directions (`Handlers`), the framing of a message (a typed head, then its bytes as they are), and an exchange on either side (`ask`, `respond`, `Sink`) | `vibe_protocol::wire` |
| The answer of a call that could not be put to the program | `vibe_protocol::boundary::unavailable_answer` |
| Why an engine process ends by itself (what it writes to standard error) | `vibe_engine::EngineProcessError` |
| Why an engine did not take a Version's code, and the word the log says | `vibe_protocol::boundary::LoadError` |
| The tool's signed request, JSON of an accepted answer, the API's error body | `tool::{call, json_of, error_words}` |
| The tool's kept sign-in, a time's day, a project's resource folders | `tool::{signed_in, day_of, resource_folder, resources_folder}` |
| The names under the domain the platform keeps (`api`, `auth`, `dashboard`, and the reserved ones) | `vibe_protocol::application_name` (re-exported by `origin`) |
| A URL's text, `<scheme>://<host>[:<port>]<path>` (an origin compared with `Origin`, an Application's `request.url`, the local run's address, the tool's loopback redirect and its policy) | `origin::Address` (`blackbox/tests/structure_classes.rs` fails on a format macro or `push_str` of `://` elsewhere); a `Uri` made of another's parts is `http`'s `Uri::builder` |
| The URL schemes the program speaks | `scheme::Scheme` (re-exported by `origin`) |
| A limit of a request: its name, unit, default, least and most, a value in its range, the set a request or a statement takes once | `limits::{LimitName, LimitValue, LimitSet}` (`LimitName::range` is the one table), held by `limits::Installation` and read with `Current::now` |
| Which limit ended a request (`x-vm-limit`, the `request` record's `limit`, an entry's `limits`) | `vibe_protocol::boundary::EndLimit` from the engine; the header's name `ingress::LIMIT_HEADER`, its sentence `ingress::LimitPage` |
| A table held in memory read back after a write whose answer was lost | `read_back::ReadBack` (the outbound list, the limits, the retention period, the OIDC connection) |
| An Application's name read with the rule of `shaped` (a name that may be one of the platform's own) | `vibe_protocol::application_name::shaped_member` (`#[serde(deserialize_with = ..)]`) |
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
| A Resource's kind and access level names | `resources` |
| Publishing a change in authority on commit and invalidating it on cancellation | `platform_db::PendingWrite` owns the commit. The writer supplies the affected entries and the memory updates (ADR 0045) |
| Taking a connection to the platform database, with its three timeouts | `platform_db::Pool::run` |
| A fixed statement prepared once per connection, in a client or a transaction | `platform_db::Client`, `Transaction` and `Prepared` (`platform_db/prepared.rs`); built-at-run-time text through `Transaction::unprepared()` |
| The tool's transport to the installation | `tool::client` |
| Builder capability summary | `tool::capabilities` combines the bundled SDK and local limits with one signed Resource listing. `api::wire` names the installation headers; `api::resources` sets them on successful discovery. `body::MAX_REQUEST_BODY_BYTES` and `storage::FILE_BYTES` supply the same bounds to enforcement and reporting. |
| Offline Builder reference and starter index (ADR 0047) | `tool::docs` collects `Documented` entries declared with `document!` on each owning command |
| The SDK bundled with the tool, and checking and updating the project's copy | `tool::template` (built by `build.rs`) and `tool::sdk` |
| Running a child process with a time limit, and the private process-group guard for MCP-owned commands (hidden flag, inherited-group refusal, own verified group, readiness handshake, CLI-only lifeline, bounded reap) | `child` (`child::guard`) |
| Per-command MCP completion supervisor on Linux (hidden entry, child subreaper, continuous reaping, private control connection, fixed bounded terminal record, reentry-safe stop/completion state) | `tool::mcp::supervisor` |
| Building static files from selected Git blobs on the Builder's machine | `tool::static_build`, called only by `tool::deploy` |
| The pages' stylesheet and shell, the marks and the notice (`maud::html!`, which escapes), shared own-response headers and policy, `Retry-After` of a 503 (`theme::retry_after`; a wait in whole seconds, `vibe_protocol::wire::retry_after_in`) | `theme` |
