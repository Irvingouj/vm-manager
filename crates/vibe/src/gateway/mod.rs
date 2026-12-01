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
//! on a Storage Resource as the User, decided by the same Authorization
//! decision after matching kinds (a Storage operation only against names
//! declared and registered `storage`, a database operation only against
//! `postgres` ones), logged the same way, and run on the Resource's backend
//! (crate::storage).
//!
//! Later tickets add outbound calls here.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;

use authz::{AccessLevel, Question};
use tokio::runtime::Handle;
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::task::JoinSet;

mod args;
mod calls;
mod fetch;
mod storage;
mod transaction;
mod vocabulary;
mod wire;
#[cfg(test)]
mod wire_samples;

pub(crate) use calls::{Guard, Took};
pub use calls::{ProgramCalls, RequestCalls, WORD_BYTES, WORD_CALLS, WORD_PROGRAM};
pub use fetch::FetchDecision;
pub use transaction::{CAP, PER_REQUEST, Transactions};
pub use wire::{Failed, Refusal, Said};

use args::{Args, Begin, Call, HistoryAsked, Target, read_end, read_history};
pub use vocabulary::LimitWord;
use vocabulary::{FailureKind, HostCall, Reason};

use crate::check;
use crate::executor::{
    Affected, Failure, Finish, Held, Label, LabelActor, Level, Outcome, Param, Pool, Values,
};
use crate::log;
use crate::open::Open;
use crate::oplog::{self, Ending, Entry, Operation, OperationLog};
use crate::own_db::{HistoryRead, OwnDatabases};
use crate::platform_db::Verbatim;
use crate::registry::ApplicationName;
use crate::resources::ResourceKind;
use crate::resources::{Resource, Resources, read_back_deadline};
use crate::runner::InFlight;
use crate::statement;
use crate::version_number::VersionNumber;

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

    /// The refusal of the Authorization decision's `reason`, for an
    /// operation needing `needed` on the Resource `name` by `user`. On the
    /// own database only `no-request` refuses, and it names no Resource.
    fn of(
        reason: authz::Reason,
        needed: AccessLevel,
        name: &str,
        user: &crate::user::UserId,
        resource: Option<&Resource>,
        kinds: Kinds,
    ) -> Self {
        match reason {
            authz::Reason::NotDeclared if kinds.told(kinds.declared) => {
                let fix = match (kinds.asked, kinds.declared) {
                    (ResourceKind::Storage, Some(_)) => format!(
                        "the serving Version declares {name:?} with kind \"postgres\", a database, and this is an operation on Storage: declare it with kind \"storage\" (access {:?} or higher), or use it as a database with db(...)",
                        needed.word()
                    ),
                    (ResourceKind::Storage, None) => format!(
                        "the serving Version does not declare the Storage Resource {name:?}: add it to declared_access.resources with kind \"storage\" (access {:?} or higher) and send a new Version",
                        needed.word()
                    ),
                    (ResourceKind::Postgres, _) => format!(
                        "the serving Version declares {name:?} with kind \"storage\", a place of files, and this is an operation on a database: use its files with storage(...), or declare a database with kind \"postgres\""
                    ),
                };
                Self::not_declared_kinds(name, kinds.asked, kinds.declared, fix)
            }
            authz::Reason::NotRegistered if kinds.told(kinds.registered) => {
                let fix = match (kinds.asked, kinds.registered) {
                    (ResourceKind::Storage, Some(_)) => format!(
                        "the Resource {name:?} is registered as a database, not as Storage: declare it with kind \"postgres\" and use it as a database, or ask a Platform administrator for the Storage Resource you need"
                    ),
                    (ResourceKind::Storage, None) => format!(
                        "no Storage Resource named {name:?} is registered: check the name, or ask a Platform administrator to register it"
                    ),
                    (ResourceKind::Postgres, _) => format!(
                        "the Resource {name:?} is registered as Storage (a place of files), not as a database: declare it with kind \"storage\" and use its files with storage(...)"
                    ),
                };
                Self::not_registered_kinds(name, kinds.asked, kinds.registered, fix)
            }
            authz::Reason::NoRequest => Self::no_request(),
            authz::Reason::NotOwnDatabase => Self::of_resource(
                Reason::NotOwnDatabase,
                name,
                format!(
                    "acting as the Application is only for its own database, not the Resource {name:?}: act as the User"
                ),
            ),
            authz::Reason::NotDeclared => Self::of_resource(
                Reason::NotDeclared,
                name,
                format!(
                    "the serving Version does not declare the Resource {name:?}: add it to declared_access.resources (kind \"postgres\", access {:?} or higher) and send a new Version",
                    needed.word()
                ),
            ),
            authz::Reason::NotRegistered => Self::of_resource(
                Reason::NotRegistered,
                name,
                format!(
                    "no Resource named {name:?} is registered: check the name, or ask a Platform administrator to register it"
                ),
            ),
            authz::Reason::DeclaredLower { declared, needed } => Self::declared_lower(
                name,
                declared,
                needed,
                format!(
                    "the serving Version declares {name:?} at {:?} and this operation needs {:?}: declare it at {:?} and send a new Version",
                    declared.word(),
                    needed.word(),
                    needed.word()
                ),
            ),
            authz::Reason::NoGrant { held, needed } => {
                let contact = resource.map(|r| r.contact());
                let contact = contact.as_deref().unwrap_or("");
                let holds = held.map_or_else(
                    || "no Grant".to_owned(),
                    |level| format!("only {:?}", level.word()),
                );
                Self::no_grant(
                    &wire::Asked {
                        resource: name,
                        user,
                        contact,
                    },
                    needed,
                    held,
                    format!(
                        "the User {:?} holds {holds} on {name:?} through their Groups and this operation needs {:?}: ask {contact} for access",
                        user.as_str(),
                        needed.word()
                    ),
                )
            }
        }
    }
}

/// The kinds an operation was decided with: the kind it works on, and the
/// other kind the name is declared or registered as, if it is.
#[derive(Clone, Copy, Debug)]
struct Kinds {
    asked: ResourceKind,
    declared: Option<ResourceKind>,
    registered: Option<ResourceKind>,
}

impl Kinds {
    /// Whether a `not-declared` (with `other` the kind it is declared as)
    /// or a `not-registered` (`other` the kind registered) says the kinds:
    /// always for Storage; for a database only when the name is Storage's
    /// there, so that nothing else of a database's refusals changes.
    fn told(self, other: Option<ResourceKind>) -> bool {
        self.asked == ResourceKind::Storage || other.is_some()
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

/// An id that is not an open transaction of the request in flight: the same
/// answer whatever the reason, and no Operation log entry. The `host-call`
/// record says `no-transaction`.
fn no_transaction() -> Decision {
    Decision::answered(
        Some(FailureKind::NoTransaction.word()),
        Failed::no_transaction().into(),
    )
}

/// Hands a command to a transaction's task, at once, so that commands run
/// in the order they were made; answers what the task answers. A task that
/// has ended (or ends before it gets to the command) is `no-transaction`. A
/// transaction whose queue is full ([`transaction::QUEUE`] commands waiting)
/// answers `unavailable`.
fn hand_over(
    commands: &mpsc::Sender<transaction::Command>,
    command: impl FnOnce(oneshot::Sender<Said>) -> transaction::Command,
) -> Decision {
    let (reply, answer) = oneshot::channel();
    match commands.try_send(command(reply)) {
        Ok(()) => {}
        Err(mpsc::error::TrySendError::Closed(_)) => return no_transaction(),
        Err(mpsc::error::TrySendError::Full(_)) => {
            log::report(&OperationsBusy {
                what: Busy::Problem {
                    problem: "too many operations waiting in one transaction",
                },
            });
            return Decision::answered(None, Failed::unavailable().into());
        }
    }
    let answer = async move {
        match tokio::time::timeout(ANSWER_WAIT, answer).await {
            Ok(Ok(answer)) => answer,
            // The task ended without getting to it.
            Ok(Err(_)) => Failed::no_transaction().into(),
            Err(_) => Failed::unavailable().into(),
        }
    };
    Decision::pending(None, answer)
}

/// What Application code will receive: the value the engine's boundary takes
/// (this is the gateway's one exit for an answer, with [`Said::into_boundary`]).
pub type Answer = Pin<Box<dyn Future<Output = Open> + Send>>;

/// What the gateway decided about one call.
pub struct Decision {
    /// The reason, when refused, for the `host-call` record.
    pub refused: Option<&'static str>,
    pub answer: Answer,
}

impl Decision {
    /// Answered now.
    fn answered(refused: Option<&'static str>, said: Said) -> Self {
        Self {
            refused,
            answer: Box::pin(std::future::ready(said.into_boundary())),
        }
    }

    /// Answered when `answer` is, and never inside the code's call.
    ///
    /// The runtime polls a call's answer once while the code's call is still
    /// running, and settles the call there when the answer is ready
    /// (`setup_invoke` in the vendored runtime's `bindings/fetch.rs`);
    /// otherwise it settles it after the code's turn. An answer that waits
    /// on a task (an Operation log entry written, a transaction's turn) was
    /// ready at that poll or not as the task's thread happened to run, and
    /// what the code saw in its own turn depended on it: a stream of its own
    /// given to a refused `fetch` or put was drained by the glue's pump and
    /// stayed locked, or was cancelled first and came back unlocked
    /// (`outbound_streams.rs`, "What a refused call does to the body it was
    /// given", failed under load). So such an answer is never settled at its
    /// first poll ([`SettledLater`]), and it is settled after the code's turn
    /// every time; its work still starts at that first poll, inside the
    /// call, as it always did. An answer known at once is
    /// [`Decision::answered`].
    fn pending(
        refused: Option<&'static str>,
        answer: impl Future<Output = Said> + Send + 'static,
    ) -> Self {
        Self {
            refused,
            answer: Box::pin(SettledLater::First(Box::pin(async move {
                answer.await.into_boundary()
            }))),
        }
    }

    fn allowed(said: Said) -> Self {
        Self::answered(None, said)
    }

    fn refused(refusal: &Refusal) -> Self {
        Self::answered(Some(refusal.reason), Said::refusal(refusal))
    }
}

/// An answer whose first poll drives its work and never settles it.
///
/// The first poll runs the work as far as it goes at once (admission, the
/// task spawned, what ends it registered): a call the code does not await,
/// whose request ends before the runtime polls it again, has started all the
/// same and writes its own entry. What that poll finds ready is held, and
/// the answer wakes itself, so it is given at the next poll, after the
/// code's turn.
enum SettledLater {
    /// Not polled yet.
    First(Answer),
    /// Polled, not ready yet.
    Running(Answer),
    /// Ready at the first poll, given at the next (`None` once given).
    Held(Option<Open>),
}

impl Future for SettledLater {
    type Output = Open;

    fn poll(
        mut self: Pin<&mut Self>,
        context: &mut std::task::Context<'_>,
    ) -> std::task::Poll<Open> {
        use std::task::Poll;
        let this = &mut *self;
        match this {
            Self::First(_) => {
                let Self::First(mut work) = std::mem::replace(this, Self::Held(None)) else {
                    return Poll::Pending;
                };
                match work.as_mut().poll(context) {
                    Poll::Ready(open) => {
                        *this = Self::Held(Some(open));
                        context.waker().wake_by_ref();
                    }
                    Poll::Pending => *this = Self::Running(work),
                }
                Poll::Pending
            }
            Self::Running(work) => work.as_mut().poll(context),
            Self::Held(open) => open.take().map_or(Poll::Pending, Poll::Ready),
        }
    }
}

/// Whether the request an operation was made in is still in flight: an
/// operation made after it ended is answered `no-request`, its entry written
/// with no request and no User. The engine says it with each call, so it is
/// the boundary's word; no `bool` is turned into it anywhere.
pub use crate::boundary::Activity;

/// Decides and runs the operations Application code asks for.
pub trait Gateway: Send + Sync {
    /// One operation, for the request that `in_flight` is; `activity` says
    /// whether it is still in flight, and `size` is the call's
    /// arguments' bytes as the native measured them
    /// (vendor/VENDORED.md, patch 17) — 0 for arguments not given. Must
    /// decide without waiting, and first against the request's and the
    /// program's bounds on calls not yet answered
    /// (blackbox/CONTRACT.md, "A host call's arguments are bounded").
    fn operate(
        &self,
        in_flight: &Arc<InFlight>,
        activity: Activity,
        operation: &str,
        args: Open,
        size: u64,
    ) -> Decision;

    /// The program's count of host calls not yet answered, when this
    /// gateway keeps one: asked once per request by the engine, to be
    /// asked before a call's arguments are copied or parsed
    /// (vendor/VENDORED.md, patch 17). `None` when the gateway holds
    /// nothing, and then no call is refused before it is read.
    fn held_calls(&self) -> Option<Arc<ProgramCalls>> {
        None
    }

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

/// Operations under way at once; past it an operation waits to start.
pub const OPERATIONS_AT_ONCE: usize = 256;

/// How long an operation waits to start when [`OPERATIONS_AT_ONCE`] are
/// under way; then it is answered `{ error: { kind: "unavailable" } }`.
pub const PERMIT_WAIT: Duration = Duration::from_secs(5);

/// The longest a `history` read may take, the shipment before it included
/// (blackbox/CONTRACT.md, "Reading: the operation `history`: Limits").
const HISTORY_TIME: Duration = Duration::from_secs(10);

/// The backstop on waiting for an operation's answer. Every step of the
/// task has its own limit (the log's writes, the pool's checkout and
/// connect, the statement and its grace period), which together stay
/// below this.
const ANSWER_WAIT: Duration = Duration::from_secs(60);

/// The tasks running operations, on the program's runtime.
struct Operations {
    runtime: Handle,
    /// Owned here, reaped as new ones start; at most
    /// [`OPERATIONS_AT_ONCE`] running, each holding a permit.
    tasks: Mutex<JoinSet<()>>,
    permits: Arc<Semaphore>,
}

impl Operations {
    fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        let mut tasks = self.tasks.lock();
        while tasks.try_join_next().is_some() {}
        tasks.spawn_on(task, &self.runtime);
    }
}

/// The platform's operations.
pub struct PlatformGateway {
    resources: Arc<Resources>,
    /// The file threads, the budget of bodies and the cursors' key.
    storage: Arc<crate::storage::Storage>,
    own: Arc<OwnDatabases>,
    log: Arc<OperationLog>,
    /// What outbound calls are decided with: the list of hosts, from
    /// memory, the ranges the operator opened, and the program's places.
    calls: Arc<fetch::Calls>,
    operations: Arc<Operations>,
    /// The bytes of the host calls not yet answered of all requests
    /// (blackbox/CONTRACT.md, "A host call's arguments are bounded"): the
    /// program's 256 MiB and each Application's share.
    held: Arc<ProgramCalls>,
}

impl PlatformGateway {
    /// `runtime` is where operations run: the program's own, where the
    /// platform database's and the shared databases' connections live.
    /// `mentions` is the program's one-a-minute `share-full` memory, shared
    /// with the file threads and the storage bodies.
    #[expect(
        clippy::too_many_arguments,
        reason = "the parts of one gateway, each named: what it works on and what outbound calls are decided with"
    )]
    pub fn new(
        resources: Arc<Resources>,
        storage: Arc<crate::storage::Storage>,
        own: Arc<OwnDatabases>,
        log: Arc<OperationLog>,
        outbound: Arc<crate::outbound::Outbound>,
        outbound_private: crate::outbound::PrivateRanges,
        itself: crate::outbound::Itself,
        mentions: Arc<crate::shares::Mentions>,
        runtime: Handle,
    ) -> Self {
        Self {
            resources,
            storage,
            own,
            log,
            calls: Arc::new(fetch::Calls::new(
                outbound,
                outbound_private,
                itself,
                Arc::clone(&mentions),
            )),
            operations: Arc::new(Operations {
                runtime,
                tasks: Mutex::new(JoinSet::new()),
                permits: Arc::new(Semaphore::new(OPERATIONS_AT_ONCE)),
            }),
            held: Arc::new(ProgramCalls::new(mentions)),
        }
    }

    fn on_database(
        &self,
        // `None` for an `sql` call: the statement says what it is.
        kind: Option<Kind>,
        in_flight: &Arc<InFlight>,
        activity: Activity,
        args: &Args,
        held: Option<Guard>,
    ) -> Decision {
        let call = match Call::read(args) {
            Ok(call) => call,
            // With no request in flight nothing is answered but that.
            Err(_) if activity.has_ended() => return Decision::refused(&Refusal::no_request()),
            Err(problem) => return malformed(problem.words()),
        };
        // Parsed once, here, on the thread that runs the engine's call: the
        // kind of an `sql` call, the Operation log's text and the statement
        // check all read this one parse (ADR 0031, "A statement is parsed
        // once").
        let parsed = statement::Parsed::of(call.sql);
        let kind = kind.unwrap_or_else(|| {
            if parsed.reads(call.sql) {
                Kind::Query
            } else {
                Kind::Execute
            }
        });
        let target = match call.target {
            Target::Tx(_) => {
                return self.in_transaction(kind, in_flight, activity, call, parsed, held);
            }
            target => target,
        };
        let actor = call.actor;
        let (on, refusal) = self.decide(kind.needed(), actor, target, in_flight, activity);
        let work = self.work(
            kind, in_flight, activity, actor, on, call, parsed, refusal, held,
        );
        if activity.has_ended() {
            // Refused (`no-request` comes first). Answered at once: the
            // runtime may not settle a call made while no event runs, as
            // at the script's top level. Its entry is written meanwhile.
            return self.refused_unawaited(work);
        }
        let refused = work.refusal.as_ref().map(|r| r.reason);
        self.dispatch(work, refused, Work::run)
    }

    /// `query` or `execute` with `tx`: in the transaction `id` of the
    /// request in flight, as its target and actor, decided again. An id
    /// that is not one of its open transactions answers `no-transaction`,
    /// with no Operation log entry. An allowed statement is handed to the
    /// transaction's task at once, so statements run in the order they were
    /// made.
    fn in_transaction(
        &self,
        kind: Kind,
        in_flight: &Arc<InFlight>,
        activity: Activity,
        call: Call<'_>,
        parsed: statement::Parsed,
        held: Option<Guard>,
    ) -> Decision {
        // `call` names the transaction (`on_database` sends only such here).
        let Target::Tx(id) = call.target else {
            return malformed(args::Problem::Target.words());
        };
        // A transaction belongs to the request in flight; with none, there
        // is nothing to look it up in.
        if activity.has_ended() {
            return Decision::refused(&Refusal::no_request());
        }
        let Some(found) = in_flight.transactions.find(id) else {
            // Its transactions were ended by the disable.
            if in_flight.stop.is_stopped() {
                return Decision::refused(&Refusal::application_disabled());
            }
            return no_transaction();
        };
        let target = match &found.resource {
            None => Target::Own,
            Some(name) => Target::Resource(name),
        };
        // In a `write` transaction a `query` runs as the write login in a
        // read-write transaction, where it could write: it needs `write`.
        let needed = kind.needed().max(found.access);
        let (on, refusal) = self.decide(needed, found.actor, target, in_flight, activity);
        let work = Work {
            transaction: Some(Arc::clone(&found.id)),
            ..self.work(
                kind,
                in_flight,
                activity,
                found.actor,
                on,
                call,
                parsed,
                refusal,
                held,
            )
        };
        if let Some(refusal) = &work.refusal {
            let refused = Some(refusal.reason);
            return self.dispatch(work, refused, Work::run);
        }
        hand_over(&found.commands, |reply| transaction::Command::Statement {
            work: Box::new(work),
            reply,
        })
    }

    /// `tx.begin`: decided like an operation needing its `access` on its
    /// target; then, within the request's bound on open transactions, a
    /// task of its own takes a connection and begins it.
    fn begin(
        &self,
        in_flight: &Arc<InFlight>,
        activity: Activity,
        args: &Args,
        held: Option<Guard>,
    ) -> Decision {
        let begin = match Begin::read(args) {
            Ok(begin) => begin,
            Err(_) if activity.has_ended() => return Decision::refused(&Refusal::no_request()),
            Err(problem) => return malformed(problem.words()),
        };
        let (on, refusal) =
            self.decide(begin.access, begin.actor, begin.target, in_flight, activity);
        let work = Work {
            kind: Kind::Begin(begin.access),
            in_flight: Arc::clone(in_flight),
            activity,
            actor: begin.actor,
            target: on,
            sql: String::new(),
            params: Vec::new(),
            values: Values::Typed,
            statement: "begin".to_owned(),
            parsed: statement::Parsed::none(),
            refusal,
            transaction: None,
            history: None,
            _held: held,
            log: Arc::clone(&self.log),
            own: Arc::clone(&self.own),
        };
        if activity.has_ended() {
            return self.refused_unawaited(work);
        }
        if let Some(refusal) = &work.refusal {
            let refused = Some(refusal.reason);
            return self.dispatch(work, refused, Work::run);
        }
        let reserved =
            in_flight
                .transactions
                .reserve(work.target.name(), begin.actor, begin.access);
        let made = match reserved {
            transaction::Reserved::Made(made) => made,
            // The request ended meanwhile.
            transaction::Reserved::Ended => return Decision::refused(&Refusal::no_request()),
            transaction::Reserved::Full => {
                return self.dispatch(work, None, |work: Work| async move {
                    work.failed_unsent(Failed::limit(LimitWord::Transactions))
                        .await
                });
            }
            transaction::Reserved::NoRandomness => {
                return self.dispatch(work, None, |work: Work| async move {
                    work.failed_unsent(Failed::unavailable()).await
                });
            }
        };
        let level = match begin.access {
            AccessLevel::Write => Level::Write,
            AccessLevel::Read | AccessLevel::Structure => Level::Read,
        };
        let opened = transaction::Opened {
            id: made.id,
            in_flight: work.in_flight,
            actor: begin.actor,
            target: work.target,
            level,
            isolation: begin.isolation,
            log: work.log,
            own: work.own,
        };
        let (began, answer) = oneshot::channel();
        self.operations
            .spawn(transaction::run(opened, made.commands, made.alive, began));
        let answer = async move {
            match tokio::time::timeout(ANSWER_WAIT, answer).await {
                Ok(Ok(answer)) => answer,
                Ok(Err(_)) | Err(_) => Failed::unavailable().into(),
            }
        };
        Decision::pending(None, answer)
    }

    /// `tx.commit` ([`Finish::Commit`]) or `tx.rollback`: handed to the transaction's
    /// task, after the statements made before it. The call's guard does
    /// not travel: only the transaction's id does, so the host has let
    /// go of the call's arguments when this returns, and the call stops
    /// counting then, as the contract has it.
    fn end(
        &self,
        in_flight: &Arc<InFlight>,
        activity: Activity,
        args: &Args,
        // Dropped when this returns, unread: the call stops counting then.
        _held: Option<Guard>,
        finish: Finish,
    ) -> Decision {
        let id = match read_end(args) {
            Ok(id) => id,
            Err(_) if activity.has_ended() => return Decision::refused(&Refusal::no_request()),
            Err(problem) => return malformed(problem.words()),
        };
        if activity.has_ended() {
            return Decision::refused(&Refusal::no_request());
        }
        if in_flight.stop.is_stopped() {
            return Decision::refused(&Refusal::application_disabled());
        }
        let Some(found) = in_flight.transactions.find(id) else {
            return no_transaction();
        };
        hand_over(&found.commands, |reply| transaction::Command::End {
            finish,
            reply,
        })
    }

    /// `history` (blackbox/CONTRACT.md, "Reading: the operation `history`"):
    /// decided as a `query` on the own database is; then, in a task of its
    /// own, logged, and the history read ([`OwnDatabases::read_history`]).
    fn history(
        &self,
        in_flight: &Arc<InFlight>,
        activity: Activity,
        args: &Args,
        held: Option<Guard>,
    ) -> Decision {
        let HistoryAsked { actor, read } = match read_history(args) {
            Ok(read) => read,
            Err(_) if activity.has_ended() => return Decision::refused(&Refusal::no_request()),
            Err(problem) => return malformed(problem.words()),
        };
        let (on, refusal) = self.decide(AccessLevel::Read, actor, Target::Own, in_flight, activity);
        let statement = format!("history \"{}\".\"{}\"", read.schema, read.table);
        let work = Work {
            kind: Kind::History,
            in_flight: Arc::clone(in_flight),
            activity,
            actor,
            target: on,
            sql: String::new(),
            params: Vec::new(),
            values: read.values,
            statement,
            parsed: statement::Parsed::none(),
            refusal,
            transaction: None,
            history: Some(Box::new(read)),
            _held: held,
            log: Arc::clone(&self.log),
            own: Arc::clone(&self.own),
        };
        if activity.has_ended() {
            return self.refused_unawaited(work);
        }
        let refused = work.refusal.as_ref().map(|r| r.reason);
        self.dispatch(work, refused, Work::run)
    }

    /// The Authorization decision for an operation needing `needed` on
    /// `target`, acting as `actor`, for the request in flight: what it is
    /// on, and the refusal if refused.
    fn decide(
        &self,
        needed: AccessLevel,
        actor: authz::Actor,
        target: Target<'_>,
        in_flight: &InFlight,
        activity: Activity,
    ) -> (On, Option<Refusal>) {
        self.decide_kind(
            needed,
            actor,
            target,
            ResourceKind::Postgres,
            in_flight,
            activity,
        )
    }

    /// [`PlatformGateway::decide`] for an operation on Resources of `kind`.
    fn decide_kind(
        &self,
        needed: AccessLevel,
        actor: authz::Actor,
        target: Target<'_>,
        kind: ResourceKind,
        in_flight: &InFlight,
        activity: Activity,
    ) -> (On, Option<Refusal>) {
        let (on, refusal) = self.decide_access(needed, actor, target, kind, in_flight, activity);
        // Disabled: refused before every other check but `no-request`.
        if activity.is_in_flight() && in_flight.stop.is_stopped() {
            return (on, Some(Refusal::application_disabled()));
        }
        (on, refusal)
    }

    /// The Authorization decision of [`PlatformGateway::decide`].
    fn decide_access(
        &self,
        needed: AccessLevel,
        actor: authz::Actor,
        target: Target<'_>,
        kind: ResourceKind,
        in_flight: &InFlight,
        activity: Activity,
    ) -> (On, Option<Refusal>) {
        let groups = in_flight.user.group_names();
        match target {
            Target::Own | Target::Tx(_) => {
                let decision = authz::decide(&Question {
                    request_in_flight: activity.is_in_flight(),
                    actor,
                    own_database: true,
                    groups: &groups,
                    declared: None,
                    registered: false,
                    grants: &[],
                    needed,
                });
                let refusal = match decision {
                    authz::Decision::Allow => None,
                    // Only `no-request` refuses on the own database.
                    authz::Decision::Refuse(_) => Some(Refusal::no_request()),
                };
                (On::Own, refusal)
            }
            Target::Resource(name) => {
                // Only Resources of the operation's kind are its: a name
                // declared or registered as the other kind is as if not
                // declared or not registered, and the refusal says so.
                let found = self.resources.get(name);
                let declaration = in_flight.declared.get(name).copied();
                let kinds = Kinds {
                    asked: kind,
                    declared: declaration.map(|d| d.kind).filter(|k| *k != kind),
                    registered: found.as_ref().map(|r| r.kind).filter(|k| *k != kind),
                };
                let declared = declaration.filter(|d| d.kind == kind).map(|d| d.level);
                let resource = found.filter(|r| r.kind == kind);
                let decide = |grants: &[authz::Grant<'_>]| {
                    authz::decide(&Question {
                        request_in_flight: activity.is_in_flight(),
                        actor,
                        own_database: false,
                        groups: &groups,
                        declared,
                        registered: resource.is_some(),
                        grants,
                        needed,
                    })
                };
                // Grants memory does not know now: asked with none, so that
                // the refusals checked before the Grant are given as ever,
                // and `grants-unknown` in place of the Grant's.
                let (decision, known) = match &resource {
                    Some(resource) => match resource.with_grants(decide) {
                        Some(decision) => (decision, true),
                        None => (decide(&[]), false),
                    },
                    None => (decide(&[]), true),
                };
                let refusal = match decision {
                    authz::Decision::Allow
                    | authz::Decision::Refuse(authz::Reason::NoGrant { .. })
                        if !known =>
                    {
                        Some(Refusal::grants_unknown(name))
                    }
                    authz::Decision::Allow => None,
                    authz::Decision::Refuse(reason) => Some(Refusal::of(
                        reason,
                        needed,
                        name,
                        &in_flight.user.id,
                        resource.as_deref(),
                        kinds,
                    )),
                };
                // Copied: the operation runs on another thread, beyond the
                // Application's call that lent the name.
                let on = On::Resource {
                    name: name.to_owned(),
                    resource,
                };
                (on, refusal)
            }
        }
    }

    /// The operation `call` asks for, decided: what is sent is kept only
    /// for an operation that will be sent.
    #[expect(
        clippy::too_many_arguments,
        reason = "the parts of one decided operation, each named"
    )]
    fn work(
        &self,
        kind: Kind,
        in_flight: &Arc<InFlight>,
        activity: Activity,
        actor: authz::Actor,
        target: On,
        call: Call<'_>,
        parsed: statement::Parsed,
        refusal: Option<Refusal>,
        held: Option<Guard>,
    ) -> Work {
        let (sql, params) = match refusal {
            // Copied: sent from another thread, after the call.
            None => (call.sql.to_owned(), call.params),
            Some(_) => (String::new(), Vec::new()),
        };
        Work {
            kind,
            in_flight: Arc::clone(in_flight),
            activity,
            actor,
            target,
            sql,
            params,
            values: call.values,
            statement: parsed.without_values(call.sql),
            parsed,
            refusal,
            transaction: None,
            history: None,
            _held: held,
            log: Arc::clone(&self.log),
            own: Arc::clone(&self.own),
        }
    }

    /// Runs `task` on `work` in a task of its own, owned here, once one of
    /// [`OPERATIONS_AT_ONCE`] is free (waiting up to [`PERMIT_WAIT`]), and
    /// answers what it answers.
    fn dispatch<W, F, Fut>(&self, work: W, refused: Option<&'static str>, task: F) -> Decision
    where
        W: Dispatched,
        F: FnOnce(W) -> Fut + Send + 'static,
        Fut: Future<Output = Said> + Send + 'static,
    {
        let operations = Arc::clone(&self.operations);
        // A refusal `grants-unknown`: once it is answered, its task reads
        // the Resource's Grants back, so that the operations after it are
        // decided by the Grants the database has once the write is
        // settled.
        let read_back = match (work.refusal(), work.on()) {
            (
                Some(refusal),
                On::Resource {
                    resource: Some(resource),
                    ..
                },
            ) if refusal.reason == GRANTS_UNKNOWN => {
                Some((Arc::clone(&self.resources), Arc::clone(resource)))
            }
            _ => None,
        };
        let answer = async move {
            let permits = Arc::clone(&operations.permits);
            let Ok(Ok(permit)) = tokio::time::timeout(PERMIT_WAIT, permits.acquire_owned()).await
            else {
                return work.busy();
            };
            let (reply, answer) = oneshot::channel();
            operations.spawn(async move {
                // The Application may have stopped waiting; the entry is
                // complete either way.
                reply.send(task(work).await).ok();
                if let Some((resources, resource)) = read_back {
                    let deadline = read_back_deadline();
                    resources.read_back(&resource, deadline).await;
                }
                drop(permit);
            });
            match tokio::time::timeout(ANSWER_WAIT, answer).await {
                Ok(Ok(answer)) => answer,
                Ok(Err(_)) | Err(_) => Failed::unavailable().into(),
            }
        };
        Decision::pending(refused, answer)
    }
}

impl PlatformGateway {
    /// Waits, up to `limit`, for every operation's task under way to end
    /// (its Operation log entry written): for a caller that reads the log
    /// right after its request (the local run). Answers whether all ended;
    /// those still running at `limit` are ended with the set that held
    /// them.
    pub async fn drain(&self, limit: Duration) -> bool {
        let mut taken = {
            let mut tasks = self.operations.tasks.lock();
            std::mem::take(&mut *tasks)
        };
        tokio::time::timeout(limit, async { while taken.join_next().await.is_some() {} })
            .await
            .is_ok()
    }

    /// Answers `work`'s refusal now and writes its entry in a task of its
    /// own. Past [`OPERATIONS_AT_ONCE`] the entry is not written, and the
    /// program's log says so.
    fn refused_unawaited(&self, work: Work) -> Decision {
        self.refused_unawaited_with(work, Work::run)
    }

    /// [`PlatformGateway::refused_unawaited`], its entry written by `run`.
    fn refused_unawaited_with<W, F, Fut>(&self, work: W, run: F) -> Decision
    where
        W: Dispatched,
        F: FnOnce(W) -> Fut + Send + 'static,
        Fut: Future<Output = Said> + Send + 'static,
    {
        let Some(refusal) = work.refusal() else {
            return Decision::refused(&Refusal::no_request());
        };
        let decision = Decision::refused(refusal);
        match Arc::clone(&self.operations.permits).try_acquire_owned() {
            Ok(permit) => self.operations.spawn(async move {
                run(work).await;
                drop(permit);
            }),
            Err(_) => {
                work.busy();
            }
        }
        decision
    }
}

impl Gateway for PlatformGateway {
    fn operate(
        &self,
        in_flight: &Arc<InFlight>,
        activity: Activity,
        operation: &str,
        args: Open,
        size: u64,
    ) -> Decision {
        // The engine has already decided this request's limits before it
        // copied or parsed the arguments (vendor/VENDORED.md, patch 17).
        // Here the Gateway decides the Application's share and the
        // program's held bytes, before anything else about the operation.
        let held = match in_flight
            .calls
            .take(&self.held, &in_flight.application, size)
        {
            // The guard travels with the call's arguments: into the work
            // below, and so into the future that waits for a permit and
            // the task that runs the operation, which outlives a request
            // that ended. A call answered at once drops it here, holding
            // nothing after it returns.
            Took::Taken(guard) => Some(guard),
            // The Application's share is answered as the program's bound
            // is; the share wrote its own `share-full` record when it
            // refused.
            Took::Share | Took::Program => return call_unavailable(),
        };
        let call = HostCall::of(operation);
        if let Some(op) = call.and_then(storage::Op::of_call) {
            // Owned: a put's body is moved on, never copied.
            return self.storage(op, in_flight, activity, Args::of(args), held);
        }
        let args = &Args::of(args);
        match call {
            Some(HostCall::Query) => {
                self.on_database(Some(Kind::Query), in_flight, activity, args, held)
            }
            Some(HostCall::Execute) => {
                self.on_database(Some(Kind::Execute), in_flight, activity, args, held)
            }
            // The host says whether the statement reads or writes (the SDK
            // reads no SQL): a `query` for a SELECT, an `execute` otherwise.
            Some(HostCall::Sql) => self.on_database(None, in_flight, activity, args, held),
            Some(HostCall::History) => self.history(in_flight, activity, args, held),
            Some(HostCall::TxBegin) => self.begin(in_flight, activity, args, held),
            Some(HostCall::TxCommit) => self.end(in_flight, activity, args, held, Finish::Commit),
            Some(HostCall::TxRollback) => {
                self.end(in_flight, activity, args, held, Finish::Rollback)
            }
            _ if activity.has_ended() => Decision::refused(&Refusal::no_request()),
            _ if in_flight.stop.is_stopped() => Decision::refused(&Refusal::application_disabled()),
            // Nothing the Application passes is read: who is asking is the
            // request in flight.
            Some(HostCall::Whoami) => Decision::allowed(Said::ok(&wire::Whoami {
                user: wire::Who {
                    id: in_flight.user.id.as_str(),
                    groups: &in_flight.user.groups,
                },
                application: &in_flight.application,
                version: in_flight.version,
                request: &in_flight.request,
            })),
            // The storage calls were taken above (`storage::Op::of_call`),
            // and are named here so that a new `HostCall` without an arm is
            // a compile error, not an `unknown-operation` at run time.
            Some(
                HostCall::StorageHead
                | HostCall::StorageGet
                | HostCall::StoragePut
                | HostCall::StorageDelete
                | HostCall::StorageList,
            )
            | None => Decision::refused(&Refusal::unknown_operation(operation)),
        }
    }

    /// The program's count of host calls not yet answered
    /// (blackbox/CONTRACT.md, "A host call's arguments are bounded"),
    /// for the engine to ask before a call's arguments are copied or
    /// parsed (vendor/VENDORED.md, patch 17).
    fn held_calls(&self) -> Option<Arc<ProgramCalls>> {
        Some(Arc::clone(&self.held))
    }

    fn fetch(&self, in_flight: &Arc<InFlight>, activity: Activity, args: &Open) -> FetchDecision {
        self.fetch_call(in_flight, activity, args)
    }
}

/// An operation on a database.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    /// `query`: needs `read`; a read-only transaction, as the read login of
    /// a shared database or the own database's runtime role.
    Query,
    /// `execute`: needs `write`; a read-write transaction, as the write
    /// login or the runtime role.
    Execute,
    /// `tx.begin`: needs the `access` it asks for. Only its refusals and
    /// failures before anything is sent run as a [`Work`]; the rest is the
    /// transaction's own task.
    Begin(AccessLevel),
    /// `history`: needs `read`, on the own database only.
    History,
}

impl Kind {
    fn operation(self) -> Operation {
        match self {
            Self::Query => Operation::Query,
            Self::Execute => Operation::Execute,
            Self::Begin(_) => Operation::Begin,
            Self::History => Operation::History,
        }
    }

    fn needed(self) -> AccessLevel {
        match self {
            Self::Query | Self::History => AccessLevel::Read,
            Self::Execute => AccessLevel::Write,
            Self::Begin(access) => access,
        }
    }
}

/// A decided operation, as [`PlatformGateway::dispatch`] runs it.
trait Dispatched: Send + 'static {
    fn refusal(&self) -> Option<&Refusal>;
    fn on(&self) -> &On;
    /// Too many operations under way: a refused one is still refused, an
    /// allowed one is not run.
    fn busy(&self) -> Said;
}

impl Dispatched for Work {
    fn refusal(&self) -> Option<&Refusal> {
        self.refusal.as_ref()
    }

    fn on(&self) -> &On {
        &self.target
    }

    fn busy(&self) -> Said {
        Work::busy(self)
    }
}

/// What a decided operation is on.
enum On {
    Own,
    Resource {
        name: String,
        /// `None` when not registered (then it was refused).
        resource: Option<Arc<Resource>>,
    },
}

impl On {
    /// The Resource's name; `None` on the own database.
    fn name(&self) -> Option<&str> {
        match self {
            On::Own => None,
            On::Resource { name, .. } => Some(name),
        }
    }

    /// The actor a statement's label names: only on the own database.
    fn label_actor(&self, actor: authz::Actor) -> Option<LabelActor> {
        match self {
            On::Own => Some(actor.into()),
            On::Resource { .. } => None,
        }
    }

    /// A record of an entry of a statement's work (a `query`, an `execute`,
    /// a transaction's `begin`, `commit` or `rollback`) that could not be
    /// written or completed. It carries no request id: it may come after
    /// its request ended. Storage's and a fetch's say `own_database: false`
    /// and write their own.
    fn unlogged(&self, in_flight: &InFlight, error: &crate::platform_db::DbError) {
        log::report(&OperationLogFailed {
            application: &in_flight.application,
            resource: self.name(),
            own_database: self.name().is_none(),
            error: error.to_string(),
        });
    }
}

/// One `query` or `execute`, decided, to be logged and run.
struct Work {
    kind: Kind,
    in_flight: Arc<InFlight>,
    activity: Activity,
    actor: authz::Actor,
    target: On,
    sql: String,
    params: Vec<Param>,
    values: Values,
    statement: String,
    /// The one parse of `sql` (`Parsed::none()` for a call with no statement).
    parsed: statement::Parsed,
    refusal: Option<Refusal>,
    /// The transaction it runs in (blackbox/CONTRACT.md, "Transactions"),
    /// by its id; `None` outside one.
    transaction: Option<Arc<str>>,
    /// What a `history` reads; `None` for every other operation.
    history: Option<Box<HistoryRead>>,
    /// The call's place among what its request and the program hold of
    /// calls not yet answered (blackbox/CONTRACT.md, "A host call's
    /// arguments are bounded"): read by no one, only held — given back
    /// when this work, with the call's arguments, is let go of, here or
    /// in the task that runs it.
    _held: Option<Guard>,
    log: Arc<OperationLog>,
    own: Arc<OwnDatabases>,
}

impl Work {
    fn entry(&self) -> Entry<'_> {
        Entry {
            request: self
                .activity
                .is_in_flight()
                .then_some(&*self.in_flight.request),
            user: self
                .activity
                .is_in_flight()
                .then_some(&self.in_flight.user.id),
            application: &self.in_flight.application,
            version: VersionNumber::new(self.in_flight.version).ok(),
            resource: self.target.name(),
            actor: self.actor.into(),
            operation: self.kind.operation(),
            statement: Some(&self.statement),
            transaction: self.transaction.as_deref(),
            host: None,
        }
    }

    async fn run(self) -> Said {
        if let Some(refusal) = &self.refusal {
            if let Err(error) = self.log.refused(&self.entry(), refusal.reason).await {
                self.target.unlogged(&self.in_flight, &error);
            }
            return Said::refusal(refusal);
        }
        let own_pool;
        let pool: Arc<Pool> = match &self.target {
            On::Resource { resource: None, .. } => {
                // Allowed means registered; this is not reached.
                return Failed::unavailable().into();
            }
            On::Resource {
                resource: Some(resource),
                ..
            } => {
                // A database Resource that is not served (no key, a value
                // that does not open): an allowed operation fails
                // `unavailable`, with its entry, and nothing is sent to any
                // database (blackbox/CONTRACT.md, "Resources and Grants in
                // full: At start").
                if resource.unserved().is_some() {
                    resource.mention_unserved(log::Mention::OncePerMinute);
                    return self.failed_unsent(Failed::unavailable()).await;
                }
                match self.kind {
                    Kind::Query | Kind::Begin(_) | Kind::History => match resource.read_pool() {
                        Some(pool) => pool,
                        // Allowed means registered as a database: not reached.
                        None => return Failed::unavailable().into(),
                    },
                    Kind::Execute => match resource.write_pool() {
                        Some(pool) => pool,
                        None => {
                            return self
                                .failed_unsent(Failed::read_only_resource(
                                    "the Resource was registered without a write login, so nothing can be written to it: ask a Platform administrator to register its write login, or use query",
                                ))
                                .await;
                        }
                    },
                }
            }
            On::Own => {
                own_pool = self
                    .own
                    .pool(
                        &self.in_flight.application,
                        if self.kind == Kind::Execute {
                            Level::Write
                        } else {
                            Level::Read
                        },
                    )
                    .await;
                match &own_pool {
                    Some(pool) => Arc::clone(pool),
                    // A serving Version means a ready own database: reached
                    // only when its keys could not be read (logged).
                    None => return self.failed_unsent(Failed::unavailable()).await,
                }
            }
        };
        if let Some(read) = &self.history {
            return self.read_history(&pool, read).await;
        }
        if let Err(refused) = check::check_parsed(&self.parsed) {
            return self.failed_unsent(Failed::statement(&refused)).await;
        }
        let id = match self.log.begin(&self.entry()).await {
            Ok(id) => id,
            Err(error) => {
                self.target.unlogged(&self.in_flight, &error);
                return Said::refusal(&Refusal::log_unavailable(self.target.name()));
            }
        };
        let label = Label {
            user: &self.in_flight.user.id,
            application: &self.in_flight.application,
            request: &self.in_flight.request,
            actor: self.target.label_actor(self.actor),
        };
        let level = match self.kind {
            Kind::Query | Kind::Begin(_) | Kind::History => Level::Read,
            Kind::Execute => Level::Write,
        };
        // Given up when the Application is disabled meanwhile: what runs is
        // cancelled and the entry says why.
        let stop = Arc::clone(&self.in_flight.stop);
        let activity = self.activity;
        let stopped = async move {
            if activity.is_in_flight() {
                stop.stopped().await;
            } else {
                std::future::pending::<()>().await;
            }
        };
        let ran = pool
            .run_until(level, &self.sql, &self.params, self.values, label, stopped)
            .await;
        let Some(outcome) = ran else {
            let ending = Ending {
                outcome: oplog::Outcome::Failed,
                error: Some(APPLICATION_DISABLED),
                rows: None,
                duration: None,
                began_nothing: false,
            };
            if let Err(error) = self.log.finish(id, &ending).await {
                self.target.unlogged(&self.in_flight, &error);
            }
            return Said::refusal(&Refusal::application_disabled());
        };
        // What a write committed on the own database is shipped to the
        // Change history once it is answered: asked for now, not waited for
        // (blackbox/CONTRACT.md, "Shipping: When").
        if self.kind == Kind::Execute && matches!(self.target, On::Own) && outcome.result.is_ok() {
            self.own.ship(&self.in_flight.application);
        }
        let ending = self.ending_of(&outcome);
        if let Err(error) = self.log.finish(id, &ending).await {
            self.target.unlogged(&self.in_flight, &error);
        }
        self.answer_of(outcome)
    }

    /// `history`, allowed: its entry written before anything is read, the
    /// read ([`OwnDatabases::read_history`]) within [`HISTORY_TIME`],
    /// shipment included, and the entry completed with the number of
    /// changes answered.
    async fn read_history(&self, pool: &Pool, read: &HistoryRead) -> Said {
        let id = match self.log.begin(&self.entry()).await {
            Ok(id) => id,
            Err(error) => {
                self.target.unlogged(&self.in_flight, &error);
                return Said::refusal(&Refusal::log_unavailable(None));
            }
        };
        let label = Label {
            user: &self.in_flight.user.id,
            application: &self.in_flight.application,
            request: &self.in_flight.request,
            actor: Some(self.actor.into()),
        };
        let started = tokio::time::Instant::now();
        let deadline = started + HISTORY_TIME;
        let read = tokio::time::timeout_at(
            deadline,
            self.own
                .read_history(&self.in_flight.application, pool, read, label, deadline),
        )
        .await
        .unwrap_or(Err(Failure::Limit(crate::executor::Limit::Time)));
        let duration = Some(started.elapsed());
        let (changes, answer, error) = match read {
            Ok(read) => (Some(read.changes), Said::changes(read.answer), None),
            Err(failure) => {
                let error = Failed::of_executor(&failure).entry_word().to_owned();
                let answer = self.answer_of(crate::executor::Outcome {
                    result: Err(failure),
                    duration: None,
                });
                (None, answer, Some(error))
            }
        };
        let ending = Ending {
            outcome: if error.is_none() {
                oplog::Outcome::Allowed
            } else {
                oplog::Outcome::Failed
            },
            error: error.as_deref(),
            rows: changes,
            duration,
            began_nothing: false,
        };
        if let Err(error) = self.log.finish(id, &ending).await {
            self.target.unlogged(&self.in_flight, &error);
        }
        answer
    }

    /// A statement in its transaction, on the transaction's connection
    /// `held`: checked, logged and run as any statement is, its time cut at
    /// the transaction's `cap`. If the request ends (`alive` answers) before
    /// or while it runs, it is given up. Answers what Application code
    /// receives, and what became of the transaction.
    async fn run_in_transaction(
        self,
        held: &mut Held<'_>,
        cap: tokio::time::Instant,
        alive: &mut oneshot::Receiver<()>,
    ) -> (Said, transaction::After) {
        if let Err(refused) = check::check_parsed(&self.parsed) {
            let answer = self.failed_unsent(Failed::statement(&refused)).await;
            return (answer, transaction::After::Open);
        }
        let id = match self.log.begin(&self.entry()).await {
            Ok(id) => id,
            Err(error) => {
                self.target.unlogged(&self.in_flight, &error);
                let answer = Said::refusal(&Refusal::log_unavailable(self.target.name()));
                return (answer, transaction::After::Open);
            }
        };
        let request_ended = Ending {
            outcome: oplog::Outcome::Failed,
            error: Some(transaction::ended_why(&self.in_flight)),
            rows: None,
            duration: None,
            began_nothing: false,
        };
        // The request may have ended while the entry was written: then
        // nothing is sent.
        if transaction::has_ended(alive) {
            if let Err(error) = self.log.finish(id, &request_ended).await {
                self.target.unlogged(&self.in_flight, &error);
            }
            let after = transaction::After::Ended(transaction::ended_why(&self.in_flight));
            return (Failed::no_transaction().into(), after);
        }
        let written = Verbatim::as_written(&self.sql);
        let ran = tokio::select! {
            biased;
            _ = &mut *alive => None,
            outcome = held.run(
                written.sql(),
                &self.params,
                self.values,
                cap
            ) => Some(outcome),
        };
        let Some(outcome) = ran else {
            // The request ended while the statement ran: what the
            // connection is doing is not known, so it is stopped.
            if let Err(error) = self.log.finish(id, &request_ended).await {
                self.target.unlogged(&self.in_flight, &error);
            }
            return (
                Failed::no_transaction().into(),
                transaction::After::Abandoned,
            );
        };
        let ending = self.ending_of(&outcome);
        if let Err(error) = self.log.finish(id, &ending).await {
            self.target.unlogged(&self.in_flight, &error);
        }
        let after = if held.is_open() {
            transaction::After::Open
        } else {
            transaction::After::Ended(match &outcome.result {
                Err(Failure::Limit(limit)) => wire::limit_word(*limit).word(),
                _ => FailureKind::Unavailable.word(),
            })
        };
        (self.answer_of(outcome), after)
    }

    /// How the operation's entry is completed, from its outcome.
    fn ending_of<'o>(&self, outcome: &'o Outcome) -> Ending<'o> {
        let duration = outcome.duration;
        match &outcome.result {
            Ok(rows) => Ending {
                outcome: oplog::Outcome::Allowed,
                error: None,
                rows: match self.kind {
                    // The rows affected, as Postgres counted them.
                    Kind::Execute => rows
                        .affected
                        .or_else(|| u64::try_from(rows.rows.len()).ok()),
                    Kind::Query | Kind::Begin(_) | Kind::History => {
                        u64::try_from(rows.rows.len()).ok()
                    }
                },
                duration,
                began_nothing: false,
            },
            Err(failure) => Ending {
                outcome: oplog::Outcome::Failed,
                error: Some(match failure {
                    Failure::Database { code, .. } => code.as_str(),
                    Failure::Limit(limit) => wire::limit_word(*limit).word(),
                    Failure::Unavailable => FailureKind::Unavailable.word(),
                }),
                rows: None,
                duration,
                began_nothing: false,
            },
        }
    }

    /// What Application code receives, from the operation's outcome.
    fn answer_of(&self, outcome: Outcome) -> Said {
        match outcome.result {
            Ok(rows) => Said::rows(rows.into_wire(
                if self.kind == Kind::Execute {
                    Affected::Included
                } else {
                    Affected::Omitted
                },
                self.values,
            )),
            Err(failure) => Said::failure(&Failed::of_executor(&failure)),
        }
    }

    /// An allowed operation that ends before anything is sent: its whole
    /// entry is written, `failed` with `error`, and `answer` given. If the
    /// entry cannot be written, refused `log-unavailable` instead, as every
    /// operation that cannot be logged is.
    async fn failed_unsent(&self, failure: Failed) -> Said {
        match self.log.failed(&self.entry(), failure.entry_word()).await {
            Ok(()) => Said::failure(&failure),
            Err(error) => {
                self.target.unlogged(&self.in_flight, &error);
                Said::refusal(&Refusal::log_unavailable(self.target.name()))
            }
        }
    }

    /// Too many operations under way: a refused one is still refused, an
    /// allowed one is not run.
    fn busy(&self) -> Said {
        log::report(&OperationsBusy {
            what: Busy::Operation {
                application: &self.in_flight.application,
                resource: self.target.name(),
                own_database: self.target.name().is_none(),
            },
        });
        match &self.refusal {
            Some(refusal) => Said::refusal(refusal),
            None => Failed::unavailable().into(),
        }
    }
}

#[cfg(test)]
mod tests {
    //! When a call is settled does not depend on how fast the work behind
    //! its answer ran: the runtime's one poll inside the code's call (the
    //! vendored `setup_invoke`) finds an answer known at once ready, and an
    //! answer that waits on work not ready, even when that work is done.
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Wake, Waker};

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
    fn an_answer_that_waits_is_not_ready_at_the_first_poll_though_its_work_is_done() {
        let mut context = Context::from_waker(Waker::noop());
        // The work behind it is already done: what a refusal's entry written
        // before the runtime's first poll looks like.
        let mut answer =
            Decision::pending(Some("host-not-listed"), std::future::ready(refusal())).answer;
        assert!(answer.as_mut().poll(&mut context).is_pending());
        assert!(answer.as_mut().poll(&mut context).is_ready());
    }

    /// Counts the wakes it is given.
    struct Wakes(AtomicUsize);

    impl Wake for Wakes {
        fn wake(self: Arc<Self>) {
            self.0.fetch_add(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn an_answer_ready_at_the_first_poll_wakes_itself_to_be_given_at_the_next() {
        let wakes = Arc::new(Wakes(AtomicUsize::new(0)));
        let waker = Waker::from(Arc::clone(&wakes));
        let mut context = Context::from_waker(&waker);
        let mut answer =
            Decision::pending(Some("host-not-listed"), std::future::ready(refusal())).answer;
        assert!(answer.as_mut().poll(&mut context).is_pending());
        assert_eq!(wakes.0.load(Ordering::SeqCst), 1);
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
