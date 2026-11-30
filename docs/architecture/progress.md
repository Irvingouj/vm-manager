# Entropy reduction: what was done

One entry a round, newest last. What is open is in `task-pool.md`. Every "run" names its log; logs are under `~/vm-work/v/` on the machine the work was done on.

## Where it began (2026-11-29, commit b6f4e96)

- Twenty of the package `vibe`'s forty modules were one cycle (read from the code by `crate::<module>` paths outside comments and tests).
- Five read-only audits (server surface, data and configuration, the tool, the harness, the repository's tooling and documents) gave the task pool; their findings are marked [A] there until the driving session has checked each.
- Baseline: `cargo clippy --workspace --all-targets -- -D warnings` passed on the untouched tree (`~/vm-work/entropy/baseline-clippy.log`).

## Round 1: the modules depend one way

- **One hex encoder** (`crate::hex`): four functions and seven inline copies gone.
- **Back-edges cut**, each by giving a misplaced thing its home: `statement_timeout` to `platform_db` (and the copy spelled out in `own_db/relay.rs` uses it), `BREAKPOINT` to `migration_text`, `OwnedTask` to a module `task`, the installation's key, sealing and secrets from `oidc` to `credentials`, the platform's own names under the domain to `origin` (they were in `ingress`, `oidc`, `dashboard` and, as bare strings, in `registry`), `Answer` to a module `answer`, `ResourceKind` to `resources`; `MAX_RENEWALS` is a number again and `server` checks at compile time that it is a quarter of the connections.
- **Result**: one cycle of three modules is left (`app_logs`, `gateway`, `runner`), named as an exception because the runner is being split by ADR 0024.
- **Held**: `docs/architecture/module-map.md` states the order; `blackbox/tests/structure_modules.rs` fails on a dependence against it. Seen red with a planted `log -> server`, green without. ADR 0026.
- **Run**: fmt, clippy, the package's unit tests (134 passed) and the black-box files `api_applications` (15), `sealed_bound` (6), `oidc_connection` (25): `~/vm-work/v/summary-e1.txt`. `structure_modules` (3) by `scripts/test-capped.sh`.

## Round 2: small things written several times have one home

Begun by a delegated model and stopped before its end; what it left was reviewed by an independent read-only reviewer (old copy against new, one by one) and by the driving session.

- **New homes**: `percent` (a path segment encoded, a strict decoder), `body::read` (a body within a byte bound and a time bound; four call sites keep their own bounds, times and words), `theme::{escape, own_headers, RETRY_AFTER_SECONDS}`, `resources::fits_text` ("1 to N bytes, no control character", written seven times), `platform_db::{quote_literal, column}`, `log::Mention` (say at most once a minute), `storage::cursor::Sealer::from_database`, one `MAX_FORM_BYTES`, `CONNECT_TIMEOUT`, `MAX_PRESENTED`, one SHA-256 of a text.
- **Deleted as dead**: `Resources::is_registered`, `Resources::structure_pool`, `storage::cursor::KEY_LEN`.
- **One difference found and decided**: the two percent-decoders were not the same (`task-pool.md`, P4); the reviewer found that the merge had taken the lax one, which changed the API's refusals. The strict one is kept, with a test.
- **Run**: fmt, clippy, unit tests (138 passed), `structure_modules`; black-box `dashboard_sharing` (15), `dashboard_admin_grant_set` (13), `admin_operation_log` (9), `logs_api` (25), `logs_tool` (12), `outbound_tool` (11), `admin_oidc` (3), `storage_list_passed` (2), `api_structure` (14), `dashboard_application` (11): `~/vm-work/v/summary-e2.txt`; after the decoder's fix `local_dev` (13), `logs_api` (25), `local_dev_commands` (11): `summary-e2b.txt`. (`local_dev` first failed 7 of 13 for want of `npm ci` in the worktree, not for the change.)
- **Not done in this round**: the tool's small helpers (T3, T5, T7).

## Round 2b: the harness and the repository (in a second worktree, merged)

- **Structure tests** (files only, a second each): `structure_blackbox_alone` (nothing `blackbox` reaches in `Cargo.lock` is a package of this repository; the gate's `cargo tree` in bash is gone and `release_gate_browser`'s list of the gate's steps with it), `structure_adrs` (numbered once each without a gap, each with a status), `structure_versions` (Rust's version in three files, Postgres's major in four). `structure_states` (a state a caller picks is an enum, never a bool; counted tables; ADR 0037). `structure_sql` (SQL text is a literal, a constant or a typed statement; no quoting by hand; user SQL passed on is a `Verbatim`; counted tables; ADR 0038). `structure_time` (a point in time is a `Timestamp`, a length of time a `Duration`; time made in SQL only in `calendar.rs`; an uncast `+ $n` in a statement about time; counted tables; ADR 0039).
- **The rig**: nineteen `pub` items nothing used are gone (each looked for in all three checkouts in use); six helpers that test files each wrote for themselves are the rig's (31 files, 400 lines out, 159 in).
- **Scripts**: `scripts/package-version.sh` is the one reading of the package's version.
- **Documents**: the README names no one release; the seven early decision records say `accepted`; `prototypes/execution-core/runtime-snapshot.bin` is gone (its removal is in the commit of the six helpers, by a slip of staging).
- **Run**: clippy over every harness target; `admin_grants_by_group` (8), `outbound_bounds` (4), `tool_sign_in` (16), `grant_lost_answer` (6), `api_resources` (14), `release_gate_steps` (1), `release_gate_hosted` (10): `~/vm-work/v/summary-b1.txt`; `release_gate_browser` (6), `release_check` (6), `release_package_tool` (5), `release_try_tool` (6), `release_workflow` (13), `release_files` (5), the three structure tests: run by hand, each `ok`.

## Round 3: one owner of a task, one signed request of the tool

Written by a delegated model from a brief; read by an independent read-only reviewer (the old drop order against the new for each struct, each migrated call branch by branch), which found no difference an outsider can see; the driving session read `task.rs`, `app_logs.rs` and `own_db/relay.rs` itself.

- **`OwnedTask::spawn`** is the one way a task is started outside `engine/` and `runner/`: five hand-written `Drop`s that aborted a task are gone (`usage.rs`, `app_logs.rs`, `own_db/relay.rs`, `platform_db/pool.rs`, `outbound/mod.rs`), the task declared first in each struct so that it is aborted before the other fields go, as before. `OwnedTask::ended_within` answers whether the task ended in time. Two bare `tokio::spawn` are left, both in tests.
- **The tool's signed request** is `tool::call` (sent, 401, an accepted answer that is not JSON, any other status to the caller's own mapper), with `json_of` and `error_words`; the callers in `admin.rs`, `outbound.rs`, `deploy.rs`, `sharing.rs`, `versions.rs` use it. Readers that take more than a reason and a message from an error body (`deploy.rs::refused`, the failed logins in `admin.rs`) read it themselves still.
- **Small helpers once**: `day_of`, `signed_in`, `escaped_line`, `resource_folder`, `resources_folder`; `installation(kept)` and `admin::text_of` are gone.
- **Left**: the two `Application` structs of the tool (they read different fields); the lint against `tokio::spawn` (after #100, P13).
- **Run**: fmt, clippy, unit tests (138 passed, `~/vm-work/v/e3-unit.log`), `structure_modules` (3); black-box `admin_usage` (3), `logs_api` (25), `logs_kept` (1), `history_shipping` (18), `outbound_tool` (11), `versions_tool` (17), `admin_tool` (12), `admin_grants_tool` (17), `admin_resources_tool` (14), `deploy_needs` (8), `pull_tool` (14), `tool_sign_in` (16): `~/vm-work/v/summary-e3.txt`.

## Round 4: the API's module is a folder

- `api.rs` (5346 lines) is `api/{mod,route,forms,query,applications,resources,admin,credentials,outbound}.rs`, by moves only (a delegated model, in a worktree of its own, merged). Items a sibling needs are `pub(super)`; the paths other modules use are unchanged.
- **Checked** by the driving session with a script (`~/vm-work/entropy/verify-move.py`: the old file's code lines against the new files', without `use`, `mod` and visibility): the only differences are seven signatures rustfmt broke over several lines and one path (`crate::resources::MAX_GRANTS`).
- **Run** on the merged tree: fmt, clippy, unit tests (138 passed, `~/vm-work/v/e4-unit.log`), `structure_modules` (3), `api_applications` (15), `api_resources` (14), `api_structure` (14), `admin_operation_log` (9), `logs_api` (25), `outbound_tool` (11), `admin_oidc` (3): `~/vm-work/v/summary-e4.txt`.

## Round 5: dates, the 503's header, a bounded reading, the template's list

Written by a delegated model from a brief; the diff read whole by the driving session (the old bodies against the new).

- **`calendar`**, a new leaf module: the civil-from-days arithmetic was in `own_tls.rs` and `dashboard/admin.rs`, its inverse inside the API's parser of a time; `rfc3339` and `rfc3339_micros` live there now, and the gateway no longer asks TLS for a date nor the tool the API.
- **`theme::retry_after`**: the five places that set `Retry-After` call it. No whole 503 was merged: no two are the same response.
- **`platform_db::read_only_within`**: a read-only transaction with its time bound, written out in `registry.rs` and `oplog.rs`.
- **`resources::level_of`** reads the access of a transaction begun (it was an inline match in the gateway). `registry::Access` is left: serde reads it and its refusal's words reach the API's answer.
- **Held**: two unit tests in `tool/template.rs` compare the folder `crates/vibe/template/` with the list `vibe new` writes, both ways.
- **Run**: fmt, clippy, unit tests (142 passed, `~/vm-work/v/e5-unit.log`), `structure_modules` (3); black-box `dashboard_admin_operation_log` (13), `admin_operation_log` (9), `admin_applications` (7), `own_tls_start` (41), `own_tls_reload` (7), `storage_raw` (17), `tx_raw_refusals` (4), `tx_raw_basics` (11), `lost_answer` (4), `dashboard_pages` (8), `oidc_renewal` (19): `~/vm-work/v/summary-e5.txt`.

## Round 6: what a second audit found in the large files

A read-only audit of the largest files gave seventeen items; the twelve of low risk were written by a delegated model from a brief, and read by an independent read-only reviewer item by item (the old code against the new; for the pages the HTML rebuilt, for the tool's lines the text), which found no difference an outsider can see. The driving session ran the checks.

- **Once now**: the loop that drives a hyper connection beside its answer (`http_drive::until_answered`, three copies); the tool's parser of a Resource's name and the words for an Application's name; the gateway's reading of `as` (`read_actor`, three copies) and the JSON of a statement the check refused; `in_time` and `in_time_until` of Storage's directory; the tool's listing of Grants (and the Group line goes through `grant_line`); the five Resource cards of the admin pages (`write_card`) and the busy sentence.
- **One statement of a fact**: the reserved names' text is built from `origin::RESERVED_NAMES`; `ResourceKind::of` parses a kind; `platform_db::IDENTIFIER_BYTES` is Postgres's 63.
- **Held**: `own_db`'s `FORM` has a fingerprint of the schema and the grants beside it, and a test fails when they change without it; a test requires each `vm.*` function of the schema to be granted or named as not granted on purpose; a test pins the reserved names' text.
- **Left** (in the pool): the gateway's three `Work` types, the `--timeout` option written eight times (its help differs by command), the row-lock prelude of `resources.rs`, the Registry's two column lists, `request_alone`/`reset_alone`.
- **Run**: fmt, clippy, unit tests (146 passed, `~/vm-work/v/e6-unit.log`), `structure_modules` (3); black-box `admin_grants_tool` (17), `admin_grants_by_group` (8), `admin_resources_tool` (14), `dashboard_admin_resource_page` (18), `dashboard_admin_resources` (9), `dashboard_admin_grant_revoke` (11), `dashboard_admin_grants_refused` (5), `oidc_connection` (25), `tool_sign_in` (16), `pull_tool` (14), `storage_raw` (17), `storage_durability` (3), `tx_raw_refusals` (4), `history_changes` (7), `own_database_first_version` (7), `api_resources` (14), `api_applications` (15), `local_dev` (13): `~/vm-work/v/summary-e6.txt`.

## Round 7: three more modules are folders

- `registry.rs`, `resources.rs` and `own_db.rs` (2600 to 3500 lines each) are folders, by moves only (a delegated model; a file a family, `mod.rs` the file to start with). Visibility widened to `pub(super)` where a sibling needs an item or a field, never past the module.
- **Checked** by the driving session with `~/vm-work/entropy/verify-move2.py` for each module: the only differing lines are signatures rustfmt broke and the schema's `include_str!` path.
- **Run**: fmt, clippy, unit tests (146 passed, `~/vm-work/v/e7-unit.log`), `structure_modules` (3); black-box `api_applications` (15), `api_resources` (14), `api_versions` (11), `grant_revoke` (11), `grant_lost_answer` (6), `lost_answer` (4), `resource_remove` (26), `admin_disable` (10), `own_database_migrations` (9), `own_database_first_version` (7), `own_database_runtime_role` (6), `history_changes` (7), `history_structure` (16), `sharing_lost_answer` (3): `~/vm-work/v/summary-e7.txt`.

## Round 8: facts no build ties together

A read-only audit of the SDK, the fixtures, the scripts, the site and the documents found no duplicate worth merging (the fixture projects' copies are on purpose: each is a real project a test sends) and several facts written in files nothing compares.

- **Held** by `blackbox/tests/structure_facts.rs` (files only): the SDK's check reserves the names `origin.rs` reserves (seen red with one name taken out of `sdk/tooling/manifest.js`); each fixture project's `tsconfig.json` is the template's; a tool pinned exactly in the npm workspace is one version everywhere; the image's name is one in the workflow, `release-check.sh` and the harness.
- **Corrected**: `blackbox/CONTRACT.md` and ADR 0019 named files that are folders now; `deploy/README.md` said a request body is at most 16 MiB, which is the API's bound, not an Application's (5 GiB and 64 KiB, `ingress::MAX_REQUEST_BODY_BYTES`).
- **Run**: `structure_facts` (4), by `scripts/test-capped.sh`.

## Round 9: the tool's exit codes have names; `?` converts already

Written by a delegated model from a brief; checked by the driving session with a script (each changed file against its old text with the two substitutions undone: 25 of 46 files identical, the others differing first in an import, braces rustfmt added, or the intended change).

- **`tool::Exit`**: the four exit codes of the contract (`Failed` 1, `Usage` 2, `Refused` 3, `NotSignedIn` 4) are an enum; about 108 bare digits are its variants, and a unit test pins the numbers. **Left until #100 lands**: `tool/project_tools.rs` (not ours to edit now) passes a bare `1` at five sites, so `Ending::new` takes `impl Into<Exit>` and a `From<u8>` marked transitional stands; both go when that file says `Exit::Failed`.
- **283 `.map_err(DbError::from)?` are `?`**: `DbError` is the one type with `From<tokio_postgres::Error>`, so the conversion is the same. The 72 left are values returned or passed on.
- **`open_alone`**: the nine lines `vibe request` and `vibe local reset` began with. `vibe dev`'s beginning waits for the lock and is left.
- **Run**: fmt, clippy, unit tests (147 passed, `~/vm-work/v/e9-unit.log`), `structure_modules` (3) and 25 black-box files, all `ok`: `~/vm-work/v/summary-e9.txt`.

## Round 10: the rig's waits and its stand-in servers' reading

Written by a delegated model from a brief (part of it with a script); every converted site read by an independent read-only reviewer against the old loop, looking for a wait made weaker: none found.

- **`poll_until(within, every, probe, done)`** (`blackbox/src/storage.rs`, beside `eventually`, which calls it now; the rig's `lib.rs` is not ours to edit now, so no module of its own yet): some 45 loops of the rig and eight in test files are calls of it, each keeping its limit, its interval and the words of its failure. Left: loops that do work between tries, measure from an earlier instant, or build their message from the loop's state (about a hundred in test files, listed in `~/vm-work/entropy/r10-sites.txt`).
- **`http::decode_chunked`** is the one decoder of a chunked body (the OIDC stand-in had a copy); **`http::read_head_lossy`** the one reading of a request's head by four stand-in servers. The reviewer found that one of them had read 4096 bytes at a time and now read 1024; all read 4096 now.
- **Run**: fmt, clippy and 32 black-box files, all `ok`: `~/vm-work/v/summary-e10.txt`; after the read size, `harness_downloads` (8), `local_reset` (5), `local_request` (14): `summary-e10b.txt`. `browser_harness` failed one test ("expected the browser running before the kill") in two runs made while another build loaded the machine, and passed six times of six run alone afterwards, as did the rig before this round five times of five; taken as load, and written here so that it is known.

## Round 11: the program's log is made through `tracing` (ADR 0028)

- `log::record(event, fields)` is still the one front door. It now makes a `tracing` event (target `vibe::record`, at a level read from the event's name), and one `tracing-subscriber` layer writes the line. The fields travel beside the event and are written once, so every record's bytes are what they were: a unit test compares 16 kinds of record at three times with the old writer kept in the test module.
- Cost, measured by the implementer on a debug build over 200,000 records and not repeated by the driving session: about 6.6 µs a record, as before.
- Run by the driving session: fmt, clippy, the unit tests and 17 black-box files that read the log (`~/vm-work/v/summary-t1.txt`: every line `exit=0`).
- The contract gains two promises that the code does not yet keep (`VIBE_LOG`; a record made while a request is served carries its `request`): their red tests and code are the next batch (L2 of the task pool).

## Round 12: the log's level and the request a record belongs to

- By the loop: the contract first, red tests by a test agent that did not read the code (`log_levels`, `log_request_id`, one more member in three `grant_*` files; seen red in `~/vm-work/v/summary-t2r.txt`), then the code by another agent.
- `VIBE_LOG` (`error`, `warn`, `info`, `debug`; unset: everything) is read once when the layer is put in place, and the layer holds it; `listening` and `log-level-unreadable` are written whatever it says.
- `Ingress::handle` serves each request inside a `tracing` span that holds the request's id, carried across awaits with `Instrument`; the layer adds `request` to a record made inside it, and a record that names its own keeps it.
- Run by the driving session: `~/vm-work/v/summary-t2g.txt` (fmt, clippy, unit tests, the five red files and 13 neighbours) and `summary-t2h.txt` (8 more files that read the log): every line `exit=0`.
- Left for after #100: records made on the engine's threads (L5 of the task pool).

## Round 13: a known library does a known job

- Behind their home modules, each with a unit test that holds the new body to the old one on a table of hard inputs: comparing secrets in constant time (`subtle`; one home, the tool's second comparer gone), quoting an SQL identifier (`postgres-protocol`), percent-encoding's writing half (`percent-encoding`), lower-case hex (`data-encoding`). All four crates were in the build already.
- `platform_db/address.rs` lost its own `%XX` decoder to `percent::decode_checked`.
- Kept, with the reason beside the code: the calendar's writing (the `time` crate stops at the year 9999), the DER reader of `own_tls.rs` (`der-parser` reads a length ours refuses), the strict percent-decoding, `quote_literal`.

## Round 14: errors are one way (ADR 0027)

- Six batches on the branch `entropy/errors`, merged here: every type that is an error derives `thiserror::Error`; about 130 functions that answered a `String`, a `&'static str`, `()` or a tuple answer a type; no code compares an error's text; the words an outsider reads come from a method. Each batch was reviewed by an agent that had not written it, and what it found was fixed before the commit.
- Every text is the text it was: unit tests hold the sentences to the literals of the code before, and the black-box files that read them were run (`~/vm-work/v/summary-x3.txt`, `summary-x5.txt`: every line `exit=0`).
- `blackbox/tests/structure_errors.rs` refuses the old forms. What remains is named and counted in it and waits for ADR 0024: four channel items, five `From<..> for String` for `main.rs`.

## Round 15: the merged tree, and the log's own check

- After the merge of `entropy/errors` the driving session ran fmt, clippy, the unit tests (225 passed, `~/vm-work/v/m1-unit.log`), the six structure tests and 31 black-box files across the tool, the local run, Storage, own databases, OIDC, the API and the log: `~/vm-work/v/summary-m1.txt`, 40 lines, each `exit=0`.
- `blackbox/tests/structure_log.rs`: nothing on the program's side but `log.rs` writes to a standard stream, makes a `tracing` event or span, or puts a subscriber together; no other logging crate is depended on. AGENTS.md has it as rule 14.

## Round 16: the last open tasks of the pool

- The gateway's `On` says the Resource's name and the label's actor once (`On::name`, `On::label_actor`); the three copies of each are gone. Moves only.
- `structure_facts.rs` holds the release workflow's list of targets to `scripts/release-check.sh`'s.
- Looked at and left, each with its reason in the task pool: the row locks, the Registry's two row readers, the tool's `--timeout`, the gateway's unlogged ladder, the release scripts' helpers, the SDK's unused exports.

## Round 17: what a second scan found in the program

- A fresh audit after round 16 (configuration, timeouts, who a caller is, the pages, data access, the SDK, dead code) found fourteen things with one home to give; the task pool has them as S1 to S10, and what it judged not worth a shared home is not listed.
- S1 to S7: SHA-256 as hex has one function; six constants and one copied check have one home each; "within this time, else this problem" is one function in the local rows and one in the own databases; the administrators' pager and "not a place" page are written once; `User` says its Groups; a tool credential's row is deleted by one statement; the build script's errors are a `thiserror` type and the structure test reads it.
- Reviewed by an agent that had not written it: no observable change found; its one reported defect (a test helper that would not compile) was not one, as clippy and the unit tests show; two small things fixed (`executor::oid` is `pub(crate)`; a blank line in `sdk/runtime.js`).
- Run by the driving session: `~/vm-work/v/summary-r17.txt`, 38 lines, each `exit=0` (unit tests: 230 passed, `r17-unit.log`); fmt and clippy again after the two small fixes.

## Round 18 (2026-11-29): the harness's repeats, and what the run found

- S8 to S10: the black-box harness has one home each for lower-case hex, the retry on a privilege not yet granted, a stand-in server's accept loop, the Operation log's readers, and the test files' shared helpers; the structure tests find the root and walk the files through `blackbox/tests/support`.
- Run by the driving session: `~/vm-work/v/summary-r18.txt`, 74 lines, each `exit=0` but `postgres_version` (two tests over the contract's 15 seconds). An agent measured why: the program refuses a Postgres 17 in under 100 ms; the 18 seconds were the harness building the program inside the test's stopwatch, and that build compiled again every time for two reasons (the test crate's `CARGO_PKG_*` handed to it; a vendored build script that names a file that is a folder). The harness and the test are fixed (`~/vm-work/v/summary-r18c.txt`: 5 passed); the vendored line is in the task pool for ADR 0024's owner.

## The goal of 2026-11-29: one formal mechanism for each concern

- The product owner's goal replaced "reduce entropy" by "every recurring concern has one formal mechanism and a machine check". Three audits found 32 classes (the task pool's H1 to H32); ADR 0029 (a JSON shape is a type) and ADR 0030 (axum routes the platform's own surfaces) decide the first two; issue #103 asks about unknown members.
- JSON batches 0 and 1: the pass-through type `Open`, `structure_json.rs` (seven counters whose tables only shrink), rule 15, and the Operation log's entry as one type (`oplog::LoggedEntry`) its writer, the API, the Dashboard and the tool share. Reviewed by an agent that had not written it; its findings fixed (the structure tests stopped reading a file at its first test module; the words of `outcome` and `actor` written three times; missing tests of escaping). Run: `~/vm-work/v/summary-j1.txt` and `summary-j1b.txt` (17 black-box files, each `exit=0` once the worktree had its npm packages; unit tests 247 passed, `j1b-unit.log`).
- Three hardenings (H1 to H3): the program's own connections set `standard_conforming_strings`; a stored kind is typed and a name in a link is encoded before a page shows it; the clock has one reader and an unreadable clock refuses a sign-in instead of counting as 0. Reviewed by an agent that had not written it (no defect; four gaps in tests and one misleading sentence, fixed). Run: `~/vm-work/v/summary-s1.txt`, 27 lines, each `exit=0` (unit tests 252 passed, `s1-unit.log`).
- axum batch 0 (ADR 0030): `axum` 0.8.9 and `tower` in the build; `hosts` holds a router for the API, the Dashboard and OIDC that falls through to the old path; an Application's request never enters a router. The review found that axum adds `Content-Length` and empties a `HEAD` body at the top of a router: the old path's answer is put back as it was, pinned by unit tests. Run: `~/vm-work/v/summary-a0.txt`, 33 lines, each `exit=0` (unit tests 249 passed, `a0-unit.log`).
- Both merged and run together: `~/vm-work/v/summary-m3.txt`, 16 lines, each `exit=0` (unit tests 288 passed, `m3-unit.log`).

## Round 19 (2026-11-29 to 30): the SDK is one TypeScript program, and the JSON is typed (ADRs 0029, 0031)

- The SDK is `sdk/src/*.ts`, compiled by `tsc` with every strict flag, the output committed (commit 90d5671); one error class, `PlatformError`, with a typed `code`, replaces `Refused` and `OperationFailed` (70da954, 76b252f); the host's words (refusal reasons, kinds of failure, limits, type numbers, Resource kinds, Access levels) are generated into `sdk/src/vocabulary.ts` from the Rust enums and a unit test fails when the committed file differs; the SDK reads each answer of the host through one checked parse in `wire.ts` and what it sends is held to `sdk/wire-samples.json`, which the host's own readers read (cc4ac99, e70795c, 3a14cda). The host decides whether a statement reads (`pg_query`), the SDK's SQL lexer is gone. The fixtures share one helper file. `structure_facts.rs` holds ten pairs of facts written in two files.
- JSON batches 3 and 4 (e00e4e6, 97573b8, 9683cdb): the API's views and the tool's readers of them are one set of types; the platform database's JSON, the tool's files and what the tool prints are types; the gateway's answers and arguments are serde types and its words enums (fe3192d, 9db4fd6).
- What the commits say was run is in their messages and was not repeated in the closing pass, which ran only the checks named in round 25.

## Round 20: axum routes every surface (ADR 0030, rule 17)

- Every route of the API is an axum handler registered once through `ApiRoute` (c6b40fd, 5244f5c, 0ffb120, 0fe507b); the Dashboard and the sign-in address through `PageRoute` (167153c, 3816f9d); a body is read when its route asks, to a bound, by `body::read`; a query by `query::read`; a refusal is an `ApiError` or a surface's `PageError`; one layer writes the `request` record (`hosts::record`) (05acc4d, caa9a74). The contract says how a request is read: strict bodies, one rule for a query, `Allow` on a `405`, a field given twice on a page (92ccf06).
- The API's paths and the pages' are one table (`ApiPattern`, `ApiPath`), the tool's too (b45cf55). `structure_http.rs` holds all of it with counted exceptions that only shrink.

## Round 21: one mechanism for each recurring concern (ADRs 0033, 0034, 0035; rules 18 to 27)

- Secrets are `Hidden<T>`; randomness is `random`; the session MAC is `IdentityKey::tag` and the sealed sign-in state has a layout type; conversions have one home; files land through `disk`; locks are `parking_lot`'s outside the engine, the runner, the gateway and the log layer; "at most once" is `Throttle`; an HTTP client call is made of `client`; the tool's port is served by hyper (ce956ec, 91c0541, 9f668ee). `structure_classes.rs` reads the source as a syntax tree (`syn`, imports resolved) (ed1b80d).
- Every HTML page is built by `maud::html!`; `theme::escape` is gone (0ebffb6). The environment is read once into typed `config::Settings`, and a command's arguments are clap's (c17d115).

## Round 22: the log's records are types

- Every record the program writes is a type that names its event and its level (`Record`); `log::record(name, ..)` stays for 9 calls in four files that wait for #100 (97573b8, fd5bb99, f7023a9, d4ec2ab, a52e309, e05e322). `structure_log.rs` has one table of the 85 events and holds it both ways against the source; the contract describes every event.

## Round 23: words, names, states and SQL (ADRs 0036, 0037, 0038; rules 28 to 30)

- A closed set of words is one enum made by `words!`; an Application's name, a Resource's name, a Group, a user id, a version number are newtypes with one constructor (fb2e383, f814d82, 5d68836, 7a3c7ce). A state a caller picks is an enum, never a `bool` (f4f8fdd, c072459). SQL text is a literal and a hole is a typed piece (`Ident`, `Literal`, `Statement`, `Verbatim`; f371197).
- A statement of the platform database is prepared once a connection (`platform_db::Client`, measured, d0554ec); transactions and helpers share it, there is no `Deref` to `tokio-postgres`, and the pool stays ours, with the reasons written (230bd04).

## Round 24: time and shapes (ADRs 0039, 0040; rules 31 and 32)

- A point in time is a `Timestamp` and a length of time a `Duration`, read from and bound to the database as themselves (396898e). Values that travel together have names: tuples of three or more, of one type twice, or with roles across a public edge are structs (60116f0).

## Round 25 (2026-11-30): the closing pass

- `task-pool.md`: every row that did not say `done` was checked against the code and its structure test and rewritten (done, partly with the count of what is left, or open with the evidence); "What is still by hand" lists the rest with counts and reasons, and "Found in the closing sweep" lists seven classes nobody had listed (C1 to C7), open, not fixed.
- `calendar::Day`: a `date` column is read, written as `YYYY-MM-DD` and read back as a type; the one `to_char` of `registry/admin.rs` and its row in `structure_time.rs` are gone. `usage.from` is the same text as before (`black-box admin_usage`, 3 passed; `dashboard_admin_applications`, 8 passed).
- A pooled connection that died with no close or reset is now found by the kernel inside 30 seconds: TCP keepalive (idle 15 s, interval 5 s, 3 probes) and a 30 s user timeout on every connection to a Postgres server (`platform_db::detect_dead_peers`; ADR 0038, "The pool stays ours"). Not tested against a real dropped network path.
- Run in this pass: `cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings` (exit 0); `cargo test -p vibe --lib` (677 passed, 2 ignored); the 18 `structure_*.rs` files each through `scripts/test-capped.sh` (every one `ok`); `admin_usage` and `dashboard_admin_applications` through it. No full gate.

## Round 26 (2026-11-30): second closing pass over the counted tables

- An Application's name travels as `ApplicationName` (now an `Arc<str>` inside, so a copy is a count) from the registry's `Serving` through the request in flight, the gateway, Storage, outbound limits, shares, usage, the identity label, the Logs writer and the Operation log; a user as `UserId` in `User`, Logs entries and Operation log entries. `gateway::application_name` is gone. A printed record's level is `app_logs::ConsoleLevel` and its phase `app_logs::Phase`; the gateway's `operate` and `fetch` take an `Activity`; config's log level is a `words!` set.
- The tool's credential answer is one type, `tool_credentials::MadeView`, for the API and the browser sign-in (no `json!`); the tool's sign-in poll body is a type (`SignInBody`) whose secrets are written by `hidden::store`; `Hidden` derives `Deserialize` through `From<T>`.
- `structure_facts.rs` holds the names the rig and the scripts share (`VIBE_TEST_BROWSER`, its three messages, `VIBE_INSTALL_IMAGE`).
- Tables lowered: `structure_values.rs` NAME_PARAMETERS 1 → 0, NAMED_TEXT_PARAMETERS 59 → 20, NAMED_FIELDS_AS_TEXT 103 → 88, HAND_READERS 21 → 20, WORD_LITERALS 13 → 11; `structure_json.rs` JSON_MACRO 2 rows → 0, HAND_SERDE hidden.rs 2 → 1; `structure_classes.rs` EXPOSE_CALLS oidc/tool 3 → 2 and tool/browser 4 → 1 (moved, visibly, to SERDE_WITH and SERDE_WITH_AND_EXPOSE); `structure_states.rs` PARAMS app_logs gone, gateway/mod 5 → 1.
- Found, not caused here: `logs_kept` fails on this work and on d2d01ff alike: the Logs writer keeps about 64 entries a second once an Application has about 4,000, so the last of 5,150 requests is not readable within 10 s (a probe run against both binaries; the probe was removed).
- Run: `cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo test -p vibe --lib`; `cargo test -p authz` (33 passed); `npm test` (51 passed); the 18 `structure_*.rs` files through `scripts/test-capped.sh`; 12 black-box files near the change through it (all `ok` but `logs_kept`, above). No full gate.

## Round 27 (2026-11-30): third pass, the fence around #100's files lifted for crossings

- The identity label's user is a `UserId` end to end: `executor::Label.user`, `identity()` and its `Who.user_id`, `OwnDatabases::prepare` and the migrator's `sender`, the local run's Builder and test-rows loader (`tool/local/rows.rs` `local_user`).
- A history's `key` is `own_db::HistoryKey` (a map of `KeyValue`, read by the gateway and written by `own_db` as the same JSON); `gateway/args.rs`'s `key_map` is gone. `outbound::Itself` holds a `ListOf` instead of `bare` and `local`. `storage::bodies::take_for_sending` answers the named `Held`. `tool/test_users.rs` reads through `open::read_any`.
- `check.rs` keeps its JSON walk, with the evidence beside it: pg_query 18.1.0's `ParseResult::nodes()` descends into 39 node kinds; the unit test `the_crates_typed_walk_misses_calls_the_check_must_see` shows four listed calls it does not report (in `ARRAY[..]`, an indirection, a `FILTER`, a `COLLATE`) that the check refuses.
- The site's `BASE_PATH` is read by `site/base.mjs` alone (`structure_facts.rs` holds it with `site/README.md`); C6 was found done (no `array_agg` of several columns is left).
- Tables lowered: `structure_values.rs` NAMED_FIELDS_AS_TEXT 88 → 86 (26 → 24 files); `structure_json.rs` VALUE_AND_MAP 75 → 63 (`gateway/args.rs` 10 → 3, `own_db/history.rs` 9 → 4), BARE_READERS 5 → 3, GATEWAY_AS_STR 19 → 16; `structure_states.rs` STRUCTS 10 → 9 (`outbound/mod.rs`); `structure_shapes.rs` ROLES 2 → 1 (`storage/bodies.rs`).
- Run: `cargo fmt --all --check`; `cargo clippy --workspace --all-targets -- -D warnings`; `cargo test -p vibe --lib` (710 passed, 2 ignored); `cargo test -p authz` (33 passed); `npm test` (51 passed); the 18 `structure_*.rs` files through `scripts/test-capped.sh` (all `ok`); 10 black-box files near the change through it (`identity_label` 4, `identity` 4, `history_operation` 24, `history_migrations` 1, `deploy_migrations` 18, `local_test_rows` 15, `outbound_refusals` 12, `outbound_local` 5, `storage_stream_get` 12, `history_changes` 7). No full gate.

## Round 28 (2026-11-30): where the effort ends

- **`tool/test_users.rs` reads the file a person edits through typed shapes.** These are `FileShape`, `UserShape`, `GrantShape` and `OutboundShape`, built over `open::Member` and `ObjectOnly`. The ordered `Json` tree is only written now, through `member_mut`. `copy_grant` takes a `ResourceName` and keeps the typed lists in step. The refusals name the same member, with the same exit code and reason word.
- **The identity label's `actor` is `executor::LabelActor`, a `words!` set.** It is written as the same word, and a unit test checks the bytes `{"actor":"<word>",` for each of the four words.
- **The gateway takes and answers `Open`.** This covers `Args`, `Said`, the `Gateway` trait, `fetch`, `outbound::request::read` and `HistoryAnswer`. `Open` implements `IntoDeserializer`, owned and borrowed. The one place a value crosses to the vendored runtime is `engine/host.rs`: `Open::from` in, `to_runtime` out.
- **The vendored runtime's `watch<bool>` is wrapped at the border.** It becomes `boundary::BodyAsked` and `AskedSignal`, and `BodyAsked::wait` answers an `Asked` enum.
- **The local run's proxy reads a body through `body::read`.**
- **The tool's exit code.** `tool/project_tools.rs` says `Exit::Failed`, so `impl From<u8> for Exit` is gone and `Ending::new` takes an `Exit`. Every `1` there was `Failed`, so no exit code changed.
- **`Registry::serving_names` answers `ApplicationName`s**, the key's shared text, with no copy.
- **`getrandom::fill` is banned in `clippy.toml`.** `random.rs` says so with `#[expect]`.
- **Stale reasons mentioning #100 were rewritten.** This covers `calendar.rs`, `registry/mod.rs`, `clippy.toml`, `structure_json.rs` and `structure_states.rs`. A `grep` for `#100` in `crates/vibe/src` finds none.
- **Tables lowered, read from the files at HEAD and now** (each with rows/hits):

  | Table | Before | After | What went |
  |---|---|---|---|
  | `structure_json.rs` `VALUE_AND_MAP` | 12/66 | 6/38 | the gateway, outbound and history rows; executor/mod 7 → 6 |
  | `structure_json.rs` `GET_BY_NAME` | 2/22 | 1/9 | the `tool/test_users.rs` row |
  | `structure_json.rs` `TO_AND_FROM_VALUE` | 2/2 | 1/1 | |
  | `structure_json.rs` `INTO_VALUE` | 3/4 | 1/1 | |
  | `structure_states.rs` `PARAMS` | 3/4 | 1/1 | engine/host, ingress 2 and the runner; only `boundary.rs` is left |
  | `structure_values.rs` `NAMED_TEXT_PARAMETERS` | 11/20 | 10/19 | |
  | `structure_http.rs` `BODY_READ_ELSEWHERE` | 10/10 | 8/8 | the two `tool/local/dev.rs` rows |

  No count went up. The reasons of `HAND_SERDE` (24) were rewritten row by row.
- **`docs/architecture/task-pool.md`'s closing notes are one section, "Where the effort ends (2026-11-30)".** It covers what each structure test holds, with every table's rows and hits; what is by hand and why; and what is not done.
- **Run on this tree:**
  - `cargo fmt --all --check`
  - `cargo clippy --workspace --all-targets -- -D warnings`
  - `cargo test -p vibe --lib`: 711 passed, 2 ignored
  - `cargo test -p authz`: 33 passed
  - `npm test`: 51 passed
  - the 18 `structure_*.rs` files through `scripts/test-capped.sh`: 188 tests, all `ok`
  - 10 black-box files through it: `pull_test_users` 11, `identity_label` 4, `identity` 4, `history_operation` 24, `outbound_refusals` 12, `storage_stream_put` 18, `local_request` 14, `host_call_held` 9, `resource_remove` 26, `generate_needs` 21, all passed

  No full gate.
