---
status: proposed
---

# Every Job runs as one User

The product owner brought scheduled and background work forward and requires **both** to be bound to a User. This is the identity rule for “Scheduled and background work: every run belongs to one User” (#138). The lifetime of unattended authorization is open in #139. The choices below are the agent's.

## Identity and consent

The platform, not a payload or an Application's Manifest, chooses the User from the authenticated request. The binding includes the Application, User and a reference to the authorization used. A reference is not a credential: neither the payload nor a Version contains a bearer token, refresh token or session cookie.

- A User scheduling work or submitting it with the tool consents to execution using that tool sign-in. This sign-in already has its own lifetime, revocation and renewal at the provider, independent of the browser. It is not extended by scheduling work. No new long-lived credential is issued.
- One-off work enqueued through the SDK uses the platform session of the initiating User. It cannot silently borrow a different session or an existing tool credential. A stand-in identity is for installations using that stand-in only.
- At **every attempt**, validate the authorization against the original User, apply the sign-in rules for fresh directory membership, resolve current platform Groups and check Application access. Never continue on the strength of an old Group list after renewal is due. If the authority ends, block execution. Only the same User may resume with a fresh sign-in. Prevent ambient elevation: no fallback to the deployer, an administrator or an Application identity.

This means the work of a person whose access is removed stops, even if the work was valid when submitted. Authorization to a Resource is still checked at each operation. A Job's User may inspect and cancel their own work even after losing access to the Application; that does not grant authority to run it.

## Execution and delivery

Keep the queue in the platform database so that the tool can return when work is durable. Each attempt runs the serving Version and must still be declared by that Version. Use the ordinary execution boundary, fresh Trusted context, request Limits, Operation log and Change history. An internal dispatch is distinct from any outside request. The handler is not an HTTP route.

A recurring Job records the next due time. Missed occurrences coalesce so that a long outage does not start a storm of work. Keep active work, stored payloads, attempts, retained results and concurrency bounded. A run id identifies one occurrence across restarts and retries, while request ids distinguish attempts. Use a durable claim and fence its completion so that stale work cannot overwrite a later decision. A crash after an external effect but before recording success may repeat the effect. Applications should pass the run id to services that support idempotency or record it with their database changes.

In-memory timers alone would lose work on restart. Keeping a User id and Groups without a live authorization would preserve revoked privileges. Running as a Contributor would make audit records attribute work to the wrong person. None are acceptable.

## Recovering an attempt, 2026-12-13

Chosen by the agent for [Distinguish Job, run, request and lease identities and attempt counters](https://github.com/Irvingouj/vm-manager/issues/145), alongside ADR 0036. The first dispatch writes the run id, request id, attempt number and outcome together. An empty history has none of those values. Check the prior history before preparing the next event. Only a retry asks for a successor to its attempt number. Recovery settles the interrupted attempt itself, so a third failure can finish the Job with the same run and request ids.

Management advances the nonnegative revision under the row lock using checked addition. A worker that leaves the transaction still needs its Job id, lease id and revision for completion. If those fields are themselves damaged, the transaction that selected the row can still block it and clear the lease by the primary key `seq` while holding the lock. This key never authorizes a later worker write. A damaged row consumes no further attempts and cannot repeatedly win due selection.

## Interrupting a one-off Job, 2026-12-13

Chosen by the agent for [Retain a one-off occurrence across disable and resume](https://github.com/Irvingouj/vm-manager/issues/146). Disabling an Application may interrupt an attempt after a database change has committed. The worker checks the state under the completion lock. A Job still queued has spent no new attempt. A running one-off has spent the attempt, even if its handler could not report the result. The lease and revision still fence completion.

When attempts remain, the one-off blocks until its User successfully resumes it with current authority. A retry keeps the run id, scheduled instant and payload. It advances the attempt and receives a fresh request id. Interrupting a running third attempt ends the Job as failed and releases its payload and binding. A third attempt still waiting to start remains available.

A pending one-off with a run history always belongs to that occurrence. v0.1.8 could leave the retry flag clear on blocked or already resumed work. Repair it on claim, before choosing the run and schedule. A legacy blocked one-off with three spent attempts remains cancellable and returns the usual invalid-action response on resume. Recurring Jobs still use their retry flag to distinguish a retry from a new tick.

## Pausing a retry, 2026-12-13

Chosen by the agent for [Keep the retry deadline through pause and immediate resume](https://github.com/Irvingouj/vm-manager/issues/147). A retry's original due time is a lower bound, even across a pause. Postgres moves that instant from `next_at` into `check_after` on pause. A paused Job has no visible due time and cannot be claimed. Resume moves the saved instant back unchanged. An overdue retry is immediately eligible, including for a recurring Job. Repeated pauses and restarts preserve the same instant.

For queued work, `check_after` still delays a fresh eligibility check after a transient outage. Paused work needs no such check. Resume requires a live sign-in and current Application access, and dispatch checks eligibility again. Cancellation clears both times. Resuming a blocked Job or a schedule with no retry keeps its existing timing.

v0.1.8 discarded the due time on pause. The scheduled instant records when the occurrence was due and cannot establish when an attempt failed. Treat a paused retry with no saved deadline as due on successful resume. No schema change is needed.

## Unavailable authorization checks, 2026-12-13

Chosen by the agent for [Distinguish temporary Job authorization failure from other failures](https://github.com/Irvingouj/vm-manager/issues/148). A failed lookup of the original tool authorization or browser session, an unavailable provider and an unanswered final check of the live authorization all defer dispatch. Record `authorization-unavailable` when the queue is writable. A definite end of the sign-in still blocks the Job. Every new check must authenticate the original User and obtain current Groups.

A separate dispatch deferral covers a failed start write without attributing it to the User's sign-in. The pool or the outer timeout can cancel the start transaction at any await. The caller retains the active operation across that cancellation. Only the final authorization lookup, including its wait for a share lock, counts as an authorization check in this transaction. An internal typed value carries the cause from Ingress to the scheduler.

When the durable state permits deferral, release the lease and set the next check five seconds ahead. Preserve the occurrence's due time and attempt history. If a commit succeeded but the reply was lost, the locked row is already running. Leave it for lease recovery so the attempt still counts.

A start that updates zero rows has lost its reservation. Its request record retains the existing refusal status of 401. Carry the obsolete reservation as a distinct outcome so the scheduler can release only its own lease. The newer management decision and the User's sign-in remain untouched.

## Lease checks and terminal retention, 2026-12-13

Chosen by the agent for [Fence Job settlement and recovery by lease and revision](https://github.com/Irvingouj/vm-manager/issues/149). An expiry predicate in a locking query can pass before the worker waits for the row. Start, renewal and settlement now use the same SQL in `jobs/live_lease.sql`. A materialized query locks the row by Job and lease id. Only its result is tested against the database clock. This keeps each check in its original statement and adds no database round trips.

A matching revision is required to start or choose the next due time. A worker may still occupy a place after pause, resume or cancellation. It can renew its own unexpired lease, then release it and report its outstanding attempt's outcome. An expired worker leaves settlement to recovery. A replacement lease has a different id. The twenty-second lease, five-second heartbeat and installation limit of four places are unchanged.

Cancellation immediately removes the payload and authorization. Count a still occupied cancellation among the 100 terminal rows retained per Application and User. Keep the occupied rows first and then the newest remaining results. The seven-day visibility cutoff applies even while a worker holds the row. Both the cleanup probe and the bounded delete skip occupied results. After release or expiry recovery, the next cleanup can delete them.

## One model for Job transitions, 2026-12-13

Chosen by the agent for [Decide Job transitions in one pure model and isolate the store](https://github.com/Irvingouj/vm-manager/issues/150). The queue, recovery and direct transition tests use `jobs::model::Workflow`. It accepts a schedule, observed database time, generated identities and management or worker events. It chooses legal transitions, refusals, backoff, coalescing and interruption outcomes. A retry carries the original occurrence and its next attempt number. A fresh tick gets an identity only at dispatch. Only a paused retry can retain an earliest retry time. Historical outcome and the right to run again are separate facts.

The store translates step 27 rows, obtains time from Postgres, checks live authorization, enforces capacity and owns conditional writes. A selected row must supply a coherent history, a valid bounded payload and exactly one usable binding. A damaged row blocks under the selection lock so another User's work can proceed. Resume of an interrupted one-off uses the recorded occurrence even when an older version omitted its retry flag. The model derives this continuation when decoding the row, superseding the earlier repair of the flag during selection. The schema and the existing limits are unchanged.

The lease belongs to the worker independently of the Job phase. The store only lets a current reservation and revision apply the model's scheduling decisions. A superseded worker can release its place and report only its outstanding attempt. A committed start supplies the event handed to the Request runner, sharing the claim's input until the bounded engine message is made. Normal completion and recovery apply the same settlement rules.

A share lock prevents sign-out from racing a start but cannot stop time. Keep the expiry read from the locked tool credential or browser session. Submission checks that expiry against the database time used for the first deadline. Resume checks it at the binding write with both rows locked. Dispatch checks the lease and the authorization at the same database instant after locking the Job. Only a queued Job at the expected revision may start. An expired sign-in blocks dispatch, an unanswered lookup defers it, and an obsolete reservation leaves any running attempt to its current worker or recovery. These checks reuse the existing statements and five-second bound.

## Sharing admission with HTTP, 2026-12-13

Chosen by the agent for [Dispatch typed Jobs and HTTP requests through common admission](https://github.com/Irvingouj/vm-manager/issues/151). The Scheduler owns the claim through settlement and renewal. A `Dispatch` borrows that claim and holds a freshly checked User matching its original identity. HTTP has no path to construct one from headers, a route, extensions or a body.

Ingress makes one admission decision for both sources. It checks sharing before disabled state and pins the serving Version together with its stop signal. The Application and its Resource Grants share the original read-back deadline. A Job must be declared by this Version. Only then may the durable start consume the dispatch and produce the event. Both sources use the same Trusted context construction, Limits and Request runner. The runner supplies the existing protocol fields for a Job when encoding its event. A Job needs no HTTP body pump or first-read signal.

The runner's outcome determines settlement. A fulfilled Job succeeds, a failure or Limit spends the attempt, and a disable interrupts it. An unavailable admission defers work without starting it. A busy runner after a committed start spends the attempt even though no code received it. The request record keeps its original method, path, status and Limit as observations. The same request span covers admission and execution, and the same Logs and Usage path counts work given to code once.

The engine glue handles a thrown Job and a rejected Job promise alike. It signals `uncaught` with no arguments describing the exception. The engine marks failure synchronously and emits `EngineEnd::Failed` even though the runtime still requires a bodyless response. Rejecting the outer promise would cause the runtime to print the rejection. A Job exception may contain the entire private payload, so its value stays inside the guest. HTTP keeps its existing diagnostics.

## Authority at submission and dispatch, 2026-12-13

Chosen by the agent for [Restrict Job enqueue to fresh foreground authority](https://github.com/Irvingouj/vm-manager/issues/156). A browser session is evidence for the Application whose cookie was checked. Only a successful opening of that Application can bind the session or the stand-in User to the serving Version's declaration for enqueue. A load, a local test User and a Job have no such evidence. A foreground call can still enqueue when the serving Version changes if both Versions declare the Job and current access allows it.

The API gate gives a verified manager to a request authenticated by a presented tool credential or the development stand-in. The Authorization header still takes precedence there. A stored digest or session id can refresh the same User for dispatch. It cannot authorize a management action or another enqueue. Revocation and expiry retain the original sign-in's lifetime.

A renewal can commit while an operation waits for a lock. The share lock on the original sign-in now also checks the User id, ordered provider Groups and how those Groups were read. The query returns the new Groups only on a change. Submit and resume check sharing against that membership and retain their previous response on loss of access. A changed membership at dispatch requires fresh admission. Defer the occurrence without spending its attempt.

After the Job row lock, verify current sharing and the declaration again. A disable or a replacement stop signal prevents the start. A changed serving Version still declaring the Job requires fresh admission. Losing access or the declaration blocks the Job. The start write stays provisional until these checks pass. Rolling it back preserves the existing lease for settlement. The five-second bound and number of database round trips stay the same. Each Resource operation continues to check its own Grant.

The stop signal belongs to the original opening. Disabling the Application fires it permanently. Re-enabling creates a new one even if the same Version serves. While holding the sign-in lock, check current access, the current declaration and the original stop signal. Check that signal again after a potentially waiting insertion, immediately before commit. A stopped foreground request cannot leave a Job behind. A worker stopped before start leaves the attempt unspent and the Job blocked until the owner resumes it.
