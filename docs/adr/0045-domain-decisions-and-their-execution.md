---
status: accepted
---

# Domain decisions and their execution

The [functional Rust refactoring](../architecture/functional-rust-refactoring.md) starts with Jobs. A retry has one meaning for the Scheduler, the owner resuming a Job and a worker recovering a lease. If each determines the next attempt from its own subset of columns, a resume can lose the occurrence or skip the retry deadline. Technical decisions below were chosen by the agent.

## Decision

**Give each decision one home.** Parse incoming and stored values into domain types at the boundary. Keep constructors private where callers could bypass a rule. A row can contain valid columns in an impossible combination. Reject that combination before making a decision. Keep existing encodings and refusal words in their adapters (ADRs 0029, 0032 and 0036–0040).

**Separate what can happen from the work of making it happen.** A pure function takes domain values, including observed time and generated identifiers where needed, and returns a specific next state or refusal. Keep the clock, randomness, logging, network and database in the caller. The caller retains the lock or uses a conditional write that proves the observations still apply. For Jobs, use database time and fence writes by lease and revision. A failed fence gives the previous worker no right to change a replacement's state.

**Choose a representation that enforces the order.** Use exhaustive enums for states read at runtime. A Job's schedule, its occurrence and each attempt have different lifetimes. A paused Job can still have a worker, so model occupancy independently. For a sequence the compiler can check, make the next step consume the preceding result. For instance, execution accepts only prepared work. Keep each such interface local to the feature. A shared state machine framework would obscure which transitions and resources each feature allows.

**Bind permission to the checked facts.** Only the component that performed a check may issue its proof. Borrow the proof within that scope or consume it once with the exact operation and target it approves. Keep authorization live where it can change. In particular a Job's next attempt checks the original User again, and each Resource operation checks its Grant (ADR 0044). A Secret stays hidden until the platform sends an approved call to the bound destination (ADRs 0033 and 0043).

**Transfer responsibility with the value.** Keep one owner of a permit, lease, transaction, task or stream. Move responsibility to the response when it outlives Application code. Release synchronous resources on drop and keep bounded asynchronous cleanup under an owner with a deadline. Reconcile uncertain commits with durable records after a crash. Preserve process isolation, the direction of dependencies, and Limits (ADRs 0024, 0026 and 0042).

## Admission and preparation, 2026-12-13

Chosen by the agent for [Require prepared work for Ingress execution](https://github.com/Irvingouj/vm-manager/issues/152). Ingress identifies the User and checks the HTTP origin first. Admission belongs under the Request runner so that only the runner can construct its execution input. The registry returns a known Application and its stop signal together from one lock acquisition. For a shared Application, admission reads current membership after lookup and supplies observed access to a pure decision. Only the local run with its chosen test User skips sharing. The Application and its Resource Grants still share one read-back deadline.

An admission owns its source and pins one Version, its stop signal and the request id. HTTP checks the method, stated length and static files in that order. A static stream retains the reader and stop signal without creating a Trusted context, a body pump or any transactions. A Job admission consumes a checked reservation and needs both a declaration and a durable start to prepare the event (ADR 0044).

`RequestRunner::run` consumes one `Prepared`. The source determines enqueue authority and the engine input together. Ingress retains the facts for Logs and Usage. A streaming HTTP response takes the pump and stop signal it needs after the handler finishes. A refusal returns the facts known at that step and carries no permission to execute.

## Request ownership, 2026-12-13

Chosen by the agent for [Separate request facts from the resources in flight](https://github.com/Irvingouj/vm-manager/issues/153). The runner fixes the request id, User, origin, Application, serving Version, declaration and stated body length in `Facts`. Each `InFlight::new` creates a separate lifetime for transactions, bodies, outbound turns and the deadline. A load identifies its sender but always has `Origin::Load`. The program refuses calls as made outside a request even if the engine claims otherwise.

The program task owns its permits and end guard. A call's byte guard holds the program budget for as long as the call owns its arguments. The request's stateless call handle lives inline. Only a response stream takes the reader tasks and stop signal needed beyond execution.

The runner returns the outcome and presentation together. Ingress can keep the stop signal through framing without retaining Gateway authority or an entire request. The Logs writer borrows an `app_logs::Observation` containing the original request id, User id, Application, Version and bounded collector. Sharing the collector keeps the existing cutoff at the response head. The User id then moves into the request record. The Logs writer has no dependency on the runner.

## Gateway request lifetime, 2026-12-13

Chosen by the agent for [Remove the Logs, Gateway and Request runner cycle](https://github.com/Irvingouj/vm-manager/issues/154). The Gateway owns `Facts` and `InFlight`. The runner's host adapter shares the bounded collector with the presentation. An operation that outlives the handler can still use the original facts for its Operation log entry. It has no access to printed lines or the engine.

A wait for cancellation borrows the Application's stop signal and a read-only view of the body registry's existing end signal. Waiting grants no access to a stream, pump or transaction and adds no channel. A disable wins if both signals have fired. Calls made outside a request still complete the refusal and its audit. The runner's guard closes transactions before ending the remaining bodies and streams. A stream transferred to the response keeps its reader.

## Refusal accounting, 2026-12-13

Chosen by the agent for [Share Gateway admission and accounting across typed operations](https://github.com/Irvingouj/vm-manager/issues/155). At v0.1.8 an Application using all 64 places could lose the Operation log entries for refused database and Storage calls. The dispatcher now reads the refusal from the decided work itself. An audit alone uses one of the 256 program places. Authorized work must first take an Application place, holding no program place while it waits. The task owns its places until it finishes.

A refusal during a request still waits for its entry. A free place takes precedence over cancellation, and the five-second wait, original refusal reason and program saturation record still apply. Without a request, the host answers immediately and attempts the entry only if a program place is free.

## Gateway admission and ownership, 2026-12-13

Chosen by the agent for [Share Gateway admission and accounting across typed operations](https://github.com/Irvingouj/vm-manager/issues/155). The host classifies each Application binding when it accepts the call head. The permit keeps that classification through argument delivery. The same command determines the operation recorded at a limit, the place reserved for a Storage body and the operation dispatched. An unknown binding borrows the original word from the head when the Gateway answers it.

A transaction id must resolve in its own request before the Gateway can check Grants. The decision takes only an own database or a named Resource. Every statement gets a fresh decision. Only an authorized call can enter Resource execution. A refusal carries its reason and the information needed for its Operation log entry.

The platform supplies one runtime and one set of budgets to the Gateway. A Job submission must take both places immediately so it cannot join the wait for Resource execution. A transaction retains its connection and its own bounded command queue. An outbound call has its own bounds. A redirect retains the call's places and requires a new decision and entry. A response body that continues after the headers keeps the places until its pump ends.

## Evidence for opening an Application, 2026-12-13

Chosen by the agent for [Restrict Job enqueue to fresh foreground authority](https://github.com/Irvingouj/vm-manager/issues/156). `opening` owns the shared registry lookup and access decision so both the Request runner and the Job store can check access without depending on each other. The runner still owns preparation. A Job dispatch must consume its opening before it can start. The Gateway borrows the resulting request identity through read-only accessors. The signed User, Application, Version and declaration travel as one value.

The installation's sign-in implementations form a closed set. Only the development stand-in can attest to the headers. An Application cookie check and an API credential check issue different evidence. A lookup during Job delivery grants neither of those rights. See ADR 0044 for the locked checks.

The Gateway checks the one-off's name against the original declaration before reserving places. A signed handler declaring Jobs shares its opening through one `Arc`. Every accepted enqueue holds a reference through the queue write. It can finish without retaining the request's streams or transactions and without copying Groups. A signed handler declaring no Jobs needs no such allocation. Its malformed arguments still take priority over a missing declaration. The scripted tool login used by the API gate tests exists only in test builds.

## Cancellation during an authorization write, 2026-12-13

Chosen by the agent for [Keep authorization current when a write loses its caller](https://github.com/Irvingouj/vm-manager/issues/165). Postgres can finish a commit after the client disconnects. In that case the request future can disappear while waiting for the reply, bypassing its ordinary error handling.

For changes to Group membership, Group removal, changes to Platform administrators and changes to an Application's lists, disable or serving Version through a go-back, keep a `platform_db::PendingWrite` outside the timed operation. It consumes the transaction and arms recovery immediately before sending COMMIT. A confirmed write publishes synchronously. If the caller goes away during that wait, dropping the owner immediately makes the affected decisions unknown. Database errors, including errors before commit, retain the same conservative recovery. An ordinary refusal leaves earlier decisions in place.

Each writer identifies the affected entries under its existing locks. Removing a Group uses the Resource ids and Application lists already in hand. A change to the administrators' list samples the loss count while holding the generation lock so a delayed confirmation cannot overwrite a subsequent loss. The existing follower and read-back paths retain their generation and loss checks. A lost creation still leaves an absent Application absent.

The owner adds no database operation, task or heap allocation. Grant and outbound list writes keep their own guards, which also own the audit record or serialize the writer. Sending a Version retains its existing task owner through the end of the write.

## Preparing a migration commit, 2026-12-13

Chosen by the agent for [Order migration validation, planning, application and verification](https://github.com/Irvingouj/vm-manager/issues/158).

The own database's migration turn covers planning, application and role cleanup. The initial record must be a prefix of the Version's list. Before the migration role opens, the parser checks the entire pending suffix. Each checked entry borrows its exact migration and carries its original position and statement ranges. The blocking task receives only the SQL it must parse. Its owner keeps at most eight parses, including those whose callers timed out. A ninth parse fails immediately. A parser that loses its receiver stops between migrations and cannot send SQL.

Each run opens a fresh session with the same deployment deadline. Under the transaction's advisory lock, the migrator compares the record with the Version again. It may skip an additional matching prefix. A mismatch or a shorter record leaves the checked plan unusable. This comparison borrows each name and digest. Each statement still travels with its transaction key and rewrite check. Only an unsteady rewrite needs the line number, so successful statements no longer scan the preceding SQL for line breaks.

Only the transaction module owns the write transaction. A learning run must finish rollback before its observations can reach the next run. The other path consumes the locked run through application, capture checks, record verification and storage of the pending structure. The final statement removes the role's password. Only then can the owner construct `ReadyToCommit`. Its consuming method keeps the comparison turn through commit and settlement. The pending digest still identifies the record to compare if the answer is lost.

The existing 45 second budget includes the turn, parsing, retries, locks and commit. Database cancellation keeps its grace period. Post-commit settlement and closing the role retain their separate ten second bounds. The task sending the Version owns this cleanup even after the caller disconnects.

## Losing the answer to a migration commit, 2026-12-13

Chosen by the agent for [Reconcile unknown migration commits before settlement](https://github.com/Irvingouj/vm-manager/issues/159).

The reply to COMMIT controls the Version's answer. An acknowledgement permits publication and requires no further read. A definite SQL rejection means rollback. A timeout, broken connection, fatal response or SQLSTATE reporting uncertain completion leaves the outcome unknown. Even a successful read after losing the reply preserves the refusal and the previous serving Version.

While holding the comparison turn, the migrator can spend at most two seconds of the remaining migration budget on recovery, including opening the connection and settling the pending structure. This short limit leaves the role's independent cleanup bound unchanged. The platform role opens a fresh read-only transaction at READ COMMITTED and takes the same advisory lock as the writer. A separate statement then observes the record after the writer has finished. The read transaction ends before settlement.

Compare positions, names, recorded hashes and hashes of the stored SQL against the same plan used before commit. The complete expected list confirms commit. The exact prior prefix confirms rollback. A different record or an unavailable reading cannot establish either outcome. Recovery never runs migration SQL. The next deployment still checks the recorded prefix under lock before applying a suffix.

Only a matching record can promote the pending structure. Immediate settlement and a later comparison after interruption use the same conditional update keyed by Application and pending digest. A rollback leaves the previous structure in force. An uncertain outcome retains the existing durable evidence for the next comparison. This uses the stored digest and schema already in v0.1.8.

For an ordinary deployment, a successful read-only structure comparison hands its platform-role connection to the initial migration record read. The comparison snapshot and turn end first. Read the record afresh even when all migrations appear to have been applied already. This removes one authenticated connection per deployment. A failed comparison, a closed session or an attempt to repair capture requires a new connection. Runtime operations discard the comparison session. The migration role retains its own session per run, and recovery after a missing commit reply always opens a fresh connection.

## Contributor decisions after a lock wait, 2026-12-13

Chosen by the agent for [Check current Contributor standing under the Application write lock](https://github.com/Irvingouj/vm-manager/issues/172).

Keep the API's early Contributor checks and refusal order. A User can lose standing while a request waits for another writer. At READ COMMITTED a statement that waits for a row lock can return the updated Application row while its subqueries still see older Contributors and Versions. Take the lock first and read those facts in a fresh statement.

For list changes, lock named Groups of the platform before the Application, in the same order as Group removal. After acquiring the Application lock, `registry::contributor` takes the User's current platform Groups from memory. The next statement checks the Contributor list against the User, their signed-in directory Groups and that snapshot. If platform membership is unknown, a direct or directory entry can still establish standing. An unresolved decision refuses the write. There is no database lookup of platform Group membership. An accepted write can finish after a later change in membership.

The resulting proof owns the transaction and binds it to this User and Application through the write. List edits resolve addresses and enforce the last-Contributor rule under the lock. A go-back compares the locked serving Version with the caller's Version only after standing is established. A refusal leaves both generations unchanged and emits no successful change record. Accepted changes use the same generation checks and lost-commit recovery as other registry writes.

Load the bundle and prepare the own database before taking the Application lock. Recording checks that the locked Application is the one prepared. The same statement that checks standing reads the latest Version's migration list only for recording. The submitted list must continue it before the writer can record the Version. This adds no bundle read and keeps Application code and migrations outside the platform transaction. A refusal after an own database commit preserves those migrations. The next send must still match the committed record.

## Application commands and visibility, 2026-12-13

Chosen by the agent for [Share domain commands and outcomes across API and tool](https://github.com/Irvingouj/vm-manager/issues/162).

Both surfaces ask the registry for an `Editor` before disclosing form problems. It borrows the registry, User and Application name for one command. Only a decoded list change, Version or go-back (ADR 0036) reaches it. The registry checks standing again under the lock as above. The same refusal describes loss of standing at either check. HTTP status, field errors, notices and tool exit codes stay in their adapters.

The command records an actual change of entries or a successful go-back once, using the admitted User and the committed result. A failed own database operation reports the Application, step and optional SQLSTATE. It keeps connection details out of the record. Disabling and enabling take the gate's `administrators::Approval` and derive the actor from it. Both surfaces use the same ten-second bound for the write. The API's earlier lookup retains its independent bound.

One membership observation determines an Application's Contributor flag and sharing visibility. The registry checks opening access or administrator standing for a separate lookup. The Dashboard also needs an exact opening decision and administrator standing to show an open link and usage. A write returns its result even to a User who removed themselves. Their standing on the resulting list determines whether that summary includes sharing. These decisions use the lists already read and require no additional query.

## Checking and deploying a project, 2026-12-13

Chosen by the agent for [Run the project checks once through a common preparation path](https://github.com/Irvingouj/vm-manager/issues/173).

Both commands resolve the project and read the signed-in Builder's Resource list. Deployment requires a clean Git commit before Node runs. `Checks::begin` locates the packages and reads the Manifest. The check command can add its SDK note here. Deployment uses the Manifest to look up the Application, check Contributor standing, read the latest Version and refresh previously pulled Resources.

`Checks::finish` consumes that inspection and runs the remaining checks in order. A missing Manifest still permits migration and type findings. When the Manifest is available, a build problem still permits static file findings. The Manifest result determines which steps can run. The text of a finding has no effect on the sequence. Each command owns its signal handling, deadline and scratch folder. The current stage names the step interrupted. The local run keeps its own order for stand-ins, test rows and serving static files from disk.

Only a successful preparation returns the Manifest with the loaded bundle, source map location and inspected static files. Deployment records pull warnings and changed files in Resource order. It hashes the static files and checks added migrations for data loss before reporting a divergent migration prefix. Its private `Ready` owns the bytes to send, made from that same bundle. Sending has a separate deadline and keeps the source map available for load refusals.

`own_db::first_difference` identifies the first missing migration, different name or changed text. The registry compares the latest Version even after a go-back. The migrator checks the applied record again under lock and retains its independent position, SQL digest and commit checks. The tool computes a project digest only when the recorded name at that position matches. Version comparisons borrow existing digests. The local run also requires equal list lengths before it can reuse a Version.

## Installed and local assembly

The installation and the project share the loading of persisted state and the construction of execution services. The installation starts following Platform administrators as soon as their list is loaded, before potentially slow Registry and Resource loading. It binds the listener before starting execution. The Scheduler accepts only an installed host and takes its database and sign-in from that same host. Its owner stops it before stopping execution.

A local run opens its private platform database through the launcher's loopback port. A project handle identifies that exact pool. Stand-in registration, local Group Grants, local Limits and Version preparation require the matching pool, not just a Resource name, a URL or a flag. Local Ingress has no API, Usage writer or Scheduler. Installed Ingress always checks sharing, including with stand-in sign-in. The body limit applies in both modes.

File workers stop accepting work when their owner drops, including during interrupted startup. Ordinary startup failure and shutdown also wait for them within the file service's bound. The local run drains its Gateway and finishes queued logs before releasing its private Postgres.

## Blocking work through cancellation

Each domain owns its blocking submissions. Dropping a Tokio `JoinSet` requests cancellation of queued tasks. A running call can outlive the wait: its closure must retain the capacity it uses, or a bounded owner must keep the task until it ends. A timeout alone never proves that a worker stopped.

| Owner | Admission and release |
| --- | --- |
| Resource pull | Two per database Resource and 2,000 across the installation, including removed Resources still finishing. No wait for capacity: busy gets its own log entry. The definition worker and settlement share both permits. Either can finish first. |
| Resources | At most 4,096 authorized pull tasks, including busy and Storage answers. At capacity refuse before starting another log entry. Each write gets five seconds. Disconnection cancels catalog work but leaves the owner to finish the entry. |
| Own databases | Eight verifier batches, including work past the caller's deadline. Admission and derivation share five seconds. A separate set of eight migration parsers refuses excess input immediately. |
| Engine manager | Up to 64 forks and separately 4,096 large argument parsers. Full sets reject new submissions. An abandoned child is disposed of on failed handoff. |
| Resolver | 16 per Application, 64 per program. Wait within the caller's deadline. Both permits stay in the lookup. |
| TLS watcher | One outstanding look across ticks. Open nonblocking, following symlinks, then check the descriptor's type. Invalid replacements keep the last good pair. |
| Local command | 272 file calls; exhaustion takes the failed-worker path. One archive per command. A queued unpack holds a weak reference; a running unpack shares cleanup with the command. The last owner removes the staging folder. |
| Administrator and Secret commands | One stdin read at a time. The command ends on timeout. |

The server and tool each give Tokio a final two seconds. This bounds the wait, not the operating system's resolver, filesystem or stdin calls. Domain shutdown (including engine and Storage workers) runs first. `structure_blocking` checks the Clippy bans and the owner and bound stated at each submission. Review the actual permit lifetime separately.

## How to check it

[Testing Decisions](https://github.com/Irvingouj/vm-manager/issues/22) and [the repository rules](../../AGENTS.md) extend the existing test seams for this work in two places.

- Directly test **pure Job transitions**. Tables cover exact instants at a retry boundary. Generate bounded, reproducible sequences of events and check independent invariants after each step. For example, keep a history of dispatched attempts by occurrence and check the budget, stable scheduled time and distinct request ids. Include the event sequence in a failure. Derive expectations independently of the transition functions.
- Use **paired Rust examples** for critical identifier, execution order, authority and ownership boundaries. Compile the permitted use. Change just the operation under test, such as interchanging a Job id and a run id, and check the expected compiler rejection. A broken import must fail the test suite. Keep examples with the product interface and preserve its visibility.

Start with deterministic enumeration and Rust's own compiler diagnostics. Consider a generator with shrinking or a diagnostic harness when a concrete case needs it. These checks supplement real Application, Postgres and HTTP observations. The compiler cannot establish freshness, crash recovery, timing or contention. Keep the black-box rig independent, retain its caps, and check cost against the [baseline](../architecture/functional-baseline.md).
