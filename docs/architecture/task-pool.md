# Entropy reduction: the task pool

The work of the branch `entropy/reduction`: one authoritative home for each rule, one implementation of each responsibility, modules with a direction of dependence, and checks that keep it so. `progress.md` says what was done; `module-map.md` says what the modules are and which way they may depend.

Every task keeps what an outsider can observe (responses, command output, wording, exit codes) exactly as it is. A task that cannot is under "Waiting for a decision".

Marks: **[V]** verified by the driving session (read or run), **[A]** reported by a read-only audit agent on 2026-11-29 and not yet checked by the driving session. A task is checked before it is begun.

Another effort (#100, "Each Application's code runs in a process of its own") is changing `engine/`, `runner/`, `main.rs`, `boundary.rs`, `tool/project_tools.rs`, `blackbox/src/{lib,vm,tool,memory_cap}.rs`. Tasks that touch those wait for it ("After #100").

## Product crate (`crates/vibe`)

| # | Task | State |
|---|---|---|
| P1 | One hex encoder (`crate::hex`) | done |
| P2 | Module layers: the back-edges that made 20 modules one cycle are cut; `module-map.md` states the order and `blackbox/tests/structure_modules.rs` holds it (ADR 0026) | done |
| P2b | The last cycle: `app_logs`, `gateway`, `runner` (`runner::InFlight`) | after #100 |
| P3 | One percent-encoder of a path segment: `resources::encode_segment`, `tool/outbound.rs::path_segment`, `tool/logs.rs::encoded`, `tool/local/page.rs::percent_encode(_, false)` are the same [A]; `oidc/mod.rs::path_only` and the `form_urlencoded` sites differ on purpose and stay | done |
| P4 | One strict percent-decoder: `api.rs::percent_decoded` and `tool/local/page.rs::percent_decode`; `platform_db/address.rs::decode` to be compared [A]. The `+` rule stays per call site | done: one strict decoder (`percent::decode`: two hex digits, nothing else). The two copies were not the same: the local run's pages took `%+f` for a byte (`from_str_radix` reads a sign) and the API refused it; the API's reading is kept for both, so the local run's pages now refuse such an escape. `platform_db/address.rs::decode` stays: its errors are its own |
| P5 | HTML `escape` twice (`oidc/pages.rs`, `tool/local/page.rs`), and `own_headers`, `RETRY_AFTER_SECONDS` live in `oidc::pages` though the Dashboard and ingress use them: move to `theme` [A] | done |
| P6 | The platform's own response built in five places (Retry-After on 503 written five times) [A] | done: `theme::retry_after` sets the one `retry-after` of the five places; the 503 bodies differ by site and stay |
| P7 | Reading a bounded body under a timeout: four copies (`api.rs`, `dashboard/mod.rs`, `dashboard/admin.rs::read_form_body`, `oidc/tool.rs`) [A]; one reader, each site keeps its wording | done |
| P8 | "1 to N bytes, no control character" written across API, Resources, OIDC and tool validation, including inline copies; `MAX_FORM_BYTES` twice | done |
| P9 | The civil-date arithmetic three times (`api.rs::rfc3339_micros`, `own_tls.rs::rfc3339`, `dashboard/admin.rs::datetime_local`); the tool imports a date function from `api` [A] | done: `calendar` (`civil`, `rfc3339`, `rfc3339_micros`); the Dashboard keeps only its `datetime-local` format |
| P10 | Dead code: `Resources::is_registered`, `Resources::structure_pool` [A] | done; `grep -rw` over `crates/` found only their definitions |
| P11 | `api.rs` (5444 lines) split by endpoint family into `api/{route,forms,query,applications,resources,admin,credentials,outbound}.rs`, moves only [A] | done: every body parser in `forms.rs`, every query parser in `query.rs`, a file a family of handlers; `mod.rs` keeps the dispatch, what the families share, and the tests |
| P12 | `platform.rs` reads `storage_cursor_key` with SQL of its own: belongs beside `storage::cursor::Sealer` [A] | done |
| P13 | Rule 6 by machine: `tokio::spawn` disallowed outside one owner type; `OwnedTask` (in `sent.rs`) and `ProgramBodyTask` (`runner/host.rs`) are two owners of the same thing [A] | partly after #100: `OwnedTask::spawn` is the one way outside `engine/` and `runner/`; kept `OwnedTask::new` for the runner; two test spawns await a result (`outbound/limits.rs`, `storage/bodies.rs`); the lint is not yet set |
| P15 | SQL string literal quoting: the same `'..'` body in `own_db.rs`, `tool/local/standins.rs`, `own_db/history.rs` (a forward); home beside `platform_db::quote_identifier`. `structure/standin.rs::{ident,literal}` escape differently and stay [A] | done |
| P16 | `fn get(row, index)` identical in `registry.rs`, `oplog.rs`, `outbound/mod.rs`, `resources.rs` [A] | done |
| P17 | SHA-256 of a text: `credentials/secret.rs::digest` and `tool_credentials.rs::Digest::of` [A] | done |
| P18 | "Say at most once a minute": `MENTION_EVERY` defined three times (`shares.rs`, `resources.rs`, `own_db.rs`) and the check written twice [A] | done |
| P19 | The abort-on-drop task owner written six times (`usage.rs`, `app_logs.rs`, `own_db/relay.rs`, `platform_db/pool.rs`, `outbound/mod.rs`, `engine/host.rs`, `runner/host.rs`) beside `OwnedTask`; goes with P13 [A] | done outside `engine/` and `runner/` (`usage.rs`, `app_logs.rs`, `own_db/relay.rs`, `platform_db/pool.rs`, `outbound/mod.rs`); `engine/host.rs` and `runner/host.rs` open |
| P20 | `.map_err(DbError::from)?` 358 times where `?` converts already [A]; wide and cosmetic, last | done: 283 sites that were followed by `?` lost the `.map_err(DbError::from)` (355 written before, 72 after; the 72 are values returned or passed on, not followed by `?`); the compiler accepted every site, `DbError` being the only error type with `From<tokio_postgres::Error>` |
| P21 | The bounded read-only transaction prelude twice (`registry.rs`, `oplog.rs`); `own_db/relay.rs` spells `statement_timeout` out inline [A] | done: `platform_db::read_only_within` (registry, oplog); `own_db/relay.rs` sends connection options, not `SET LOCAL`, and stays |
| P22 | Access level names: `resources::{level_name, level_of}`, `registry::Access`, an inline parse in `gateway/mod.rs` [A] | done in part: `gateway` `tx.begin` parses with `resources::level_of`; `registry::Access` stays (serde text is an API message), `resources::check::Which` and `tool/pull.rs` stay |
| P23 | Dead: `storage/cursor.rs::KEY_LEN` [A] (with P10) | done; `grep -rw` over `crates/` found only its definition |
| P24 | Constants twice: `CONNECT_TIMEOUT` (`own_db.rs`, `own_db/relay.rs`), `MAX_PRESENTED` (`tool_credentials.rs`, `oidc/tool.rs`) [A] | done |
| T1 | The tool's signed request: after 12 `client::send` sites the same ladder (failed, 401, "its answer is not JSON" 16 times, other status); one `call` in `tool/mod.rs`, each caller keeps its refusal mapper [A] | done: `tool::call`; left on purpose: `browser.rs`, the sign-in, `setup-credential-refused`, deploy's version send (`maybe_live`), `end_at` |
| T2 | The API's shapes are written on both sides: `ApplicationView` (server) and two private `Application` structs (`tool/versions.rs`, `tool/deploy.rs`), the error body read at seven sites, `Disabled`, entries, Grants by `Value` chains. One `wire` module of serde types, the tool reading with `serde(default)` and never re-serialising on the `--json` path [A]. Staged: error body, disabled, Application | partly: the error body is read by `tool::error_words` (not `local/dev.rs`, which reads a report, nor `deploy::refused`, which reads more fields); the two `Application` structs stay (address is `Theirs` in one, `String` in the other, and one needs `contributor`) |
| T3 | Tool helpers twice: `day_of` (`admin.rs`, `outbound.rs`), `signed_in` (`admin.rs`, `outbound.rs`), `text_of` an alias of `text`, the Grant line three times in `admin.rs`, the escape loop of `json_line`/`json_line_ordered` [A] | done (the Grant line of `vibe admin grants --group` in round 6, P30) |
| T4 | Exit codes are bare digits at about 100 `Ending::new(<digit>, ..)` sites; named constructors [A] | done: `tool::Exit` (`Failed`, `Usage`, `Refused`, `NotSignedIn`, from the contract) is what `Ending::new`, `detailed` and `theirs` take; left: a transitional `impl From<u8> for Exit` because five sites in `tool/project_tools.rs` (the other effort) still pass a bare `1`: delete the impl when they say `Exit::Failed` |
| T5 | `tool/mod.rs::installation(kept)` only forwards to `kept.at()` (14 sites beside 59 direct) [A] | done |
| T6 | The template's file list (`tool/template.rs`) is kept by hand against `crates/vibe/template/`: a file added there is silently absent from `vibe new`; `build.rs` can walk it, or a test compares [A] | done: unit tests in `tool/template.rs` compare the folder with `TEXT_FILES` |
| T7 | `project.join("resources").join(name)` at seven sites [A] | done: `tool::resource_folder`, `tool::resources_folder` |
| P14 | The inline hex in `tool/project_tools.rs:146` | after #100 |
| P25 | The hyper loop "drive the connection beside the answer" in `tool/client.rs`, `oidc/http.rs`, `tool/local/download.rs` | done: `http_drive::until_answered` (a new leaf module); timeouts stay around the call |
| P26 | A Resource's name parser (`tool/admin.rs::a_resource_name`, `tool/pull.rs::resource_name`) and the Application-name refusal's `Invalid` words (`tool/admin.rs`, `tool/new.rs`) | done: `tool::{a_resource_name, not_an_application_name}`; the `Reserved` arm stays per site (different words) |
| P27 | The `as` argument parsed three times (`gateway/mod.rs` twice, `gateway/storage.rs`) | done: `gateway::read_actor` |
| P28 | The JSON of a statement the check refused, built twice in `gateway/mod.rs` | done: `refused_to_wire` |
| P29 | `storage/directory.rs`: `in_time` and `in_time_until` | done: one body, `in_time_setting`. `clean`/`undo_made` and `head`/`get` stay: they share a tail, not a body, and a helper would not be simpler |
| P30 | `tool/admin.rs`: the `grants` array with "and {more} more" twice | done: `grants_listed`. The Group branch of `vibe admin grants` now goes through `grant_line` (T3's Grant line): the Resource and its kind stand where the Group does, the output is byte-identical (a second pass of `Theirs` leaves an escape as it is) |
| P31 | `dashboard/admin_pages.rs`: five cards that did not go through, and the busy sentence twice | done: `write_card`, `BUSY_WORDS`; the HTML is as it was |
| P32 | The names the platform keeps typed by hand in `tool/new.rs` and `api/applications.rs` | done: `origin::reserved_names_text` (its order is the typed one; a unit test says it) |
| P33 | A Resource's kind parsed by hand | done on the server (`api/forms.rs`, `registry.rs::declared_of`, `dashboard/admin_pages.rs`) and in the tool where it is a plain parse (`tool/pull.rs`, `tool/admin.rs::kind`): `ResourceKind::of`. Left: `resources.rs::resource_of` (any other text is a database there, not a refusal), the tool's matches on a kind string that fall back or compare (`tool/admin.rs`, `tool/check.rs`, `tool/deploy.rs`, `tool/local/standins.rs`, `tool/local/page.rs`, `dashboard/admin_pages.rs::grant_form`) |
| P34 | Postgres's identifier limit (63 bytes) as a bare literal in five places | done: `platform_db::IDENTIFIER_BYTES`; every module that had the literal is listed after `platform_db`. `registry`'s DNS-label 63 and the message texts that say 63 stay |
| P35 | `own_db::FORM` is raised by hand when the schema or the grants change, and nothing checked it | done: a unit test hashes `own_db_schema.sql` and the grants and names the new hash |
| P36 | `own_db::vm_grants` lists `vm.*` functions by hand against the schema | done: a unit test requires each function of `vm` to be granted or in a list of the ungranted ones (eight today) |
| P37 | The gateway's three `Work` types (`gateway/mod.rs`, `storage.rs`, `transaction.rs`) repeat `resource_name`, `failed_unsent`, the `Label` and the "log.begin, else unlogged" ladder [A]; the audit path: moves of identical code only | done for the Resource's name (`On::name`) and the label's actor (`On::label_actor`), each written three times; the rest is left (below) |
| P38 | `resources.rs`: the row-lock prelude (`SELECT .. FOR NO KEY UPDATE`) six times with different columns; `set_grant` and `revoke_grant` share twelve lines [A] | left (below) |
| P39 | The Registry's `Kept` is built from two column lists with positions kept by hand (`registry.rs` loader and `kept_of`) [A] | left (below) |
| P40 | `registry.rs`, `resources.rs`, `own_db.rs` (2600 to 3500 lines each) as folders, by moves only, as `api/` | done (round 7) |
| T8 | `--timeout` written eight times in the tool with `300` and `1 to 3600` in the help by hand; the help's words differ by command [A] | left (below) |
| T9 | `tool/local/mod.rs`: `request_alone` and `reset_alone` share their first ten lines [A] | done: `open_alone` is the shared beginning (the last argument of `start_server` is its one difference); `dev.rs::start` keeps its own: it waits in a loop for the lock where the two answer the `vibe dev` at once |

## Black-box harness (`blackbox`)

| # | Task | State |
|---|---|---|
| B1 | The four-lint `#![allow(...)]` header at the top of some 350 test files: set once in `blackbox/Cargo.toml`'s lint table, then `clippy::allow_attributes = "deny"` [A] | left as it is: the four lints are allowed for helper functions of test files, which clippy's `allow-*-in-tests` do not reach; setting them in the crate needs a second lint table that repeats the workspace's, a worse duplicate than the header |
| B2 | Dead rig items: 19 `pub` names used nowhere [A] | done |
| B3 | `fn alice() -> User` and friends: 178 definitions in 114 test files, most with the same body; one `blackbox::people` [A] | left as it is: one-line constructors, and the same name is a different person from file to file (`alice` with and without Groups); a shared one would give a name two meanings |
| B4 | `fn keys`, `assert_wrong_command_line`, `fn vm()`, `signed_in`, `send`: identical in 3 to 15 files each [A] | done for `keys`, `send`, `listed`, `lose_dropped`, `answer_of`, `behind_a_proxy` (identical copies only); `assert_wrong_command_line` and `signed_in` belong in `blackbox/src/tool.rs`: after #100 |
| B5 | "blackbox depends on no product crate" is checked only by `scripts/gate.sh`, which is no longer run per ticket: make it a test [A] | done: `blackbox/tests/structure_blackbox_alone.rs` reads `Cargo.lock`; the gate's bash copy is gone |
| B6 | Polling loops: about eight shapes of "until, within, every 100 ms" in the rig; one `wait::until` with the others as thin wrappers [A] | done in part (round 10): `storage::poll_until(within, every, probe, done)` returns the last probe's value; `eventually` and about 30 rig loops (storage, transactions, history, history_shipping, changed_outside, server_log, outbound, outbound_surface, admin, admin_pages, project, shared_database, natives, resources, lost_answer, engine_process, tool_sign_ins, look, generate, firefox, dev, install, local, body, postgres) call it, each keeping its limit, interval and failure words; eight test files too. It lives in `storage.rs` because `lib.rs` could not take a new module (a `wait` module of its own is the better home, later). Left: loops that do something between tries or whose limit starts earlier than the call (`own_tls.rs` `wait_for_fingerprint`, `local.rs` `wait_for_postmaster`, `dev.rs` `listening_or_ended`, `firefox.rs` Marionette connect, `install.rs` Postgres ready, `settle_log`, the samplers, the condvar wait of `log.rs`), the files off-limits this round (`tool.rs`, `vm.rs`, `memory_cap.rs`, `process_*`), and about 100 loops in test files whose message reads state of the loop or whose deadline serves several steps |
| B7 | The rig's servers read a request head with the same loop in six places; `decode_chunked` twice [A] | done (round 10): `http::read_head_lossy` is the head reader of the stand-ins of `local.rs` (two), `harness_downloads.rs` and `browser_harness.rs`; `http::decode_chunked` is the one chunk decoder (`oidc.rs` takes `.ok()` of it). Left, because they differ: `oidc.rs` `read_request` (parses the head, reads the body by length or chunks, stops at `MAX_REQUEST_BYTES`, returns `None`), `outbound.rs` `read_head` (a buffer kept across requests, idle timeout, lazy), `tls.rs` `requests` and `own_tls.rs` `read_answer` (parse bytes already read, or the client's side), `body.rs` (its own, counted reads); `tool.rs`'s copy of the head loop is off-limits this round and is identical to `read_head_lossy` |
| B8 | `release.rs::VERSION` repeats `package_version()` [A] | after #100 (it changes that line) |

## Repository, scripts, documents

| # | Task | State |
|---|---|---|
| R1 | `prototypes/execution-core/runtime-snapshot.bin` (619 KB): nothing reads it [A] | done |
| R2 | ADR statuses: 0020 to 0023 say `proposed` and are shipped; a check that every ADR has a status of a fixed set [A] | done for the check (`blackbox/tests/structure_adrs.rs`) and the seven early records without a status; 0020 to 0023 stay `proposed`: their product choices are the open issues #92, #93, #95 |
| R3 | README.md and AGENTS.md lines that name a state long past ("the first release, v0.1.0") [A] | done for README.md; AGENTS.md's first lines are the product owner's |
| R4 | The version-reading awk three times in `scripts/` [A]; `site/content/commands.md`'s version is not in `release-check.sh` | done: `scripts/package-version.sh`; `commands.md` is being rewritten by #100 |
| R5 | Rust's version in `rust-toolchain.toml` and the `Dockerfile`, Postgres's major in compose and the tool: no check that they agree [A] | done: `blackbox/tests/structure_versions.rs` |
| R6 | The command list of `site/scripts/capture-commands.sh` is typed by hand: a new command never reaches the page, and no test says so [A] | after #100 (it rewrites `capture-commands.sh` and `commands.md`) |
| R7 | The reserved names in the SDK's check beside the program's; twelve `tsconfig.json` copies of the template's; exact npm pins in several `package.json`; the image's name in the workflow, a script and the harness: nothing tied them [A] | done: `blackbox/tests/structure_facts.rs` |
| R8 | `sha256_of` in two release scripts, `refuse`/`fail` the same helper; a sourced `scripts/lib.sh` changes how the scripts are copied and the release tests start them [A] | left (below) |
| R9 | SDK exports nothing outside their file uses (`BUILD`, `structuredResources`, `entrySource`, `mainVerb`, `arrayLiteral`, `decodeValue`, `parseArray`); removing `export` changes the packed SDK's bytes, not its behaviour [A] | left (below) |
| R10 | The release workflow's target list beside `release-check.sh`'s: no check [A] | done: `structure_facts.rs`, `the_released_tool_has_one_list_of_targets` |

## Errors (ADR 0027)

| # | Task | State |
|---|---|---|
| E1 | `thiserror` a direct dependency; every type that is an error derives `Error` and its words are its `#[error]`; the hand-written `Display` and `From` impls go [V] | done (batches 1 and 2) |
| E2 | The low-level readers and the API's and the Dashboard's forms answer a typed error instead of a `String` (47 functions) [V] | done (batches 3 and 4) |
| E3 | The tool: clap's value parsers and the tool's `Result<_, String>` readers | done [V] |
| E4 | Every remaining `&'static str`, `()` and tuple error; the three places that compare an error's text | done [V]; `NotServed` and Storage's `NotChecked` are states and answers, not errors |
| E5 | `blackbox/tests/structure_errors.rs`: the forbidden forms, with the exceptions that remain named and counted | done [V]: four tests; the exceptions are four channel items and five `From<..> for String` |
| E6 | `From<..> for String` marked `TRANSITIONAL` beside four types, for `main.rs`'s `Result<(), String>` | after #100 |
| E7 | The item of the channel a response's body is streamed through is `Result<Bytes, String>` in `sent.rs` and `ingress.rs`, the same as on the runner's side | after #100 |

## The program's log (ADR 0028)

| # | Task | State |
|---|---|---|
| L1 | `log::record` makes a `tracing` event and one layer writes the line; every record's bytes as before [V] | done |
| L2 | `VIBE_LOG` chooses the least level written; a record made while a request is served carries its `request` (contract first, red tests, then the code) [V] | done: the layer holds the level, and `Ingress::handle` serves inside a span |
| L3 | A structure test: nothing on the program's side writes to standard error but the layer, and there is no second logging front door | done [V]: `blackbox/tests/structure_log.rs` |
| L4 | What a dependency says through `tracing` or `log` (the vendored runtime, hyper, rustls) written as a `dependency` record | after #100 (the runtime's events come from the engine's side) |
| L5 | A record made on the engine's threads or on a task the request's span does not reach carries `request` only where it names it itself (`printed`, `uncaught`, `host-call`): the span is handed to those threads [read from code, not run] | after #100 (`engine/`, `runner/`) |

## A known library does a known job (ADR 0027)

Read by an audit on 2026-11-29 [A]; each is checked, and proved the same on every input the program handles, before it is begun. The module that is the thing's home stays; its inside changes.

| # | Task | State |
|---|---|---|
| K1 | Comparing in constant time: one home (`credentials::secret::same`) on `subtle`; `ring::constant_time` is deprecated in the ring that is locked. The tool's control secret had a second comparer [V] | done |
| K2 | Quoting an SQL identifier: `postgres_protocol::escape::escape_identifier` [V] | done; `quote_literal` stays ours (the crate writes ` E'..'` for a backslash) |
| K3 | Percent-encoding (the writing half): `percent-encoding` inside `percent.rs` [V] | done; the reading half stays ours (the crate passes a broken `%` through) |
| K4 | Lower-case hex: `data-encoding`'s `HEXLOWER` inside `hex.rs` [V] | done |
| K5 | `platform_db/address.rs` decodes `%XX` by itself beside `percent::decode` [V] | done: `percent::decode_checked` says which of the two refusals it was |
| K6 | The calendar's writing half on `time`, if the years the program writes are within 0000 to 9999 | kept ours: a Storage file's time is any `i64` and `time` refuses a year past 9999; the reason is beside `calendar::rfc3339` [reported by the implementer, read from `time` 0.3.55] |
| K7 | `own_tls.rs` reads DER by hand beside `der-parser`, which is in the build; a corpus test first | kept ours: `der-parser` reads a five-byte length that ours refuses, so an operator's words would change; a unit test pins the difference |

Kept as the program's own, because the crate answers differently where an outsider would see it (ADR 0027 names each): strict percent-decoding and the reading of a query, the reading of an RFC 3339 time, the quoting of an SQL literal, HTML escaping, cookies. Kept because nothing of the kind is in the build and the program's own is small and pinned by tests: the JWT and OIDC checks on `ring`, the sealing of secrets, the pools, the migrations.

## A second scan (2026-11-29, after round 16)

A fresh read-only audit of what the rounds had not looked at one by one: configuration, retries and timeouts, who a caller is and what they may do, the pages, data access, the SDK, shallow modules, names, scripts and dependencies, dead code. [A] until checked.

| # | Task | State |
|---|---|---|
| S1 | SHA-256 of a text as hex written seven times in the program (`hex::encode(&Sha256::digest(..))`) [A] | done [V]: `hex::sha256` |
| S2 | Constants written twice: `HTTPS_PORT` (three and a literal), the tool credential's lengths and a copy of `looks_random`, `MAX_MACHINE`, `MAX_ENTRY_BYTES`, a host's 253 bytes, Postgres's type numbers in `structure` and `executor` [A] | done [V]: `origin::HTTPS_PORT`, `tool_credentials::MAX_PRESENTED` and `credentials::secret::{RANDOM_TEXT_LENGTH, looks_random}`, `oidc::under_way::MAX_MACHINE`, `api::MAX_ENTRY_BYTES`, `outbound::target::MOST_HOST_BYTES`, `executor::oid` |
| S3 | "Within this time, else this problem" written at each site: eight in `tool/local/rows.rs`, eleven in `own_db/` [A] | done [V]: `within` in `tool/local/rows.rs`, `Problem::within` in `own_db/`; `own_db/relay.rs`'s `within` is another thing (it adds a second and maps every error to the step) and stays |
| S4 | The administrators' pages: the pager twice, the "not a place" page twice; a pill's HTML five times with no helper in `theme` [A] | done [V] for the pager and the "not a place" page; the pill is left: its five sites write different class texts (one with a trailing space) and inner shapes, and one helper would need a flag to keep the bytes |
| S5 | `User` has no methods: its Groups' names collected three times, "is in this Group" written three ways; `api/applications.rs` repeats `may_read` inline [A] | done [V]: `User::group_names`, `User::is_in`; `registry/types.rs`'s test against a set is another test and stays |
| S6 | `oidc/sessions.rs` deletes a tool credential's row with its own copy of `ToolCredentials::end`'s statement; the tool's "XDG folder, else under HOME" twice; `PrivateRanges::as_given` has no caller; `build.rs` answers `Result<_, String>` and no test reads it; the SDK's `hasOwn` twice [A] | done [V]: `tool_credentials::end_by_digest`, `tool::user_folder`, `as_given` gone, `build.rs` has a `thiserror` type and `structure_errors.rs` reads it, one `hasOwn` in `sdk/values.js` |
| S7 | `module-map.md`, "Who owns which state", omits the own databases' memory and Logs' count of what was dropped [A] | done [read from code by the implementer; the reviewer did not check the rows] |
| S8 | The harness: lower-case hex written fourteen times; two identical retry loops in `sql.rs`; a stand-in server's accept loop five times; `entry_of`, `entries_of`, `header` in several files [A] | done [V]: `body::hex` and `sha256_hex`, `sql.rs`'s `with_privilege_retries`, `http::Acceptor`, `http::first_header`, `scenario::entries_for` and `the_one_entry` |
| S9 | The structure tests each find the repository's root and walk its files by themselves (seven files) [A] | done [V]: `blackbox/tests/support/mod.rs` finds the root and walks the files once; it cuts comments and whole test modules, and what follows a test module is read |
| S10 | Test-file helpers that are the same lines (`ada_administrator` six times, `lost` four, `reset`, `whole`, and smaller) [A] | done [V] where a home exists (`sessions::ada_administrator`, `lost_answer::assert_lost`, `Local::reset`, `dashboard::whole` and smaller); `locked` (eight times) belongs beside `memory_cap` and waits for #100 |

## Done by hand where a formal mechanism exists (three audits, 2026-11-29)

The product owner's goal of 2026-11-29: every recurring concern is handled by one formal mechanism (a type, a derive, a known library, a framework) and a machine check stops it being done by hand again. Three read-only audits (values and types; the boundaries: SQL, HTTP, HTML, the command line, files, configuration, time, the network, crypto glue; the SDK) looked for classes, not single places. The counts are the auditing agents' ([A]) unless marked [C], which the driving session read in the code. Security first, then by what a mistake would cost.

| # | Class | Count | The mechanism | State |
|---|---|---|---|---|
| H1 | `quote_literal` is right only with `standard_conforming_strings` on, and the platform's own connections do not set it (the Application's sessions do) [C] | 16 callers, 1 connection setting | set it in the connection's options | done [V]: `platform_db::startup_options` sets it on every connection of the program's own |
| H2 | A value written into a page without `escape`: `data-vm-kind` from a stored Declaration's JSON (safe today only because deploy refuses other words) [C]; an Application's name in a path escaped for HTML and not for a URL, where a Resource's is | 1 and 4 | the typed `Declaration`; one helper for a path in a link | done [V]: the kind is read as `ResourceKind`; `theme::path_segment` and `theme::query_value` at every link |
| H3 | The clock read five ways, two of them answering 0 when it fails, so an expired ID token would pass on a machine whose clock is before 1970 [C] | 5 | one `clock` reader that is an error when the clock is; `now` a parameter of the check | done [V]: `clock`; an unreadable clock refuses the sign-in (503) |
| H4 | JSON written with `json!` and read by walking a `Value` | 463 and about 448; 145 shapes | serde derives, one type a shape (ADR 0029, rule 15) | begun: batches 0 and 1 on `main`, 2 reviewed and being run, 3 and 4 under way |
| H5 | Requests routed, and queries, forms, bodies and headers read, by hand on hyper | about 32 routes | `axum`, `tower`, `tower-http` (decided by the product owner 2026-11-29; its own decision record) | begun: ADR 0030; batch 0 on `main` (`hosts`, the routers fall through to the old path) |
| H6 | A row read by the position of its column | 216 to 259 | a reader a row type, by column name, beside its statement | open |
| H7 | A closed set of words carried as a string (access level in three types and about 14 string sites, outcome about 35, actor, a refusal's reason, a Resource's kind, the sign-in mode, the sharing kind) | 51 word functions, about 20 hand `of(&str)` | one enum a set, with serde, clap `ValueEnum` and a reader from a column | open, with H4 and H6 |
| H8 | A name with rules carried as `&str` and checked where it is used (Application, Resource, Group, User id, host, Version number) | `check_name` about 25 sites, `is_resource_name` 12, `is_group` 10 | newtypes that can only hold a valid name, read by serde and clap | open |
| H9 | A secret type written again in each module, each with its own hidden `Debug`; one cleared by a `fill(0)` the compiler may drop | 6 or 7 types, 10 `Debug` | one `Hidden` type with `zeroize` (in the build) | open |
| H10 | State as `bool` parameters and flags (`active: bool` through 14 functions of the gateway beside `refusal: Option`) | 102 parameters in 95 functions | an enum a state | open |
| H11 | A poisoned lock recovered by hand | 149 | one helper, or `parking_lot` (in the build) | open |
| H12 | "At most once in this time" written again | 6 or more | one throttle type | open |
| H13 | Conversions by hand beside a crate the program has: base64 written out (`tool/local/mod.rs`), hex read, Crockford base32, `host:port` split five ways (one wrong for `[::1]`), a Postgres URL | 1, 1, 1, 5, 1 | `base64`, `data-encoding`, `http::uri::Authority`, `url` | open |
| H14 | A raw HTTP/1 server in `tool/browser.rs` with its own security headers | 1 | `hyper`'s server as `tool/local` uses, `theme::own_headers` | open |
| H15 | "Connect, TLS, handshake, drive" by hand | 5 | one client (`hyper-util`'s `client-legacy` is a feature of a crate in the build) | open |
| H16 | The TLS trust read from the environment by each caller, four ways to fail | 4 | made once at start and passed in | open; `main.rs` after #100 |
| H17 | Randomness from three sources with three `NoRandomness` errors | 3 | one `random` home | open |
| H18 | The API's paths written as `format!` strings in the tool beside the server's `Route` | 22 or more | one path function a route, used by both | open, with H5 |
| H19 | The pages are `format!` strings with `escape(` at each value | about 170 `escape(` | a template that escapes by construction (`maud`), or the evidence that by hand is right | open; H2 first |
| H20 | Tables that must agree and are kept so by eye (`level_of` against the events made; filter names in three structs; hand `ALL` arrays) | about 51 names against 71 events | a type a log record (ADR 0029); derived lists | with H4 |
| H21 | Tuples as records | 60 functions | a struct | open |
| H22 | Time as `to_char` text carried as a `String` | 33 | a `Timestamp` type read from the column | open |
| H23 | No statement is prepared: each `query(&str)` is two round trips | 256 | a statement cache a connection, in `platform_db::Pool`; measured first | open (a cost, not by hand) |
| H24 | File modes as octal literals; atomic writes four ways | 18; 4 | named modes; `tempfile` where it keeps each one's promise (not checked) | open |
| H25 | The addresses the gateway never fetches from, as 16 octets taken apart and about 15 range tests | 1 table | a table of prefixes compared with IANA's, `Ipv6Addr::to_ipv4_mapped` | open |
| H26 | The MAC of an Application's session is `sha256(k2 ‖ sha256(k1 ‖ ..))` written twice in Rust and once in SQL | 3 | one function in Rust now; HMAC needs `pgcrypto` and a new format: a decision record | open |
| H27 | The sealed sign-in state is laid out byte by byte, twice | 2 layouts | one type with its writer and reader together | open |
| H28 | The SDK is JavaScript that no type checker reads beside a hand-written `index.d.ts` | 1,680 lines against 505 | TypeScript with `strict`, one source | open |
| H29 | The SDK's errors share no base (`Refused`, `OperationFailed`, 6 `Error`, 22 `TypeError`); four fetch reasons are missing from `Refusal`, so the template's advice needs a cast | 2 classes, 28 throws, 4 words | one exported error class with a typed `code`, checked against the host's reasons | open |
| H30 | Vocabularies in Rust, the `.d.ts`, the contract and the fixtures with nothing holding them equal (14 reasons, 16 kinds, 8 limits) | 3 or 4 copies | generated from the Rust enums, or held equal by `structure_facts` | open |
| H31 | The SDK decides query or execute with a 185-line SQL lexer beside the host's `pg_query`; the Manifest checked in JS and in Rust by different rules; type numbers twice | 1, 2, 2 | the host decides; one rule; one table | open |
| H32 | The fixtures repeat helpers (`json()` 24 times, `message()` 29, `sleep` 15, `describeError` 6) | about 77 | one fixture helper package | open |

Looked at by the audits and found to be one mechanism already: status codes and header names (constants), the answer's builder, the decision about another origin, transactions (`client.transaction()`), the migrations' steps, the splitting of SQL (`pg_query`), the Postgres wire's messages (`postgres_protocol`), comparing in constant time (`subtle`), starting and ending a project tool's process, the TLS configurations, DNS off the async threads, clap for every argument outside `main.rs`, no `as` casts.

## Found while measuring (2026-11-29)

- `vendor/openworkers-runtime-v8/build.rs` names `src/runtime/bindings.rs` in `cargo:rerun-if-changed`; that is a folder now (`src/runtime/bindings/`), cargo takes a path that is not there as always changed, and so every `cargo build -p vibe` runs the build script and compiles the runtime and `vibe` again: about 17 seconds for each test file's first use of the program (measured by an agent with `scripts/test-capped.sh postgres_version`, 2026-11-29). One line (`src/runtime/bindings`); `vendor/` is ADR 0024's while #100 is open, so it is theirs to make, or ours when it lands. The harness no longer hands the test crate's `CARGO_PKG_*` and `CARGO_MANIFEST_*` to that build (the second cause of the same rebuild), and `postgres_version.rs` no longer counts the build in the program's 15 seconds.

## Waiting for a decision (not begun)

- The names `vm` / `vibe` (`@vm/sdk`, `x-vm-` headers, the schema `vm`, the repository `vm-manager`): which are settled and which are drift. A rename is a breaking migration. Filed for the product owner as issue #102.
- "Is this a form" is decided two ways (`dashboard/mod.rs::is_form` strict, `oidc/tool.rs` by prefix): one rule changes an answer for a malformed header.
- `scripts/gate.sh` finds Firefox in 115 lines of bash that repeat `blackbox/src/firefox.rs`: removing the bash loses "stops before anything is built".
- Limits and refusal reasons written in both the SDK (JS) and the host (Rust) with no check that they agree; the prelude is #100's.
- `blackbox/CONTRACT.md` is ordered by ticket, not by topic.
- Environment variables are read by seven hand-written "set, not empty, UTF-8" idioms with three behaviours on an empty value (`VIBE_SECRET_KEY`: an error; others: unset). One reader is possible only if each keeps its rule; `main.rs` is #100's.
- `own_db/relay.rs` connects by hand instead of `Connection::open`: going through it adds a log record and a timeout mapping (a small change of behaviour).
- Three HTTP clients (the tool's, the download's, the OIDC connection's): one shared client changes timeouts and wording.
- Storage's directory walks paths with its own checks: `cap-std` is the known answer and changes which system calls are made.
- The SDK reads a Postgres array by hand beside npm's `postgres-array`: a new dependency of every Application.
- The website's palette (`site/assets/style.css`) and the pages' (`theme.rs`) are one identity under two sets of names, and some values have drifted (the second and third ink): making them one changes how one of the two looks.
- `shares.rs` means a slice of a quota, where CONTEXT.md's "shared with" means who may use an Application; renaming changes the `share-full` log record.
- Atomic file writes in four variants (`tool/mod.rs::write_whole`, `credential_file.rs`, `local/control.rs`, `local/postgres.rs`) that differ in mode, symlink refusal and folder sync.

## Looked at and left as they are

- The Registry's and the Resources' memory (`Known | Unknown{seen, epoch}`): the same protocol in outline, different merges (three generations against one revision, `LetGo`, the stop). One generic would force two state machines of a security-sensitive race into one. Outbound's reload is a third, simpler mechanism.
- `tool/child.rs`, `project_of`, `build.rs`: each already the one implementation.
- `tool/local/download.rs`'s own client: streams to a file and follows redirects; its wording differs from `tool/client.rs`.
- No fixture Application is a trivial copy of another.
- The gateway's three kinds of work (`gateway/mod.rs`, `storage.rs`, `transaction.rs`) each keep their own "begin the Operation log's entry, else answer unlogged": Storage's unlogged record says `own_database: false` where the others say whether a Resource was named, and each builds another entry. One shared ladder would take a flag or a closure per caller [read by the round's implementer, not checked by the driving session].
- The six row locks of `resources/` (`SELECT .. FOR NO KEY UPDATE`): the columns and the statement's text differ; one function would build the SQL at run time and change the bytes sent.
- The Registry's two readers of a kept row (`registry/mod.rs`, `registry/memory.rs`) select different columns in a different order; one list would change both statements.
- `--timeout` in the tool: seven commands, and the help's words differ by command on purpose ("the whole check", "the whole run"); the default is already one constant. A shared argument would change `--help`.
- `sha256_of` and `refuse` in two release scripts: a sourced `scripts/lib.sh` changes how the scripts are copied into the release tests for six shared lines.
- The SDK's exports that only their own file uses: removing `export` changes the packed SDK's bytes for no behaviour.
