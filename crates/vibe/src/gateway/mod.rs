//! Body reservation accepts the command identified for the host call.
//!
//! ```
//! use std::sync::Arc;
//! use vibe::gateway::{Command, Gateway, InFlight};
//!
//! fn reserve(g: &dyn Gateway, flight: &Arc<InFlight>, command: Command<'_>) {
//!     let _ = g.body_place(flight, command);
//! }
//! ```
//!
//! A raw operation name cannot be substituted at reservation.
//!
//! ```compile_fail,E0308
//! use std::sync::Arc;
//! use vibe::gateway::{Gateway, InFlight};
//!
//! fn reserve(g: &dyn Gateway, flight: &Arc<InFlight>, command: &str) {
//!     let _ = g.body_place(flight, command);
//! }
//! ```
//!
//! The Operation gateway: the single place every operation from Application
//! code enters the host, is decided, logged and run.
//!
//! Interface: [`Gateway::operate`], called by the Request runner's host
//! side synchronously, inside the Application's call, with the request in
//! flight read at that moment, whether it is still in flight, and the
//! call's arguments' size as the native measured them
//! (vendor/VENDORED.md, patch 17). The bounds on what the request and the
//! program hold of calls not yet answered are decided first
//! ([`calls`], blackbox/CONTRACT.md, "A host call's arguments are
//! bounded"), then the operation. It answers a [`Decision`]: the
//! refusal's reason, if refused, for the program's `host-call` record
//! (written at once, by the caller), and the answer Application code will
//! receive, as a future. Who is asking is never read from anything the
//! Application passes.
//!
//! Operations: `whoami`, and `query` (needs `read`; a read-only
//! transaction) and `execute` (needs `write`; a read-write transaction),
//! each either on a shared database (the read or the write login) or on the
//! Application's own database (its runtime role, crate::own_db), as the
//! User or, on the own database only, as the Application. Either goes:
//!
//! 1. its arguments are read (malformed: answered so, nothing logged or
//!    sent);
//! 2. the Authorization decision ([`authz::decide`]), from the request in
//!    flight, who it acts as, its target, and for a Resource the serving
//!    Version's Declared access and the Resources and Grants in memory
//!    (crate::resources), for the level the operation needs. While memory
//!    does not know a Resource's Grants (a write of them whose answer was
//!    lost), it is asked with none, and where it would refuse `no-grant`
//!    the operation is refused `grants-unknown`; that refusal's task, once
//!    it has answered, reads the Grants back ([`Resources::read_back`]);
//! 3. the statement without its values (crate::statement);
//! 4. the rest runs as a task on the program's runtime, owned here: a
//!    refused operation's Operation log entry is written whole and the
//!    refusal answered. An allowed one is then stopped, with a whole
//!    `failed` entry and nothing sent, if it is an `execute` on a Resource
//!    without a write login (`read-only-resource`) or if the statement
//!    check (crate::check) refuses it (`statement`). Otherwise its entry is
//!    written `unfinished` before anything is sent (if that fails: refused
//!    `log-unavailable`), the statement runs through the Database executor
//!    (crate::executor) labelled with the request in flight, and the entry
//!    is completed, before the answer.
//!
//! The task does not depend on the request: an operation the Application
//! did not wait for still runs to its end and completes its entry. Tasks
//! are bounded ([`OPERATIONS_AT_ONCE`]); past the bound an operation waits
//! up to [`PERMIT_WAIT`] to start, within the Application's call.
//!
//! Transactions (blackbox/CONTRACT.md, "Transactions"; [`transaction`]):
//! `tx.begin` is decided like an operation needing the `access` it asks for
//! on its target, then, within the request's bound ([`PER_REQUEST`]), a task
//! of its own takes a connection, logs the `begin` and begins. `query` and
//! `execute` with `tx` are looked up among the request's own open
//! transactions (`no-transaction` otherwise, with no entry), decided again
//! as the transaction's target and actor, and handed to its task in the
//! order they are made; the task checks, logs, limits and runs them one at
//! a time on its connection. `tx.commit` and `tx.rollback` are handed over
//! the same way. The request's end, the cap ([`CAP`]) and a limit end a
//! transaction from the host's side.
//!
//! Storage (blackbox/CONTRACT.md, "Storage"; [`storage`]): `storage.head`,
//! `storage.get`, `storage.put`, `storage.delete` and `storage.list`, each
//! on Application private files as the Application, or on a Storage Resource
//! as the User. Shared operations use the same Authorization
//! decision after matching kinds (a Storage operation only against names
//! declared and registered `storage`, a database operation only against
//! `postgres` ones), logged the same way, and run on the Resource's backend
//! (crate::storage).
//!
//! Outbound calls use a separate binding and per-hop decisions.

use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

mod access;
mod accounting;
mod args;
mod calls;
mod database;
mod enqueue;
mod fetch;
mod request;
mod storage;
mod transaction;
mod vocabulary;
mod wire;
#[cfg(test)]
mod wire_samples;

#[cfg(test)]
use access::Kinds;
use access::On;
pub(crate) use accounting::Accounting;
pub use accounting::{OPERATIONS_AT_ONCE, OPERATIONS_SHARE, PERMIT_WAIT};
use accounting::{Operations, ResourceCalls};
use args::{Args, Resolved};
pub use calls::{Guard, Took};
pub use calls::{ProgramCalls, RequestCalls, WORD_BYTES, WORD_CALLS, WORD_PROGRAM};
pub use database::{RESULTS_HELD, RESULTS_SHARE};
pub(crate) use enqueue::JobSubmission;
pub(crate) use fetch::Calls as OutboundCalls;
pub use fetch::FetchDecision;
pub(crate) use request::Facts;
pub use request::InFlight;
use request::RequestEnd;
pub use transaction::{CAP, PER_REQUEST, Transactions};
pub use vocabulary::LimitWord;
use vocabulary::{FailureKind, HostCall, Reason};
pub use wire::{Failed, Refusal, Said, limit_answered};

use crate::log;
use crate::open::Open;
use crate::oplog::{Operation, OperationLog};
use crate::own_db::OwnDatabases;
use crate::registry::ApplicationName;
use crate::resources::Resources;

/// What an `operations-busy` record says: the one operation that was not run
/// (its Application and Resource), or the problem in words.
#[derive(serde::Serialize)]
#[serde(untagged)]
pub(crate) enum Busy<'a> {
    Problem {
        problem: &'a str,
    },
    Operation {
        application: &'a ApplicationName,
        resource: Option<&'a str>,
        own_database: bool,
    },
}

log::record_type! {
    /// Too many operations were under way, so one was not run.
    OperationsBusy<'a> = "operations-busy", Warn {
        #[serde(flatten)]
        what: Busy<'a>
    }
}

log::record_type! {
    /// An entry of the Operation log could not be written or completed.
    OperationLogFailed<'a> = "operation-log-failed", Error {
        application: &'a ApplicationName,
        resource: Option<&'a str>,
        own_database: bool,
        error: String
    }
}

/// A call with no request in flight.
pub const NO_REQUEST: &str = Reason::NoRequest.word();
/// An operation the host does not know.
pub const UNKNOWN_OPERATION: &str = Reason::UnknownOperation.word();
/// In place of the check of the Grant: memory does not know the Grants on
/// the Resource now (crate::resources).
pub const GRANTS_UNKNOWN: &str = Reason::GrantsUnknown.word();
/// The Operation log entry could not be written.
pub const LOG_UNAVAILABLE: &str = Reason::LogUnavailable.word();
/// A Platform administrator disabled the Application (blackbox/CONTRACT.md,
/// "What Platform administrators see and stop: Requests in flight"): the
/// host's, before every other check but `no-request`; not the
/// Authorization decision's.
pub const APPLICATION_DISABLED: &str = Reason::ApplicationDisabled.word();
/// The `host-call` record's reason for arguments that cannot be read. Not
/// a refusal Application code receives: it gets `{ error: { kind:
/// "malformed" } }`.
pub const MALFORMED: &str = FailureKind::Malformed.word();
/// The `host-call` record's reason for a call past one of the bounds on
/// a call's arguments (blackbox/CONTRACT.md, "A host call's arguments are
/// bounded"). Not a refusal Application code receives: it gets `{ error:
/// { kind: "limit", limit: ... } }`.
pub const LIMIT: &str = FailureKind::Limit.word();
/// The record's reason for a call that would pass the program's bound.
/// Application code receives `{ error: { kind: "unavailable" } }`.
pub const UNAVAILABLE: &str = FailureKind::Unavailable.word();

impl Refusal {
    pub fn no_request() -> Self {
        Self::bare(Reason::NoRequest, crate::boundary::NO_REQUEST_FIX.into())
    }

    pub fn unknown_operation(operation: &str) -> Self {
        Self::bare(
            Reason::UnknownOperation,
            format!("the platform has no operation {operation:?} on env.VM"),
        )
    }

    /// The Application was disabled by a Platform administrator.
    pub fn application_disabled() -> Self {
        Self::bare(
            Reason::ApplicationDisabled,
            "a Platform administrator has disabled this Application, so the platform runs none of its operations: nothing in the code is wrong; tell the Builder, who asks their IT".into(),
        )
    }

    /// The Grants on the Resource `name` are not known now: a write of
    /// them whose answer was lost is being found out.
    fn grants_unknown(name: &str) -> Self {
        Self::of_resource(
            Reason::GrantsUnknown,
            name,
            format!(
                "the platform is finding out the Grants on the Resource {name:?} after a change of them whose answer was lost, so the operation was not run: try again shortly"
            ),
        )
    }

    /// `resource` is `None` on the own database.
    fn log_unavailable(resource: Option<&str>) -> Self {
        Self::log_unavailable_of(
            resource,
            "the platform could not write the Operation log entry, so the operation was not run: try again shortly".into(),
        )
    }
}
/// Arguments that cannot be read: `{ error: { kind: "malformed", message } }`,
/// nothing logged or sent; the `host-call` record says `malformed`.
fn malformed(problem: &'static str) -> Decision {
    Decision::answered(Some(MALFORMED), Failed::malformed(problem).into())
}

/// A call that would pass the program's: `{ error: { kind: "unavailable" } }`,
/// answered at once, with no Operation log entry; the record says
/// `unavailable`.
fn call_unavailable() -> Decision {
    Decision::answered(Some(UNAVAILABLE), Failed::unavailable().into())
}

/// What Application code will receive: the value the engine's boundary takes
/// (this is the gateway's one exit for an answer, with [`Said::into_boundary`]).
pub type Answer = Pin<Box<dyn Future<Output = crate::boundary::Given> + Send>>;

/// What the gateway decided about one call.
pub struct Decision {
    /// The reason, when refused, for the `host-call` record.
    pub refused: Option<&'static str>,
    pub answer: Answer,
    /// Whether the answer needed no work: said by the kind of the decision,
    /// never by how far the work has got when somebody looks.
    pub ready: Ready,
    /// The operation as its Operation log entry names it, when the call's
    /// name does not say it (an `sql` call is a `query` or an `execute` by
    /// its statement): what a Logs entry's `limits` names.
    pub operation: Option<Operation>,
}

/// Whether a decision's answer needs work.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ready {
    /// Answered as the call was made, with no work done and no entry
    /// written (`malformed`, a bound, a refusal of a request that has
    /// ended): a body of the code's own the call named was never asked for.
    /// Also a refusal known before anything could be taken whose entry is
    /// written all the same ([`Decision::handing_back`]).
    AtOnce,
    /// The answer takes work (an operation run, a refusal logged): a body
    /// the call named is the call's, taken or not.
    Later,
}

/// What taking a call's place at its size came to.
pub enum Admit {
    /// The place, held until the guard drops.
    Taken(Guard),
    /// The place was not to be had: the call is answered as this says.
    Refused(Decision),
}

impl Decision {
    /// Answered now.
    fn answered(refused: Option<&'static str>, said: Said) -> Self {
        Self {
            refused,
            answer: Box::pin(std::future::ready(said.into_boundary())),
            ready: Ready::AtOnce,
            operation: None,
        }
    }

    /// The same decision, of `operation` as the Operation log names it.
    fn of_operation(self, operation: Operation) -> Self {
        Self {
            operation: Some(operation),
            ..self
        }
    }

    /// Answered when `answer` is.
    ///
    /// When the code's call is settled is not decided here: the program
    /// polls this answer in its own task (`engine_processes::handle_invoke`)
    /// and sends it across the boundary; the engine process settles the
    /// call, after the code's turn every time (`SettledLater` in
    /// `crates/engine/src/host.rs`). What the call did with a body of the
    /// code's own is said with the answer ([`Ready`], `boundary::BodyFate`),
    /// never inferred from when it came.
    fn pending(
        refused: Option<&'static str>,
        answer: impl Future<Output = Said> + Send + 'static,
    ) -> Self {
        Self {
            refused,
            answer: Box::pin(async move { answer.await.into_boundary() }),
            ready: Ready::Later,
            operation: None,
        }
    }

    /// The same answer, a body of the code's own the call named handed back
    /// though the answer takes work: `not-https` at the call is known before
    /// anything could be taken, and its stream is cancelled and not locked,
    /// its entry written or not (blackbox/CONTRACT.md, "A stream given to a
    /// call that is refused is the call's all the same").
    fn handing_back(self) -> Self {
        Self {
            ready: Ready::AtOnce,
            ..self
        }
    }

    fn allowed(said: Said) -> Self {
        Self::answered(None, said)
    }

    fn refused(refusal: &Refusal) -> Self {
        Self::answered(Some(refusal.reason), Said::refusal(refusal))
    }
}

/// Whether the request an operation was made in is still in flight: an
/// operation made after it ended is answered `no-request`, its entry written
/// with no request and no User. The engine says it with each call, so it is
/// the boundary's word; no `bool` is turned into it anywhere.
pub use crate::boundary::Activity;

/// Decides and runs the operations Application code asks for.
pub trait Gateway: Send + Sync {
    /// Takes a call's place in the Application's share and the program's
    /// bound on calls not yet answered, at the call's `size`, before its
    /// arguments are sent (blackbox/CONTRACT.md, "A host call's arguments
    /// are bounded"; ADR 0024, "Where a call's bounds are decided"). The
    /// place is given back when the [`Guard`] drops.
    fn admit(&self, in_flight: &Arc<InFlight>, size: u64) -> Admit;

    /// The place among the bodies a request has open that `operation` will
    /// hold, taken now, when the call's head has been admitted and before
    /// anything of it is sent: a put holds its place from the moment it is
    /// made ("Storage: Bounds"), and the operations of one request take
    /// their places in the order they were made, not in the order their
    /// arguments come. `None` when the operation opens no body, or no place
    /// is free now (the operation then waits for one, as it does).
    fn body_place(
        &self,
        _in_flight: &Arc<InFlight>,
        _operation: Command<'_>,
    ) -> Option<crate::storage::Guard> {
        None
    }

    /// One operation, for the request that `in_flight` is; `activity` says
    /// whether it is still in flight. Must decide without waiting. `held`
    /// is the call's place from [`Gateway::admit`], and `place` the body's
    /// from [`Gateway::body_place`].
    fn operate(
        &self,
        in_flight: &Arc<InFlight>,
        activity: Activity,
        operation: Command<'_>,
        args: Open,
        held: Guard,
        place: Option<crate::storage::Guard>,
    ) -> Decision;

    /// A `fetch` of Application code (blackbox/CONTRACT.md, "Outbound
    /// calls"), decided now and run in a task. A gateway with no outbound
    /// calls refuses it as an operation it does not know.
    fn fetch(&self, _in_flight: &Arc<InFlight>, activity: Activity, _args: &Open) -> FetchDecision {
        let refusal = match activity {
            Activity::InFlight => {
                Refusal::unknown_operation(crate::boundary::FetchCall::Fetch.word())
            }
            Activity::Ended => Refusal::no_request(),
        };
        FetchDecision {
            decision: Decision::refused(&refusal),
            host: None,
        }
    }
}

/// The gateway of a load on the Builder's machine (`vibe check`'s `load`
/// check: blackbox/CONTRACT.md, "A Version is made only of a bundle that
/// loads"): there is no request, so every call and every `fetch` is refused
/// `no-request`, as at the top level of any load, and nothing is reached.
pub struct NoRequestGateway;

impl Gateway for NoRequestGateway {
    fn admit(&self, _in_flight: &Arc<InFlight>, _size: u64) -> Admit {
        Admit::Refused(Decision::refused(&Refusal::no_request()))
    }

    fn operate(
        &self,
        _in_flight: &Arc<InFlight>,
        _activity: Activity,
        _operation: Command<'_>,
        _args: Open,
        _held: Guard,
        _place: Option<crate::storage::Guard>,
    ) -> Decision {
        Decision::refused(&Refusal::no_request())
    }

    fn fetch(
        &self,
        _in_flight: &Arc<InFlight>,
        _activity: Activity,
        _args: &Open,
    ) -> FetchDecision {
        FetchDecision {
            decision: Decision::refused(&Refusal::no_request()),
            host: None,
        }
    }
}

/// Stored in the call permit. Only unknown words still need the
/// original spelling from the head to explain their refusal.
#[derive(Clone, Copy)]
pub(crate) struct CommandKind {
    route: Route,
    operation: Option<Operation>,
}

#[derive(Clone, Copy)]
enum Route {
    Database(database::Command),
    Storage(storage::Op),
    Enqueue,
    Whoami,
    Unknown,
}

/// A command ready to reserve a body or dispatch on the Application binding.
#[derive(Clone, Copy)]
pub struct Command<'a> {
    route: Route,
    word: &'a str,
}

impl CommandKind {
    pub(crate) fn parse(word: &str) -> Self {
        use database::Command as Sql;
        use storage::Op;
        let call = HostCall::of(word);
        let route = match call {
            Some(HostCall::Query) => Route::Database(Sql::Query),
            Some(HostCall::Execute) => Route::Database(Sql::Execute),
            Some(HostCall::Sql) => Route::Database(Sql::Infer),
            Some(HostCall::History) => Route::Database(Sql::History),
            Some(HostCall::TxBegin) => Route::Database(Sql::Begin),
            Some(HostCall::TxCommit) => Route::Database(Sql::Commit),
            Some(HostCall::TxRollback) => Route::Database(Sql::Rollback),
            Some(HostCall::StorageHead) => Route::Storage(Op::Head),
            Some(HostCall::StorageGet) => Route::Storage(Op::Get),
            Some(HostCall::StoragePut) => Route::Storage(Op::Put),
            Some(HostCall::StorageDelete) => Route::Storage(Op::Delete),
            Some(HostCall::StorageList) => Route::Storage(Op::List),
            Some(HostCall::Whoami) => Route::Whoami,
            Some(HostCall::Enqueue) => Route::Enqueue,
            None => Route::Unknown,
        };
        Self {
            route,
            operation: call.and_then(Operation::of_call),
        }
    }

    pub(crate) fn command(self, word: &str) -> Command<'_> {
        Command {
            route: self.route,
            word,
        }
    }

    pub(crate) fn operation(self) -> Option<Operation> {
        self.operation
    }

    pub(crate) fn takes_body(self) -> bool {
        matches!(self.route, Route::Storage(storage::Op::Put))
    }
}

pub struct PlatformGateway {
    held: Arc<ProgramCalls>,
    operations: Arc<Operations>,
    database: database::Database,
    storage: storage::Files,
    outbound: fetch::Fetch,
    jobs: JobSubmission,
}

impl PlatformGateway {
    pub(crate) fn new(
        resources: Arc<Resources>,
        storage: Arc<crate::storage::Storage>,
        own: Arc<OwnDatabases>,
        log: Arc<OperationLog>,
        outbound: OutboundCalls,
        jobs: JobSubmission,
        accounting: Accounting,
    ) -> Self {
        let Accounting {
            operations,
            held,
            results,
        } = accounting;
        let shared = ResourceCalls {
            resources,
            log: Arc::clone(&log),
            operations: Arc::clone(&operations),
        };
        Self {
            held,
            database: database::Database {
                shared: shared.clone(),
                own,
                results,
            },
            storage: storage::Files { shared, storage },
            outbound: fetch::Fetch {
                calls: Arc::new(outbound),
                log,
                operations: Arc::clone(&operations),
            },
            operations,
            jobs,
        }
    }

    pub async fn drain(&self, limit: Duration) -> bool {
        self.operations.drain(limit).await
    }
}

impl Gateway for PlatformGateway {
    fn admit(&self, in_flight: &Arc<InFlight>, size: u64) -> Admit {
        // The engine decided this request's limits before it copied or
        // parsed the arguments (vendor/VENDORED.md, patch 17). Here the
        // Gateway decides the Application's share and the program's held
        // bytes, before the arguments are sent.
        match in_flight
            .calls
            .take(&self.held, in_flight.facts.application(), size)
        {
            // The guard travels with the call's arguments: into the work
            // that runs the operation, and so into the future that waits
            // for a permit and the task that runs it, which outlives a
            // request that ended. A call answered at once drops it.
            Took::Taken(guard) => Admit::Taken(guard),
            // The Application's share is answered as the program's bound
            // is; the share wrote its own `share-full` record when it
            // refused.
            Took::Share | Took::Program => Admit::Refused(call_unavailable()),
        }
    }

    fn body_place(
        &self,
        in_flight: &Arc<InFlight>,
        command: Command<'_>,
    ) -> Option<crate::storage::Guard> {
        match command.route {
            Route::Storage(op) if op.opens_a_body() => self.storage.body_place(in_flight),
            _ => None,
        }
    }

    fn operate(
        &self,
        in_flight: &Arc<InFlight>,
        activity: Activity,
        command: Command<'_>,
        args: Open,
        held: Guard,
        place: Option<crate::storage::Guard>,
    ) -> Decision {
        let args = Args::of(args);
        match command.route {
            Route::Database(op) => self.database.operate(op, in_flight, activity, &args, held),
            Route::Storage(op) => self
                .storage
                .operate(op, in_flight, activity, args, held, place),
            _ if activity.has_ended() => Decision::refused(&Refusal::no_request()),
            Route::Enqueue => self.jobs.enqueue(&self.operations, in_flight, args, held),
            _ if in_flight.stop.is_stopped() => Decision::refused(&Refusal::application_disabled()),
            Route::Whoami => Decision::allowed(Said::ok(&wire::Whoami {
                user: wire::Who {
                    id: in_flight.facts.user().id.as_str(),
                    groups: &in_flight.facts.user().groups,
                },
                application: in_flight.facts.application(),
                version: in_flight.facts.version(),
                request: &in_flight.facts.request,
            })),
            Route::Unknown => Decision::refused(&Refusal::unknown_operation(command.word)),
        }
    }

    fn fetch(&self, in_flight: &Arc<InFlight>, activity: Activity, args: &Open) -> FetchDecision {
        self.outbound.fetch_call(in_flight, activity, args)
    }
}

#[cfg(test)]
mod tests {
    //! A decision's answer as the program polls it: one known at once is
    //! ready at its first poll, and the work of one that waits starts there.
    //! When the code's call is settled is the engine process's (`SettledLater`
    //! in `crates/engine/src/host.rs`, with its own tests).
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Waker};

    use super::{Decision, Refusal, Said};

    fn refusal() -> Said {
        Said::refusal(&Refusal::no_request())
    }

    #[test]
    fn an_answer_known_at_once_is_ready_at_the_first_poll() {
        let mut context = Context::from_waker(Waker::noop());
        let mut answer = Decision::answered(Some("no-request"), refusal()).answer;
        assert!(answer.as_mut().poll(&mut context).is_ready());
    }

    #[test]
    fn the_work_of_an_answer_that_waits_starts_at_the_first_poll() {
        // What a call the code does not await needs: its admission, its task
        // and what ends it begun inside the call, though its answer is given
        // later (`storage_stream_ends.rs`, a get waiting for a place).
        let mut context = Context::from_waker(Waker::noop());
        let started = Arc::new(AtomicUsize::new(0));
        let (finish, finished) = tokio::sync::oneshot::channel::<()>();
        let counted = Arc::clone(&started);
        let mut answer = Decision::pending(None, async move {
            counted.fetch_add(1, Ordering::SeqCst);
            drop(finished.await);
            refusal()
        })
        .answer;
        assert_eq!(started.load(Ordering::SeqCst), 0);
        assert!(answer.as_mut().poll(&mut context).is_pending());
        assert_eq!(
            started.load(Ordering::SeqCst),
            1,
            "started at the first poll"
        );
        assert!(answer.as_mut().poll(&mut context).is_pending());
        assert!(finish.send(()).is_ok());
        assert!(answer.as_mut().poll(&mut context).is_ready());
        assert_eq!(started.load(Ordering::SeqCst), 1);
    }
}

#[cfg(test)]
mod ready_tests {
    use super::{Decision, Failed, Ready, Refusal, Said, malformed};

    /// The kind of a decision says whether its answer needed work, whatever
    /// the work has got to when somebody looks: a call found `malformed`, or
    /// refused with no entry (its request ended), is answered with none; an
    /// operation, or a refusal logged by an operation's task, takes work.
    #[test]
    fn whether_a_decision_needs_work_is_its_kind() {
        assert_eq!(malformed("`key` must be a string").ready, Ready::AtOnce);
        assert_eq!(
            Decision::refused(&Refusal::no_request()).ready,
            Ready::AtOnce
        );
        let pending = Decision::pending(Some("not-declared"), async {
            Said::from(Failed::unavailable())
        });
        assert_eq!(pending.ready, Ready::Later);
        let ready_at_once =
            Decision::pending(None, std::future::ready(Said::from(Failed::unavailable())));
        assert_eq!(
            ready_at_once.ready,
            Ready::Later,
            "a decision that took work stays one, even when its answer is already there"
        );
        let not_https = Decision::pending(Some("not-https"), async {
            Said::from(Failed::unavailable())
        })
        .handing_back();
        assert_eq!(
            not_https.ready,
            Ready::AtOnce,
            "`not-https` at the call hands its body back, its entry written all the same"
        );
    }
}
