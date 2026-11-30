# Vibe Manager (working title)

An open-source, self-hosted platform on which an enterprise's employees and their AI coding agents build, deploy and run internal applications against shared, IT-governed infrastructure. Start with `docs/vision.md`.

Milestone 1 is being built. Its spec is the issue "Spec: Milestone 1"; the work is the open issues labelled `ready-for-agent`, each blocked by the ones it lists. Take the first one with no open blocker.

## Agent skills

### Issue tracker

Issues live in this repo's GitHub Issues, driven with the `gh` CLI. See `docs/agents/issue-tracker.md`.

### Triage labels

The five default triage labels, unchanged, and one of our own, `product-decision`. See `docs/agents/triage-labels.md`.

### Domain docs

Single-context: one `CONTEXT.md` glossary and `docs/adr/` at the repo root. See `docs/agents/domain.md`.

## Conventions for this effort

- Use the vocabulary in `CONTEXT.md` in every issue, ADR and document. Refer to map tickets by their title, not by number alone.
- Hard-to-reverse decisions are recorded as ADRs in `docs/adr/`. Research summaries go in `docs/research/`, citing primary sources and marking each claim as verified, read from source, or not verified.
- Written artifacts are in English.

## How code gets written

### The loop for every ticket

The driving session orchestrates; one agent works at a time.

1. **Spec.** The driving session writes the outside interface the ticket needs into `blackbox/CONTRACT.md`, from the ticket's acceptance criteria.
2. **Red tests.** A test agent writes black-box tests from the contract and the acceptance criteria. It does not read the implementation. The tests are seen failing.
3. **Implementation.** A different agent makes them pass. It does not edit the tests or the contract; if it believes one is wrong, it says so and the driving session decides.
4. **Review.** The driving session reads the diff against the Rust rules below and the ticket.
5. **Fix what the review found.** Everything: a defect, a gap in what the ticket promises, a way round a security claim, a path with no test, a cost nobody measured. Each goes back through the loop (the contract if the outside changes, a red test, the implementation). A ticket is never closed over a list of things left open.
6. **Green.** The driving session runs the checks itself: `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and the test files that touch what the ticket changed (its red tests and their neighbours). If one fails, back to the implementation agent until it is green. **The whole gate is not run for a ticket or before a push** until the product owner asks for it (the product owner's decision of 2026-11-21: nobody uses the product yet, the tests pin today's behaviour, and a full run before every push only slows the work).

Then the ticket's commits are pushed and the issue is closed with what was run. A finding that cannot be fixed inside the ticket, because only the product owner can decide it, is filed at once as an issue labelled `product-decision` ("Decisions for the product owner", below) and the ticket stays open until it is answered.

- Black-box tests live in the `blackbox` crate. That crate depends on no product crate, so it cannot reach inside: it starts the real `vibe` binary beside a real Postgres, drives it with commands and HTTP as different Users, and asserts on what an outsider can observe (a response, a command's output and exit code, an Operation log entry, a Change history row, a refusal's reason). Fixture Applications, hostile ones included, live there too.
- Tests below that seam are allowed only where the spec's Testing Decisions name one (the Authorization decision as a pure function, the Request runner with a scripted Application, the SDK's type tests). The test agent still writes them first.
- **A test of hostile code is safe while it is red.** A test that asks the program to survive code that allocates without bound makes the program allocate without bound until the implementation holds, and the agents work on the machine the tests run on (an uncapped run took it down three times in November 2026). So every program the rig starts is watched and ended past a cap (`blackbox/src/memory_cap.rs`: 4 GiB, or what the test sets with `VmOptions::memory_cap_mib`; the hostile files set 768 MiB and start one program at a time); a hostile test uses a size just past the bound it tests and says its worst case while red in a comment; and test files are run through `scripts/test-capped.sh`, each in a systemd scope with a hard memory limit, never bare. An agent that cannot be put in such a scope writes the tests and does not run them.

### Decisions for the product owner

Whatever needs the product owner's decision is an issue labelled `product-decision`, and nowhere else: not a list in a status message, not a note at the end of a ticket (the product owner's decision of 2026-11-23: they pick decisions up from the tracker when they have time).

- **Only product decisions are asked**: what the product does and for whom, what is in a milestone, the order of the work, when a release is made. A technical choice (a bound, a setting, a dependency, how something is built) is the agent's: it is made, and recorded as "chosen by the agent" in the ADR, the contract or the ticket.
- **The issue stands on its own.** It says what the question is in one sentence, the background somebody needs who has not followed the work, the options and what each means for the people who use the product, the default the work goes on with meanwhile, and what would have to change if the answer is another. One decision an issue, or one issue for the choices of one ADR, each of them a line to tick.
- **The work does not wait** where a default can be taken and changed later: the default is taken, the issue names it, and the ticket is closed as usual. Where the choice is hard to reverse, the ticket stays open (above).
- An answered issue is closed with what was decided, and the ADR, contract or ticket it touches is changed in the same commit.

### Git

Work on `main` and push to `main`. No pull requests. No branch unless something truly needs one, and then it is deleted when merged. The gate is run locally, and nothing of the loop ever waits on a remote check: no workflow runs per push or per pull request. The one workflow there may be is the release pipeline, started by a version tag or by hand, which builds, tests and publishes a release (the product owner's decision of 2026-11-18).

That pipeline is `.github/workflows/release.yml`. A release is made from a commit of `main` like this: change the version in every place `scripts/release-check.sh` names (the package `vibe`, `Cargo.lock`, the `Dockerfile`, `deploy/`, `docs/getting-started.md`) and write the notes `docs/releases/v<version>.md`; run `scripts/release-check.sh` until it passes; run the checks of step 6 on what the release changes (the whole gate and `scripts/install-gate.sh` only when the product owner asks, as above); commit and push to `main`; then push the tag `v<version>` on that commit. The workflow checks the versions, builds the image and the tool, and publishes; **it runs no gate and no install tests** until the product is in use (the product owner's decision of 2026-11-21: a release must not wait two hours for the tests; the release gate comes back at about milestone 4). A run started by hand on a branch is a rehearsal and publishes nothing. The details, and what to do when a run fails, are in `docs/releasing.md`.

### The gate

Since 2026-11-21 the gate is run when the product owner asks for it, not for every ticket ("The loop for every ticket", step 6). This section says what it is when it is run.

`scripts/gate.sh` first looks for the browser the browser tests drive: Firefox 128 or later, the program `VIBE_TEST_BROWSER` names (an absolute path, or a name on the `PATH`), else `firefox` on the `PATH`. Without one it stops at once, before anything is built, in the same words as the browser tests' own failure; with one it says in one line which it found and its version. It then runs:

```
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
npm ci && npm test          # once the root npm workspace exists; needs Node 22 or later
cargo test --workspace
```

That `blackbox` depends on no product crate, that the modules of `vibe` depend one way and that the decision records are numbered once each are tests too (`blackbox/tests/structure_*.rs`): they read files only, take a second, and are run with any ticket that adds a dependency, a module or a decision record.

The browser walks (`blackbox/tests/browser_*.rs`) are part of `cargo test --workspace`: they start that Firefox, headless, against the real program.

The release pipeline does not run the gate now ("Git", above). When it does again, on its hosted runner the gate is run by `scripts/gate-hosted.sh`: the whole gate once (`scripts/gate.sh --no-fail-fast`), then each test file that failed once more, alone and one test at a time. The gate's time limits are sized for the machines it runs on every day (12 cores); a hosted runner has 4, and there a few test files that start many programs at once run past those limits when every file runs side by side, though each passes alone. Nothing is skipped: a file that fails twice, npm's tests, or a step before the tests failing fails it, and the log says which files were run again and how each ended. Locally, the gate is `scripts/gate.sh` as above.

`scripts/install-gate.sh` is beside it and not part of it: it builds the container image from the working tree and runs the install tests (`blackbox/tests/install_*.rs`, ignored in the gate) against it with Docker and Compose. Like the gate, it is run when the product owner asks; the release pipeline does not run it now.

The SDK (`sdk/`), its type tests and the fixture projects written with it are one npm workspace at the repository root. The black-box tests build those fixture projects with the SDK's tooling and send them to the real program.

### Rust rules

One Cargo workspace at the repository root. Lints are set once in the workspace and inherited by every crate; Clippy enforces what it can, review enforces the rest. Vendored code under `vendor/` is exempt and is not ours to restyle.

1. **Never `unsafe`.** It is forbidden in our crates. Something that needs it goes behind a safe interface in the vendored runtime or a dependency.
2. **Minimize `clone`.** Borrow first. Share with `Arc` and write `Arc::clone(&x)` so a cheap clone reads differently from a copy. Copying owned data on a request's path needs a comment saying why.
3. **Never an unbounded channel**, or any unbounded queue, buffer or pool. Each has a stated bound and a stated behaviour when full. The unbounded constructors are disallowed in `clippy.toml`.
4. **No panic on the serving path.** Outside tests: no `unwrap`, `expect`, `panic!`, `todo!`, indexing or string slicing that can panic. Errors are values.
5. **No lock held across an `await`**, and no blocking call on an async worker thread.
6. **Every spawned task has an owner** that holds its handle and ends it. No detached `spawn`.
7. **Every wait has a timeout**: on the network, on the database, on Application code.
8. **No `as` cast that can truncate or change sign.** Use `try_from`.
9. **A credential or secret is a type that does not print**: no `Debug` or `Display` that shows the value, and it never enters a log or an error message.
10. **No `#[allow]` without a reason.** Use `#[expect(..., reason = "...")]`.
11. **An error is a `thiserror` type; never `anyhow`, never a bare string.** An enum or struct with `#[derive(Debug, thiserror::Error)]` and an `#[error("...")]` for each variant, converted with `#[from]`. No `Result<_, String>`, `Result<_, &str>` or `Result<_, ()>`, no `Box<dyn Error>` of our own, no `impl std::error::Error` written by hand. A text with no structure is a variant that holds the text (`#[error("{0}")]`), not a `String` in the `Err`.
12. **A word an outsider reads is a method, not `Display`.** A refusal's `reason`, a log record's `error`, an exit code are a method of the type matched exhaustively; `Display` is for a person, and nobody compares an error's text. A refusal that is a normal outcome (what the gateway answers Application code, the Authorization decision, a page, the tool's `Ending`) is not an error and does not implement `Error`.
13. **A known library does a known job.** Where a crate is the de facto answer and behaves the same for every input the program handles, use it, inside the module that is that thing's one home. Where it behaves differently (it accepts what we refuse, it writes other bytes), keep ours and say why beside it. A framework is not swapped inside a refactor.
14. **The program says what happens with `crate::log::report(&record)`, and nowhere else.** A record is a type in the module that makes it (`log::record_type!`, or a hand `impl Record` with `const EVENT` and `const LEVEL`), one type for each event name; the log writes one line a record, made through `tracing` by the one layer in `crates/vibe/src/log.rs` (ADR 0028): the event's name, the fields of the type, the type's own level, and the `request` it was made in. `crate::log::record(name, fields)` remains only for the callers not yet converted (the API, the Dashboard, OIDC, the gateway, Ingress, credentials, TLS, `main.rs`, the runner and the engine): `structure_log.rs` counts them exactly, fails on a name that is also a type, and fails on a name that has no row in `log::level_of`. No `eprintln!`, no `tracing` macro and no subscriber outside that file; the tool prints to a person and is not the log. `blackbox/tests/structure_log.rs` holds it, and `structure_errors.rs` holds rule 11.
15. **A JSON shape is a type.** What the program writes or reads as JSON is a type that derives `Serialize` and `Deserialize`, shared by the writer and the reader, in the module that writes it (ADR 0029). No `json!`, no `serde_json::Value` or `Map` outside `crates/vibe/src/open.rs` (`Open`, the one type for a member of no fixed shape), no `.get("..")` chains over a parsed value. A closed set of words is an enum with `#[serde(rename_all = ..)]`, not a `String`. `blackbox/tests/structure_json.rs` holds it, with counted exceptions that only shrink.
16. **A row is read by the names of its columns, into a type that reads itself** (ADR 0032). A `tokio_postgres::Row` is read with `platform_db::column(row, "name")` or `row.try_get("name")`, the name a string literal in the call: never by position, never by a variable, and never with `Row::get` (it panics; `clippy.toml` forbids it by type). A column the statement computes, or that would repeat in a join, gets an `AS` label, and a bare name in `ORDER BY`, `GROUP BY` or `HAVING` is qualified with its table so that it is not read as the label. A function that reads two columns or more is the body of an `impl platform_db::FromRow for` a row type beside the statement that makes it, and a function outside such an impl takes no `Row`; one read of a named column of a row a function got from its own query (a count, a `RETURNING id`) stays where it is. A closed set of words read from a column is an enum that implements `FromSql` once, through its one reader of words (`oplog::Actor` and `Outcome`, `resources::ResourceKind` and `StoredLevel`, `registry::List` and `EntryKind`); the `Box<dyn Error>` that trait forces is a counted exception in `structure_errors.rs`. `blackbox/tests/structure_rows.rs` holds the reading by name and by type (and bans `SimpleQueryRow`, which clippy cannot ban for the program alone), with counted exceptions that only shrink; the `Row::get` ban is `clippy.toml`'s, and the qualified `ORDER BY` is not held by a test.
17. **The API's HTTP is built one way** (ADR 0030). A route of the API is registered in `api::routes` through `ApiRoute`, which gives every route the same gate (who is calling, then the bounded body) and refuses every other method, `HEAD` among them, with `Allow`. A body is read by `ApiJson`, a query by `ApiQuery`, a segment by `Named` or `RawSegment`; no axum `Json`, `Query` or `Path`. A type `ApiJson` reads (`impl Sends for`) has `deny_unknown_fields` and no member of no fixed shape. A refusal is an `ApiError`, and its `reason` is written once, in `ApiError::reason`. **The pages' HTTP is built one way as well.** A route of the Dashboard is registered in `dashboard::routes::routes`, one of the sign-in address (and Step 4's `/_vm/session`) in `oidc::routes::{routes, session_routes}`, each through `PageRoute` (`page_routes.rs`, the one constructor for both surfaces: each surface fills in its host, its refusals and whether its `405` says `Allow` as a `Surface`; a bare `get(..)` in either `routes()` is refused by `structure_http`), which takes the methods the route has (`GET` also answers `HEAD`) and refuses every other with the surface's `405` page (the Dashboard's with the `Allow` those methods make, the sign-in address's with none). What a surface refuses before any route decides is one layer outside its router (the Dashboard's: who is signed in, the origin rule, then, under `/admin`, whether the person is a Platform administrator; the sign-in address's: the origin rule, then whether OIDC is connected), so it holds whatever the path and the method; the stand-in's malformed headers are refused by `hosts` before either. A query is read by `PageQuery` and a form's body by `PageForm` (`page_input.rs`: strict `percent` decoding, a field the type names given twice refused, the body bounded to 4 KiB within 10 s and read when the route asks, not before), a name in a path by `Name`, each taken as a `Result` so the route says its own words; none by hand. A refusal that is no page of a route's own is that surface's `PageError`, written in its one `IntoResponse`. `blackbox/tests/structure_http.rs` holds it: the forbidden readers, the counted places a router is built (the count only shrinks), the `Sends` types, no second writer of a reason in the moved API files, and, in `dashboard/` and `oidc/`, no `form_urlencoded::parse`, `split('&')`, `percent::decode`, `serde_json::from_slice` or method test outside the counted exceptions (none of them a request's input).
18. **A secret is a `Hidden<T>`** (ADR 0033). It does not print (`Debug` shows `<hidden>`, no `Display`), is wiped on drop (`zeroize`) and has no `PartialEq`: two are compared only with `Hidden::same`, in constant time. It has no `Serialize`: a secret is written only through `Hidden::sealed_form` or `hidden::store`, at the place that seals or stores it, so a derived `Serialize` on a type that holds one does not compile. A field that holds a secret is a `Hidden`, not a `String`, a `Vec<u8>`, an array or `Bytes`; no hand `impl Debug` or `Display` for a type that holds a secret-named one. `structure_classes.rs` holds the rest by reading files (named-field and tuple structs, hand impls, hand wipes), with counted exceptions that only shrink.
19. **Randomness is `crate::random`'s** (ADR 0033): `fill`, `bytes`, `hex`, `uuid`, with one error, `NoRandomness`, which the caller turns into its own refusal (the API's `503` `unavailable`, a page's plain `503`); nothing is made from a weaker source. No `getrandom`, `ring::rand` or `Uuid::new_v4` outside it (`new_v4` panics when the source fails: rule 4). `clippy.toml` bans `Uuid::now_v7`, `rand::random` and `rand::thread_rng`; `structure_classes.rs` holds the rest, with a counted table.
20. **The session MAC and the sealed sign-in state are written once** (ADR 0033). The tag of an attached identity is `IdentityKey::tag`, once for each domain word, held equal to the schema's SQL by tests; the sealed state of a sign-in has a layout type with its writer and reader together (`oidc/under_way.rs`).
21. **A conversion has one home** (ADR 0033): base64 by the `base64` crate, `host:port` by `host_port::split` (where a caller's rule differs, its reason is beside it), the never-called address ranges by the tables of `outbound/address.rs`. `structure_classes.rs` counts what is left.
22. **A file lands one way** (ADR 0033): through `crate::disk`, with a named mode and `write_atomic` for a file that must be whole or not there. No octal mode, `fs::rename` or `set_permissions` outside it. `structure_classes.rs` holds it, with a counted table.
23. **A lock is `parking_lot`'s** (ADR 0033): no poisoning, no recovery by hand, no `std::sync::Mutex`, `RwLock` or `Condvar`. `structure_classes.rs` holds it with a counted table, because `clippy.toml` cannot yet (a std lock is held in the engine, the runner, the gateway and the tool's local run); when the table is empty the three types go into `disallowed-types`.
24. **"At most once in this time" is `crate::throttle::Throttle`** (ADR 0033): one mark with `claim`, `is_due` and `mark`, not an `Instant` compared by hand. A cache that keeps a value with its age, and a state that holds its own time, are not marks and stay as they are.
25. **An HTTP/1.1 client call is made of `crate::client`** (ADR 0033): TLS with the trust passed in (`client::tls`), hyper's handshake (`client::handshake`, with the head's limits when the caller sets them), one request and its answer read whole to a bound (`client::exchange_whole`, `read_bounded`), the connection driven beside the answer (`http_drive`). What differs stays the caller's: the address it connects to (an Application's outbound call connects to the address it judged, never to the name), its time bounds, what an error says. The tool's own port serves with hyper, as the local run does. `structure_classes.rs` counts the handshakes and TLS connectors still written outside `client` (all in `tool/**`).

Rules 1 to 3 are the product owner's, and so is what rules 11 to 25 decide (`thiserror` and never `anyhow`, one way of handling errors, the de facto library where it applies: ADR 0027; the log through `tracing`: ADR 0028; a JSON shape is a type: ADR 0029; a row is read by name into a type: ADR 0032; one mechanism for a secret, randomness, the session MAC, a conversion, a file, a lock, a throttle and an HTTP client call: ADR 0033; from the product owner's goal of 2026-11-29); 4 to 10 and the wording of 11 to 25 were added by the agent in the same spirit and are open to change. An error's `Display` never shows a secret (rule 9).

### Where things live

The modules of the package `vibe` depend one way only: `docs/architecture/module-map.md` lists them in order, says what each is and where the things many modules need have their one home, and `blackbox/tests/structure_modules.rs` fails on a dependence against it (ADR 0026). Before writing a helper, look there for its home; a new module goes into the list. A second copy of something that has a home is a review finding.

A fact that must be written in two files no build ties together (a name the program and the SDK both refuse, a version, the image's name, a file the fixture projects copy from the template) is held by a structure test: `blackbox/tests/structure_facts.rs` and `structure_versions.rs`. Add the pair there when you add such a fact. A large module is a folder with one file a family (`api/`, `registry/`, `resources/`, `own_db/`), `mod.rs` the file to start reading.
