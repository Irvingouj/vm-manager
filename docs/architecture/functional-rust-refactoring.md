# Vibe Manager: functional, type-driven Rust refactoring

**Goal:** Make business rules local, execution order explicit and invalid operations hard to express. A maintainer changing a retry rule should need the Jobs model, its policy and its tests. They should not have to reconstruct the rule from SQL, HTTP responses and the scheduler.

**Starting point:** `9a3a496` (v0.1.8). This is an implementation plan, not a change to the external contract. Start at the first unfinished phase below. On resumption, check the working tree, recent commits and linked tickets against the handoff at the end.

Read [the vision](../vision.md), [the glossary](../../CONTEXT.md), [the repository rules](../../AGENTS.md), [the module map](module-map.md) and [the black-box contract](../../blackbox/CONTRACT.md). Use ADRs 0024, 0026, 0033, 0036–0044 for the existing constraints. Earlier refactoring work is recorded in [progress.md](progress.md) and [task-pool.md](task-pool.md).

## How to design a module

1. **Describe its invariant.** Write what callers are allowed to do and what they can observe. Hide representation and constructors. A smaller interface should remove decisions from callers.
2. **Parse once.** Convert transport and database representations to validated domain types. Different meanings get different types even when the parser is shared. Keep compatibility conversions at the edges. Reject inconsistent stored states explicitly.
3. **Decide with pure functions.** Pass time, generated identifiers and observations as values. Given the same state and event, obtain the same new state or refusal. Return a small, domain-specific decision. Keep I/O, logging, randomness, clocks and task creation in the caller that executes it.
4. **Choose the right state model.** Use exhaustive enums with variant-specific data for states recovered at runtime. Use consuming methods and typestate for linear protocols known at compile time. Model independent dimensions separately when they can coexist. Avoid a generic state-machine framework.
5. **Grant narrow capabilities.** Only the checking module may construct evidence of permission. Tie it to the actual User, Application, Version, operation and destination as applicable. Borrow it for a scope or consume it once. Recheck revocable facts where they matter; a Rust type cannot prove that a database row is still current.
6. **Express responsibility through ownership.** A permit, lease, transaction, stream or task has a named owner. Transfer ownership explicitly. Use RAII for synchronous release and bounded, owned work for asynchronous cleanup. A process crash still needs durable recovery.
7. **Compose small concrete interfaces.** Prefer functions, concrete types and exhaustive enums. Introduce a trait where interchangeable implementations or dependency direction justify it. Avoid global contexts, pass-through wrappers, speculative generics and unbounded lists of effects. Keep the existing crate and process boundaries unless an ADR establishes a need to change them.

Logical flow within a feature: **decode → obtain facts → decide → execute atomically where required → translate outcome**. The pure core depends on domain values, never on Postgres, HTTP, V8 or a particular async runtime. A transaction may obtain facts and apply a decision under the same lock or conditional write. Do not introduce a read/decide/write race.

## Delivery order and acceptance criteria

Each phase can take several independently verifiable tickets. Keep types and interfaces close to their first use. File and type names below are design sketches. Choose names in the repository's vocabulary.

### [x] 0. Record the design and establish a baseline

- Check existing issues before creating a milestone map and small, ordered tickets. Link each by title. Record the design choices in ADRs, reconcile them with existing Rust rules and update the module map as dependencies change.
- Capture the starting dependency cycle, change hotspots and relevant latency, memory and cancellation measurements. Use `ingress::serve`, `own_db::migrate::run`, `engine_processes::handle_invoke`, `PlatformGateway` and `Api` as starting points. Line counts are review prompts, never gates.
- Define which pure decisions merit direct tests. The existing Testing Decisions restrict tests below the black-box seam. Establish any extension there and in the repository rules **before** adding such tests. Continue with black-box coverage meanwhile.
- **Done when:** the first Jobs tickets have observable acceptance criteria, a safe verification path and a baseline for comparison.

### [x] 1. Introduce domain types through Jobs

- Distinguish `JobId`, `RunId`, `RequestId`, `LeaseId`, `Revision`, `AttemptNumber`, `JobName` and `SecretName` at the interfaces that need them. Reuse name validation without making unrelated names interchangeable.
- Represent a schedule interval by a validated `Duration` and a point in time by `Timestamp`. Keep seconds, opaque text and wire timestamps compatible. Resolve the distinction between the Job event's `scheduledAt` data and protocol deadlines explicitly in the relevant ADR.
- **Done when:** callers cannot exchange Job and run identifiers, raw row readers cannot bypass validation, and existing commands, JSON, protocol and stored data still work. Avoid a repository-wide mechanical type replacement.

### [x] 2. Make Jobs the reference state machine

Start with `crates/vibe/src/jobs/{mod,delivery}.rs`, `scheduler.rs`, database step 27, ADR 0044 and `blackbox/tests/jobs.rs`. Land the two reproduced regressions as focused fixes with permanent red-then-green tests before broad extraction.

| Sequence to exercise through the real program | Required observation |
| --- | --- |
| One-off commits an effect → Application disabled during execution → blocked → enabled → owner resumes | If retried, the same occurrence keeps `event.id` and `scheduledAt`, advances the attempt within its budget and receives a fresh request id. Never silently start a new one-off. |
| Second failure → pause during backoff → immediate resume | The third attempt cannot start before the original five-second deadline. Check actual Application observations, not only queue metadata. |
| Authorization lookup temporarily fails → recovers | No stale execution, no spent attempt, visible `authorization-unavailable` when the queue can record it. Distinguish unrelated operational failures. |
| Cancel or pause → old worker finishes or lease expires | Stale completion cannot revive work, overwrite a newer decision or free another worker's lease. |
| Restart, Version change, access revocation or missed ticks | Recover within bounds, coalesce missed occurrences and check current authority, access and declaration before every attempt. |

Separate **Job** (owner, Application, schedule), **occurrence** (run id and scheduled time) and **attempt** (number, request id and outcome). Model pending first work, a pending retry and the next recurring occurrence distinctly. Paused and blocked states retain the continuation they need. Terminal states discard payload and authority. A paused or cancelled Job may still have an outstanding worker: model lease occupancy separately.

Put legal transitions and refusals in one pure decision module. A possible interface is `decide(state, event, facts) -> Result<Transition, Rejection>`. Keep retry and scheduling arithmetic pure. The store owns row conversion, transactions, due selection, capacity, lease renewal and conditional writes fenced by lease and revision. Keep the installation-wide limits and original time source. If more durable data is needed, use a new migration and verify upgrade and recovery from v0.1.8 rows; never rewrite an applied step. Document the rollback boundary before changing storage.

**Done when:** all sequences above pass, including the attempt limit and interruption of the final attempt. Scheduled and background Jobs always run as their original User, including retries. Resume may refresh only that same User's authority. Delivery remains at least once where documented; stable identifiers support deduplication, not exactly-once external effects.

### [x] 3. Share execution without synthetic HTTP

- Replace the internal `POST /` and status/header inference in `scheduler::dispatch` with typed HTTP and Job inputs and typed outcomes. Distinguish refusal before dispatch, temporary inability to start, an interrupted attempt and a completed attempt.
- Use one admission path for current sharing, enabled state, serving Version, Trusted context, Limits and the Request runner. Only trusted internal dispatch may invoke a Job. Keep the durable start check immediately before handing off the attempt.
- **Done when:** Scheduler needs no HTTP status, header or extension to decide delivery. HTTP cannot forge a Job. Check request logging, Usage, Operation log and Change history against the contract; any accounting change is a separate product decision.

### [x] 4. Give Ingress explicit stages

- Separate identification, Application lookup, authorization, preparation, execution and response mapping in `ingress.rs`. Preserve refusal priority, static files, body limits, streaming, cancellation and disable races. Only prepared work can reach execution.
- Separate immutable identity and Version facts from resource ownership, lifecycle and observation in `runner::InFlight`. Give each caller only the part it needs.
- **Done when:** the top-level flow exposes ordering, HTTP details stay at the edge, and rejected work cannot acquire execution-only capabilities.

### [x] 5. Compose the Gateway

- Give database, Storage, outbound and Job operations their own typed inputs, decisions and dependencies. Share admission, per-Application budgets, cancellation and result accounting once.
- Break the `app_logs` / `gateway` / `runner` cycle documented in the module map by moving shared facts and ownership to their natural lower-level home. Tighten the dependency check when the exception disappears.
- **Done when:** a domain policy change is local, resource bounds still hold under contention, and the cycle is gone without a catch-all context.

### [ ] 6. Encode authority and Secret use as capabilities

- Build on `authz::decide`. Give only foreground work an enqueue capability. Keep User and Group freshness checks and per-operation Grants. Preserve independent tool and browser authority, with no identity fallback.
- Keep authorization current if a caller disappears while a change commits. Recover uncertain membership, administrator and Application access decisions through bounded read-back.
- Recover OIDC connection changes and pending address bindings if the reply is lost. Prevent sign-ins under a superseded provider from restoring access.
- Bind approved calls to the exact checked HTTPS host, port, resolved destination, Application and Version. Keep Secret injection private and late. Preserve ordinary outbound checks, conflicting-header refusal, redirect handling, rotation and write-only storage.
- **Done when:** internal callers cannot skip required checks, reuse approval for a different target or obtain a clear Secret. Verify `jobs`, `secrets_calls`, `secrets_management`, `secrets_sealed` and `secrets_versions` plus affected neighbors.

### [ ] 7. Model migration commit and recovery

- Split `own_db::migrate::run` into validation, planning, applying, verification, pending-record persistence, commit and settlement. Keep transaction ownership, deadline propagation, role cleanup, serialization and cancellation explicit.
- Distinguish confirmed commit, confirmed rollback and unknown outcome. Reconcile uncertain commits against the durable migration record before deciding what to apply.
- **Done when:** interrupted deployment and concurrent Version changes preserve the recorded structure and migration history. Exercise `deploy_migrations`, `own_database_migrations`, `own_database_failing_migrations` and `history_migrations`.

### [ ] 8. Model engine and stream lifetimes

- A partially read stream carries only its unread remainder. Verify the length used by outbound calls and Storage writes.
- Separate engine lifecycle, invocation, body transfer and recovery in `engine_processes`, `runner`, `body_streams` and `sent`. Represent ownership transfer when a response stream outlives Application code.
- **Done when:** cancellation, overload, crash and restart release the right resources once. Compare latency, memory, allocations and contention with the baseline. Exercise `process_costs`, `process_ends`, `process_restart`, `limits_races` and affected hostile cases under caps.

### [ ] 9. Thin the adapters and assembly

- Move Resource writes, recovery, discovery, Grant and pull policy below the HTTP handlers. Check admission and cleanup with concurrent clients.
- Keep HTTP and tool decoding, refusal presentation and response encoding at the edges. Reuse domain commands and outcomes. Compose installation and local dependencies explicitly in `platform`, `main` and `tool/local`; preserve their different permissions.
- **Done when:** policy is not duplicated in API, CLI or startup code. Verify CLI text and exit codes, HTTP shapes, local behavior and installation behavior. Publish before/after evidence for dependency direction, change locality and runtime cost.

## Verification and handoff

Follow the ticket loop in `AGENTS.md`: specify the contract, have a test agent demonstrate red, then a different implementation agent make it green, one agent at a time. For behavior-preserving changes, first characterize the existing behavior; use a failing check for the missing invariant or architectural constraint. Review every diff and fix findings before closing. Keep fixes distinguishable from mechanical moves.

Use the real binary and Postgres for persistence, races and authorization. Where Testing Decisions allow, add pure decision tables, generated event sequences with independent invariants and compile-fail examples for critical public interfaces. Evaluate `proptest` and `trybuild` only where they earn their cost. Prefer compiler enforcement to new source scanners.

Run `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and the affected tests through `scripts/test-capped.sh` (for example, `scripts/test-capped.sh jobs`). Include applicable structure tests when changing modules, facts, dependencies or ADRs. Follow the repository's scope and memory limits; full gates require an explicit request. Record evidence and log paths. Keep each ticket independently reviewable and reversible. Use `product-decision` issues for product choices.

## Progress

[Functional and type-driven Rust architecture](https://github.com/Irvingouj/vm-manager/issues/141) lists the tickets in order with their dependencies. See [ADR 0045](../adr/0045-domain-decisions-and-their-execution.md) for design and test seams and [the baseline](functional-baseline.md) for measurements and reproduction.

- 2026-12-13 · [Record the Rust design, measure execution and pin existing dependency exceptions](https://github.com/Irvingouj/vm-manager/issues/142) · `d0a9cfa`. The check rejected the two blanket exceptions, then verified three individual backward dependencies. Formatting, workspace Clippy with warnings denied, all 20 capped structure files, `process_costs`, `admin_disable_in_flight` and 23 existing `jobs` tests passed. Local logs in `/tmp/vm-functional/142-{red,green,jobs}.log`.
- 2026-12-13 · [Separate Job names and Secret names from Resource names](https://github.com/Irvingouj/vm-manager/issues/143) · `ecc5f2a`. The compiling control initially failed. All six scoped examples now pass, including five confirmed type mismatches. Formatting, workspace Clippy with warnings denied, all 20 structure files and 50 capped Jobs and Secrets tests passed. Seven CLI comparisons matched v0.1.8. Local logs in `/tmp/vm-functional/143-*.log`, final checks in `143-final.log` and `143-green-doc.log`.
- 2026-12-13 · [Parse Job intervals and occurrence timestamps at the boundary](https://github.com/Irvingouj/vm-manager/issues/144) · `e663f5b`. The program listed a zero interval and dispatched a damaged schedule before the fix. All 27 Jobs tests now pass, including recovery, a late tick at exact microsecond precision and both interval bounds. Formatting, workspace Clippy with warnings denied, 13 structure files, `process_engine`, `process_costs` and the CLI comparisons passed. Local logs in `/tmp/vm-functional/144-{red,http-red,final,runtime}.log`.
- 2026-12-13 · [Distinguish Job, run, request and lease identities and attempt counters](https://github.com/Irvingouj/vm-manager/issues/145) · `92e5051`. Damaged retries and expired workers previously reached Application code. They now block under the selection lock. Formatting, workspace Clippy with warnings denied, all ten scoped examples (eight confirmed type mismatches), seven CLI comparisons, 32 Jobs tests, all 20 structure files, `process_costs`, `process_engine`, `log_request_id` and `api_structure` passed. The warm median was 6.78 ms, p95 7.35 ms and idle engine memory 49,561,600 bytes in one run. Local logs in `/tmp/vm-functional/145-*.log`.
- 2026-12-13 · [Retain a one-off occurrence across disable and resume](https://github.com/Irvingouj/vm-manager/issues/146) · `6d06c74`. Five tests reproduced lost occurrence identity and spent attempts accepted for resume. All 38 Jobs tests now pass, including interrupted third attempts and v0.1.8 blocked and resumed work. Formatting, workspace Clippy with warnings denied, both admin disable files and seven structure files passed. Local logs in `/tmp/vm-functional/146-{red,final}.log`.
- 2026-12-13 · [Keep the retry deadline through pause and immediate resume](https://github.com/Irvingouj/vm-manager/issues/147) · `2e968d7`. The Application recorded starts 0.902 and 4.855 seconds early. A recurring retry waited another interval. The fix preserves the due time through repeated pauses and restart. All 45 Jobs tests passed, including a paused v0.1.8 retry without a deadline and cancellation cleanup. Formatting, workspace Clippy with warnings denied and seven structure files passed. Local logs in `/tmp/vm-functional/147-*.log`.
- 2026-12-13 · [Distinguish temporary Job authorization failure from other failures](https://github.com/Irvingouj/vm-manager/issues/148) · `281e1fc`. Two lookup failures and a final authorization timeout had no visible reason. Review also caught a changed request status when a pause prevented dispatch. All 51 Jobs tests now pass, together with formatting, workspace Clippy with warnings denied, `renewal_not_answered`, `oidc_sign_out`, `log_request_id` and ten structure files. Local logs in `/tmp/vm-functional/148-*.log`.
- 2026-12-13 · [Fence Job settlement and recovery by lease and revision](https://github.com/Irvingouj/vm-manager/issues/149) · `41887dc`. Reproduced stale starts, renewal and settlement after lock waits plus both retention paths dropping live reservations. The common lease check adds no round trip. Formatting, workspace Clippy with warnings denied, 59 Jobs tests, `admin_disable_in_flight` and nine structure files passed after rewording a SQL comment that the timestamp check read as subtraction. Local logs in `/tmp/vm-functional/149-*.log`.
- 2026-12-13 · [Decide Job transitions in one pure model and isolate the store](https://github.com/Irvingouj/vm-manager/issues/150) · `3fc3e9b`. Reproduced queue starvation from damaged rows and four cases of authority expiring during a lock wait. All five pure tests (including generated histories), 64 Jobs tests, `jobs_contention`, `admin_disable_in_flight`, `renewal_not_answered`, `oidc_sign_out`, all 20 structure files, formatting and workspace Clippy with warnings denied passed. The test clock now constructs typed instants directly. The [contention comparison](functional-baseline.md#jobs-under-contention) records five paired runs. Local logs in `/tmp/vm-functional/150-*.log`.
- 2026-12-13 · [Dispatch typed Jobs and HTTP requests through common admission](https://github.com/Irvingouj/vm-manager/issues/151) · `c5e4110`. The Scheduler check found synthetic HTTP. The first typed version misclassified rejections in 18 Jobs tests. The engine now signals failure without reading the thrown value. Full capacity and time limits matched v0.1.8. Formatting, workspace Clippy with warnings denied, 48 focused Rust tests, 176 capped behavior tests and all 20 structure files passed after retiring one SQL exception. Three paired runs gave warm median 6.829 vs 6.579 ms, p95 7.637 vs 7.507 ms and idle engine memory 49,573,888 vs 50,540,544 bytes (v0.1.8 first). Local logs in `/tmp/vm-functional/151-*.log`.
- 2026-12-13 · [Require prepared work for Ingress execution](https://github.com/Irvingouj/vm-manager/issues/152) · `9eb2a3b`. The runner interface check rejected separate arguments. A held body verified refusal priority through static delivery. The new lookup pairs a known Application with its stop signal. Formatting, workspace Clippy with warnings denied, 48 focused Rust tests, 217 capped behavior tests and all 224 structure checks passed. Three alternating pairs gave warm median 6.946 vs 7.105 ms and median disable reply 1.830 vs 1.956 ms (v0.1.8 first). The timing ranges overlap. Logs in `/tmp/vm-functional/152-*.log`.
- 2026-12-13 · [Separate request facts from the resources in flight](https://github.com/Irvingouj/vm-manager/issues/153) · `e8d3bf6`. The dependency check caught Logs reaching into the runner. The race fixture initially failed to compile against the new interface. Overlapping Users and Versions retained distinct request ids, responses and log entries. Formatting, workspace Clippy with warnings denied, 53 scoped Rust tests, 203 capped behavior tests and all 20 structure files passed. See the [memory, contention, heap and cancellation measurements](functional-baseline.md#request-ownership-and-observation), including the discarded profiler run. Local logs in `/tmp/vm-functional/153-*.log`.
- 2026-12-13 · [Remove the Logs, Gateway and Request runner cycle](https://github.com/Irvingouj/vm-manager/issues/154) · `e8d7e2e`. The dependency check found the Gateway importing the Request runner. The cancellation fixture also failed to compile. Both now pass. The program allows zero backward edges. The JSON check caught stale counts after moving two OnceLock reads. Seven exceptions were retired. Transaction rollback and cancelled statements keep the same attribution as Logs. Formatting, workspace Clippy with warnings denied, 53 focused Rust tests, 184 capped behavior tests and all 224 structure checks passed. One warm sample gave median 6.48 ms and p95 7.09 ms. Local logs in `/tmp/vm-functional/154-*.log`.
- 2026-12-13 · [Share Gateway admission and accounting across typed operations](https://github.com/Irvingouj/vm-manager/issues/155) · `64195a9`. The typed dispatcher rejected raw command names. Under a full Application share, both refused operations went unrecorded on v0.1.8. Fixed separately in `b176d1a`. All 487 behavior tests, 224 structure checks, 38 focused Rust tests, two compiler examples, formatting and workspace Clippy with warnings denied passed. [Six paired measurements](functional-baseline.md#gateway-calls-under-load-and-after-revocation) show no consistent latency change. Local logs in `/tmp/vm-functional/155-*.log`.
- 2026-12-13 · [Restrict Job enqueue to fresh foreground authority](https://github.com/Irvingouj/vm-manager/issues/156) · `2bceaac`. Nine races reproduced stale access, Groups or Versions. During review, re-enabling an Application let a stopped browser request enqueue after a 503. That write now rolls back. Only checked API and browser identities can manage and enqueue respectively, with the existing stand-in rules. Formatting, workspace Clippy with warnings denied, 129 focused Rust tests, two compiler examples (E0277), 334 behavior tests including 79 Jobs tests and 224 structure checks passed. [Five pairs](functional-baseline.md#foreground-authority-and-scheduling) showed a median 0.025 ms increase on tool submissions. Local logs in `/tmp/vm-functional/156-*.log`.
- 2026-12-13 · [Keep authorization current when a write loses its caller](https://github.com/Irvingouj/vm-manager/issues/165) · `14bfb8e`. Seven real disconnects left earlier authority in use, including Declared access after a go-back. A transaction owner now publishes or invalidates the affected entries. Formatting, workspace Clippy, 38 focused Rust tests, 279 capped behavior tests including 79 Jobs cases and 224 structure checks passed. Across three pairs, creating 1,000 Groups with a member took a median 3.323 vs 3.272 s and nine warmed operations took a median 10.773 vs 10.840 ms (v0.1.8 first, overlapping ranges). Logs in `/tmp/vm-functional/165-*.log`.
- 2026-12-13 · [Recover sign-in authority after an interrupted connection or binding](https://github.com/Irvingouj/vm-manager/issues/168) · `3afa038`. Eight failures included redirects to a superseded provider, callbacks creating sessions or bindings and a tool credential surviving replacement. Three review cases caught incorrect installation facts and tool retry behavior. The connection generation now stays with the sign-in. Formatting, workspace Clippy, 161 focused Rust tests, 477 capped behavior tests and 224 structure checks passed. [Five pairs](functional-baseline.md#oidc-connection-recovery) showed unchanged complete sign-in medians and overlapping warm request ranges. Logs in `/tmp/vm-functional/168-*.log`.

**Handoff:** Next, [Bind Secret use to the approved outbound destination](https://github.com/Irvingouj/vm-manager/issues/157). Bind each Secret to the checked Application, Version and exact HTTPS destination. Verify one-use delivery, rotation, conflicting headers and redirects.
