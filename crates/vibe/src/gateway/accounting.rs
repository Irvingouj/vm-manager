//! One operation budget, one task owner and one cancellation order.
//! A task retains the places it needs through completion of its entry.

use parking_lot::Mutex;
use std::{future::Future, sync::Arc, time::Duration};
use tokio::{
    runtime::Handle,
    sync::{Semaphore, oneshot},
    task::JoinSet,
};

use super::{
    Activity, Busy, Decision, Failed, GRANTS_UNKNOWN, Guard, InFlight, On, OperationsBusy, Refusal,
    Resolved, Said,
};
use super::{ProgramCalls, RESULTS_HELD, RESULTS_SHARE};
use crate::executor::GiveUp;
use crate::log;
use crate::oplog::{Ending, Entry, Operation, OperationLog};
use crate::registry::ApplicationName;
use crate::resources::ResourceKind;
use crate::resources::{Resources, read_back_deadline};
use crate::shares::{Budget, Mentions, Place, Places};
use crate::version_number::VersionNumber;

/// Operations under way at once; past it an operation waits to start.
pub const OPERATIONS_AT_ONCE: usize = 256;

/// Own and shared databases together, from reservation through settlement.
const TRANSACTIONS_AT_ONCE: usize = 16;

/// One Application's share of [`OPERATIONS_AT_ONCE`] (blackbox/CONTRACT.md,
/// "Limits per request: An Application's share of the operations under
/// way").
pub const OPERATIONS_SHARE: usize = 64;

/// Outstanding reads, including shipment and audit. Each Application has
/// room for two groups of 64 without taking another Application's share.
const HISTORY_AT_ONCE: usize = 512;
const HISTORY_SHARE: usize = 128;

/// How long an operation waits to start when its Application's share or
/// [`OPERATIONS_AT_ONCE`] are under way, both waits together; then it is
/// answered `{ error: { kind: "unavailable" } }`.
pub const PERMIT_WAIT: Duration = Duration::from_secs(5);

/// The backstop on waiting for an operation's answer, against a fault of
/// the program's own (a task that never answers): not a bound on
/// Application code. Every step of an operation has its own limit (the
/// log's writes, the pool's checkout and connect, the statement), and an
/// operation still under way when its request ends is given up then
/// (blackbox/CONTRACT.md, "Limits per request: When a request ends, what it
/// left under way is ended": cancelled, ended from outside past
/// [`crate::executor::GRACE`], at most [`crate::executor::END_FROM_OUTSIDE`] more). So
/// nothing a request awaits outlasts the longest a request may last
/// (`request-time` at its most) and that end; this is that, with room for
/// the entry's write. (Until stage B of the ticket on limits per request it
/// was 60 seconds, which cut an awaited statement whose `statement-time` was
/// set above it.)
pub(super) const ANSWER_WAIT: Duration = Duration::from_secs(
    crate::limits::LimitName::RequestTime.range().most
        + crate::executor::GRACE.as_secs()
        + crate::executor::END_FROM_OUTSIDE.as_secs()
        + 10,
);

/// Created once at platform assembly. Argument and result bytes follow
/// different owners and are returned at different points in the exchange.
pub(crate) struct Accounting {
    pub(super) held: Arc<ProgramCalls>,
    pub(super) results: Arc<Budget>,
    pub(super) operations: Arc<Operations>,
}

impl Accounting {
    pub(crate) fn new(runtime: Handle, mentions: Arc<Mentions>) -> Self {
        Self {
            held: Arc::new(ProgramCalls::new(Arc::clone(&mentions))),
            operations: Arc::new(Operations::new(runtime, Arc::clone(&mentions))),
            results: Arc::new(Budget::new(
                RESULTS_HELD,
                RESULTS_SHARE,
                mentions,
                crate::shares::Kind::Results,
            )),
        }
    }
}

/// The tasks running operations, on the program's runtime.
pub(super) struct Operations {
    runtime: Handle,
    /// Reap finished tasks on each new start. Resource work holds a
    /// program place. Transactions and outbound calls have their own bounds.
    tasks: Mutex<JoinSet<()>>,
    admission: Arc<Admission>,
    // History needs an owner before it can take either operation place.
    // Bound those owners separately, including their final log writes.
    histories: Arc<Semaphore>,
    history_shares: Places,
    transactions: Arc<Semaphore>,
}

/// Shared without retaining the task set from inside one of its tasks.
pub(super) struct Admission {
    permits: Arc<Semaphore>,
    /// Each Application's share of the permits, asked for before them.
    shares: Places,
}

/// History takes these places after shipment. Refusals need only the program place.
pub(super) struct OperationPlace {
    _program: tokio::sync::OwnedSemaphorePermit,
    _share: OperationShare,
}

#[derive(Clone, Copy)]
pub(super) enum Immediate<'a> {
    Job(&'a ApplicationName),
    AuditOnly,
}

enum OperationShare {
    AuditOnly,
    Authorized { _place: Place },
}

impl Operations {
    pub(super) fn new(runtime: Handle, mentions: Arc<Mentions>) -> Self {
        Self {
            runtime,
            tasks: Mutex::new(JoinSet::new()),
            admission: Arc::new(Admission {
                permits: Arc::new(Semaphore::new(OPERATIONS_AT_ONCE)),
                shares: Places::shared(OPERATIONS_SHARE, mentions, crate::shares::Kind::Operations),
            }),
            histories: Arc::new(Semaphore::new(HISTORY_AT_ONCE)),
            history_shares: Places::new(HISTORY_SHARE),
            transactions: Arc::new(Semaphore::new(TRANSACTIONS_AT_ONCE)),
        }
    }

    pub(super) fn try_transaction(&self) -> Option<tokio::sync::OwnedSemaphorePermit> {
        Arc::clone(&self.transactions).try_acquire_owned().ok()
    }

    /// A Job needs both places immediately. A refusal outside a request
    /// tries only the program place for its audit.
    pub(super) fn try_place(&self, purpose: Immediate<'_>) -> Option<OperationPlace> {
        let program = Arc::clone(&self.admission.permits).try_acquire_owned().ok();
        let share = match purpose {
            Immediate::Job(application) => OperationShare::Authorized {
                _place: self.admission.shares.try_place(application)?,
            },
            Immediate::AuditOnly => OperationShare::AuditOnly,
        };
        Some(OperationPlace {
            _program: program?,
            _share: share,
        })
    }

    pub(super) fn spawn(&self, task: impl Future<Output = ()> + Send + 'static) {
        let mut tasks = self.tasks.lock();
        while tasks.try_join_next().is_some() {}
        tasks.spawn_on(task, &self.runtime);
    }
}

impl Admission {
    pub(super) async fn after_shipment(
        &self,
        work: &Authorized,
    ) -> Result<OperationPlace, crate::executor::Failure> {
        self.place(work)
            .await
            .map_err(|_| crate::executor::Failure::Unavailable)
    }

    async fn place(&self, work: &impl Dispatched) -> Result<OperationPlace, Said> {
        let permits = Arc::clone(&self.permits);
        let deadline = tokio::time::Instant::now() + PERMIT_WAIT;
        // The places first: a call that finds them free takes them,
        // even when its request is just over, so that every call the
        // program can serve has its entry. Only while it waits does its
        // request's end stop the wait, and then it is as a call that
        // found no place in `PERMIT_WAIT`. An authorized call asks for
        // its Application's share first, holding no program place.
        let end = work.audit().in_flight.request_end(work.audit().activity);
        let mut ended = std::pin::pin!(end.given_up());
        let share = match work.refusal() {
            Some(_) => OperationShare::AuditOnly,
            None => {
                let application = work.audit().in_flight.facts.application();
                let place = tokio::select! {
                    biased;
                    place = self.shares.place(application, deadline) => place,
                    _ = &mut ended => {
                        self.shares.refused(application);
                        None
                    }
                };
                // A full share reports `share-full` alone.
                let Some(place) = place else {
                    return Err(work.not_run());
                };
                OperationShare::Authorized { _place: place }
            }
        };
        let waited = tokio::select! {
            biased;
            waited = tokio::time::timeout_at(deadline, permits.acquire_owned()) => Some(waited),
            _ = &mut ended => None,
        };
        let Some(Ok(Ok(program))) = waited else {
            return Err(work.busy());
        };
        Ok(OperationPlace {
            _program: program,
            _share: share,
        })
    }
}

impl Operations {
    /// Acquire the owner before spawning. From begin through finish the
    /// task survives the caller dropping its reply, even during shipment.
    pub(super) fn history<Fut>(
        &self,
        work: Authorized,
        task: impl FnOnce(Authorized, Arc<Admission>) -> Fut + Send + 'static,
    ) -> Decision
    where
        Fut: Future<Output = Said> + Send + 'static,
    {
        let application = work.audit().in_flight.facts.application();
        let Some(share) = self.history_shares.try_place(application) else {
            return Decision::answered(None, work.busy());
        };
        let Ok(owner) = Arc::clone(&self.histories).try_acquire_owned() else {
            return Decision::answered(None, work.busy());
        };
        let admission = Arc::clone(&self.admission);
        let (reply, answer) = oneshot::channel();
        self.spawn(async move {
            let result = task(work, admission).await;
            // A retry after the reply must find both places returned.
            drop(owner);
            drop(share);
            reply.send(result).ok();
        });
        Decision::pending(None, operation_answer(answer))
    }

    /// Waits, up to `limit`, for every operation's task under way to end
    /// (its Operation log entry written): for a caller that reads the log
    /// right after its request (the local run). Answers whether all ended;
    /// those still running at `limit` are ended with the set that held
    /// them.
    pub(super) async fn drain(&self, limit: Duration) -> bool {
        let mut taken = {
            let mut tasks = self.tasks.lock();
            std::mem::take(&mut *tasks)
        };
        tokio::time::timeout(limit, async { while taken.join_next().await.is_some() {} })
            .await
            .is_ok()
    }
}
/// A decided operation, as [`ResourceCalls::dispatch`] runs it.
trait Dispatched: Send + Sync + 'static {
    fn refusal(&self) -> Option<&Refusal>;
    fn audit(&self) -> &Audit;
    /// Too many operations under way: a refused one is still refused, an
    /// allowed one is not run; the program's log says `operations-busy`.
    fn busy(&self) -> Said {
        let resource = self.audit().target.name();
        log::report(&OperationsBusy {
            what: Busy::Operation {
                application: self.audit().in_flight.facts.application(),
                resource,
                own_database: matches!(self.audit().target, On::Own),
            },
        });
        self.not_run()
    }
    /// What an operation that is not run is answered: a refused one is
    /// still refused, an allowed one `unavailable`.
    fn not_run(&self) -> Said {
        match self.refusal() {
            Some(refusal) => Said::refusal(refusal),
            None => Failed::unavailable().into(),
        }
    }
}
/// The host chooses the level and target before it looks at Grants.
/// Only redacted text belongs here, never a statement or parameters to send.
pub(super) struct Intent<'a> {
    pub(super) actor: authz::Actor,
    pub(super) operation: Operation,
    pub(super) statement: String,
    pub(super) transaction: Option<Arc<str>>,
    pub(super) target: Resolved<'a>,
    pub(super) needed: authz::AccessLevel,
}

/// The attribution and argument reservation for a single entry.
pub(super) struct Audit {
    pub(super) in_flight: Arc<InFlight>,
    pub(super) actor: authz::Actor,
    pub(super) target: On,
    pub(super) statement: String,
    pub(super) log: Arc<OperationLog>,
    activity: Activity,
    operation: Operation,
    transaction: Option<Arc<str>>,
    _held: Guard,
}

impl Audit {
    fn entry(&self) -> Entry<'_> {
        let facts = &self.in_flight.facts;
        Entry {
            request: self.activity.is_in_flight().then_some(&*facts.request),
            user: self.activity.is_in_flight().then_some(&facts.user().id),
            application: facts.application(),
            version: VersionNumber::new(facts.version()).ok(),
            resource: self.target.name(),
            actor: self.actor.into(),
            operation: self.operation,
            statement: Some(&self.statement),
            transaction: self.transaction.as_deref(),
            host: None,
            through: self.target.through(),
        }
    }

    fn unlogged(&self, error: &crate::platform_db::DbError) {
        self.target
            .unlogged(self.in_flight.facts.application(), error);
    }

    pub(super) async fn begin(&self) -> Result<i64, Said> {
        self.log.begin(&self.entry()).await.map_err(|error| {
            self.unlogged(&error);
            Said::refusal(&Refusal::log_unavailable(self.target.name()))
        })
    }

    pub(super) async fn failed_unsent(&self, failure: Failed) -> Said {
        match self.log.failed(&self.entry(), failure.entry_word()).await {
            Ok(()) => Said::failure(&failure),
            Err(error) => {
                self.unlogged(&error);
                Said::refusal(&Refusal::log_unavailable(self.target.name()))
            }
        }
    }

    pub(super) async fn finish(&self, id: i64, ending: &Ending<'_>) {
        if let Err(error) = self.log.finish(id, ending).await {
            self.unlogged(&error);
        }
    }

    pub(super) async fn finish_stating(&self, id: i64, statement: &str, ending: &Ending<'_>) {
        if let Err(error) = self.log.finish_stating(id, statement, ending).await {
            self.unlogged(&error);
        }
    }
}

/// Only the allowed branch of `authorize` can hand a call to a Resource.
pub(super) struct Authorized(Audit);

impl Authorized {
    pub(super) fn audit(&self) -> &Audit {
        &self.0
    }
    pub(super) fn into_audit(self) -> Audit {
        self.0
    }
    pub(super) fn target(&self) -> &On {
        &self.0.target
    }
}

impl Dispatched for Authorized {
    fn audit(&self) -> &Audit {
        &self.0
    }
    fn refusal(&self) -> Option<&Refusal> {
        None
    }
}

struct Refused {
    audit: Audit,
    reason: Refusal,
}

impl Dispatched for Refused {
    fn audit(&self) -> &Audit {
        &self.audit
    }
    fn refusal(&self) -> Option<&Refusal> {
        Some(&self.reason)
    }
}

impl Refused {
    async fn record(self) -> Said {
        if let Err(error) = self
            .audit
            .log
            .refused(&self.audit.entry(), self.reason.reason)
            .await
        {
            self.audit.unlogged(&error);
        }
        Said::refusal(&self.reason)
    }
}

/// Both Resource kinds use the same Grants, Operation log and places.
/// These handles are shared once at assembly.
#[derive(Clone)]
pub(super) struct ResourceCalls {
    pub(super) resources: Arc<Resources>,
    pub(super) log: Arc<OperationLog>,
    pub(super) operations: Arc<Operations>,
}

impl ResourceCalls {
    pub(super) fn authorize(
        &self,
        flight: &Arc<InFlight>,
        activity: Activity,
        intent: Intent<'_>,
        held: Guard,
    ) -> Result<Authorized, Decision> {
        let kind = if intent.operation.is_storage() {
            ResourceKind::Storage
        } else {
            ResourceKind::Postgres
        };
        let super::access::Decision { target, refusal } = self.decide_kind(
            intent.needed,
            intent.actor,
            intent.target,
            kind,
            flight,
            activity,
        );
        let audit = Audit {
            in_flight: Arc::clone(flight),
            activity,
            target,
            operation: intent.operation,
            actor: intent.actor,
            statement: intent.statement,
            transaction: intent.transaction,
            log: Arc::clone(&self.log),
            _held: held,
        };
        match refusal {
            Some(reason) => {
                let refused = Refused { audit, reason };
                Err(match activity {
                    Activity::Ended => self.refused_unawaited(refused),
                    Activity::InFlight => self.dispatch(refused, Refused::record),
                })
            }
            None if activity.is_in_flight() => Ok(Authorized(audit)),
            None => Err(Decision::refused(&Refusal::no_request())),
        }
    }

    pub(super) fn run_authorized<Fut>(
        &self,
        work: Authorized,
        task: impl FnOnce(Audit) -> Fut + Send + 'static,
    ) -> Decision
    where
        Fut: Future<Output = Said> + Send + 'static,
    {
        self.dispatch(work, move |authorized| task(authorized.into_audit()))
    }

    /// Runs `task` on `work` in a task of its own, owned here, once one of
    /// [`OPERATIONS_AT_ONCE`] is free (waiting up to [`PERMIT_WAIT`]), and
    /// answers what it answers.
    fn dispatch<W, F, Fut>(&self, work: W, task: F) -> Decision
    where
        W: Dispatched,
        F: FnOnce(W) -> Fut + Send + 'static,
        Fut: Future<Output = Said> + Send + 'static,
    {
        let operations = Arc::clone(&self.operations);
        let refused = work.refusal().map(|refusal| refusal.reason);
        // A refusal `grants-unknown`: once it is answered, its task reads
        // the Resource's Grants back, so that the operations after it are
        // decided by the Grants the database has once the write is
        // settled.
        let read_back = match (work.refusal(), &work.audit().target) {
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
            let placed = operations.admission.place(&work).await;
            let permit = match placed {
                Ok(permit) => permit,
                Err(said) => return said,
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
            operation_answer(answer).await
        };
        Decision::pending(refused, answer)
    }
}

async fn operation_answer(answer: oneshot::Receiver<Said>) -> Said {
    match tokio::time::timeout(ANSWER_WAIT, answer).await {
        Ok(Ok(answer)) => answer,
        Ok(Err(_)) | Err(_) => Failed::unavailable().into(),
    }
}

impl ResourceCalls {
    fn refused_unawaited(&self, work: Refused) -> Decision {
        let decision = Decision::refused(&work.reason);
        match self.operations.try_place(Immediate::AuditOnly) {
            Some(permit) => self.operations.spawn(async move {
                work.record().await;
                drop(permit);
            }),
            None => {
                work.busy();
            }
        }
        decision
    }
}
