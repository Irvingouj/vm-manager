//! Transactions (blackbox/CONTRACT.md, "Transactions"): one connection held
//! from `tx.begin` to its end, its statements decided, checked, limited and
//! logged as operations, one at a time.
//!
//! Where a transaction lives: each is a task of its own on the program's
//! runtime, owned by the gateway's operations ([`super::Operations`]), which
//! alone holds its connection ([`Held`]). The request that began it holds a
//! [`Handle`] in its [`Transactions`] (crate::runner::InFlight): the id and
//! the sending end of the task's command queue. The task waits on the
//! request's end ([`RequestEnd`], the one signal every operation of the
//! request is given up by). Nothing global is keyed by an id: an id is looked
//! up only among the open transactions of the request in flight, so an id
//! never begun, already ended, ended by the host, or begun by another
//! request are all the same `no-transaction`.
//!
//! Who ends it, whichever comes first:
//!
//! - Application code, with `tx.commit` or `tx.rollback`;
//! - the request's end ([`RequestEnd`]; [`Transactions::end`], called by the
//!   Request runner when the request is over, however it ends, closes the
//!   queues): rolled back. A statement running at that moment is cancelled,
//!   and the connection is closed (ended from outside if it does not come
//!   back within the grace);
//! - the cap, [`CAP`] after the begin: rolled back. A statement running then
//!   was already cut at the cap, which is its own time limit too;
//! - a statement a limit ended, or a connection that failed: rolled back.
//!
//! The host's own rollback has its `rollback` entry, `allowed`, its `error`
//! saying why. Once ended, the queue is closed before anything is answered,
//! so a later use of the id is `no-transaction`.
//!
//! Bounds: [`PER_REQUEST`] open transactions per request (so at most that
//! many tasks per request in flight); [`QUEUE`] commands waiting per
//! transaction, past which a statement is answered `unavailable`; each wait
//! of the task has its limit (the log's writes, the pool's checkout, each
//! statement, the cap, the grace period).

use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;

use authz::AccessLevel;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use super::vocabulary::{FailureKind, LimitWord};
use super::wire::Begun;
use super::{Activity, Failed, On, Refusal, Said, Work};
use crate::executor::{Cancelled, Finish, GiveUp, Held, Isolation, Label, Level, Pool};
use crate::log;
use crate::oplog::{Ending, Entry, Operation, OperationLog, Outcome};
use crate::own_db::OwnDatabases;
use crate::runner::InFlight;
use crate::version_number::VersionNumber;

/// At most this many transactions open at once per request.
pub const PER_REQUEST: usize = 4;

/// The longest a transaction may be open.
pub const CAP: Duration = Duration::from_secs(10);

/// Commands waiting for one transaction's task, at most.
pub(super) const QUEUE: usize = 64;

/// Why the host rolls back a transaction whose request has ended: the
/// Application was disabled (`application-disabled`), or the request is
/// over (`request-ended`).
pub(super) fn ended_why(in_flight: &InFlight) -> &'static str {
    ended_reason(in_flight).word()
}

/// [`ended_why`], as the reason a statement is cancelled for.
pub(super) fn ended_reason(in_flight: &InFlight) -> Cancelled {
    if in_flight.stop.is_stopped() {
        Cancelled::ApplicationDisabled
    } else {
        Cancelled::RequestEnded
    }
}

/// The answer of an operation given up at its request's end: it reaches
/// no code when the request is over; a disabled Application's is the
/// disabled answer.
pub(super) fn ended_answer(reason: Cancelled) -> Said {
    match reason {
        Cancelled::ApplicationDisabled => Said::refusal(&Refusal::application_disabled()),
        _ => Said::refusal(&Refusal::no_request()),
    }
}

/// The one signal that gives up an operation of a request
/// (blackbox/CONTRACT.md, "Limits per request: When a request ends, what it
/// left under way is ended"): the request's end, said by the Request runner
/// when the engine says the request's code is over or the program ends it
/// at a limit (`InFlight::bodies`' end, which a put and an outbound call
/// select on as well), or its Application's disable (`InFlight::stop`).
/// Both wake what waits on them; nothing looks for them by a timer. A
/// statement outside a transaction, a statement in one, the transaction
/// itself between its statements and a read of `history` all wait on this.
/// An operation made with no request in flight is given up by nothing.
#[derive(Clone, Copy)]
pub(crate) struct RequestEnd<'a> {
    pub(crate) in_flight: &'a InFlight,
    pub(crate) activity: Activity,
}

impl RequestEnd<'_> {
    /// Whether the request is over already, without waiting.
    pub(super) fn has_ended(self) -> bool {
        self.activity.is_in_flight()
            && (self.in_flight.stop.is_stopped() || self.in_flight.bodies.is_ended())
    }
}

impl GiveUp for RequestEnd<'_> {
    fn given_up(&self) -> impl Future<Output = Cancelled> + Send {
        let RequestEnd {
            in_flight,
            activity,
        } = *self;
        async move {
            if !activity.is_in_flight() {
                return std::future::pending().await;
            }
            tokio::select! {
                biased;
                () = in_flight.stop.stopped() => Cancelled::ApplicationDisabled,
                () = in_flight.bodies.ended() => ended_reason(in_flight),
            }
        }
    }
}

/// The open transactions of one request. Held only to look up, add or take
/// away a handle, never across an await.
#[derive(Default)]
pub struct Transactions {
    open: Mutex<Open>,
}

impl fmt::Debug for Transactions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Not the ids: they are what a transaction is used with.
        f.write_str("Transactions(..)")
    }
}

#[derive(Default)]
struct Open {
    /// The request is over: nothing more is begun.
    ended: bool,
    /// At most [`PER_REQUEST`] that are still open; ended ones are taken
    /// away when another is begun.
    handles: Vec<Handle>,
}

/// The request's side of one transaction.
struct Handle {
    id: Arc<str>,
    /// The Resource; `None` for the own database.
    resource: Option<Arc<str>>,
    actor: authz::Actor,
    /// The `access` it was begun at.
    access: AccessLevel,
    commands: mpsc::Sender<Command>,
}

/// An open transaction of the request, found by its id.
pub(super) struct Found {
    pub(super) id: Arc<str>,
    pub(super) resource: Option<Arc<str>>,
    pub(super) actor: authz::Actor,
    /// The `access` it was begun at: in a `write` transaction every
    /// statement needs `write`, `query` included (blackbox/CONTRACT.md,
    /// "Transactions: Through the raw interface").
    pub(super) access: AccessLevel,
    pub(super) commands: mpsc::Sender<Command>,
}

/// What [`Transactions::reserve`] gave.
pub(super) enum Reserved {
    Made(Made),
    /// [`PER_REQUEST`] are open.
    Full,
    /// The request is over.
    Ended,
    /// The operating system gave no randomness for the id: the transaction
    /// cannot be told apart from a guessable one, so none is made
    /// (`unavailable`).
    NoRandomness,
}

/// A transaction just added to the request: what its task is given.
pub(super) struct Made {
    pub(super) id: Arc<str>,
    pub(super) commands: mpsc::Receiver<Command>,
}

impl Transactions {
    /// The request is over: every transaction it left open is rolled back
    /// by its own task, which sees its handle go.
    pub fn end(&self) {
        let handles = {
            let mut open = self.open.lock();
            open.ended = true;
            std::mem::take(&mut open.handles)
        };
        drop(handles);
    }

    /// The open transaction `id` of this request.
    pub(super) fn find(&self, id: &str) -> Option<Found> {
        let open = self.open.lock();
        let handle = open
            .handles
            .iter()
            .find(|h| !h.commands.is_closed() && *h.id == *id)?;
        Some(Found {
            id: Arc::clone(&handle.id),
            resource: handle.resource.as_ref().map(Arc::clone),
            actor: handle.actor,
            access: handle.access,
            commands: handle.commands.clone(),
        })
    }

    /// Adds a transaction on `resource` (`None`: the own database) acting
    /// as `actor`, unless [`PER_REQUEST`] are open. Its id is made here:
    /// 64 hex digits from `crate::random` (two version 4 UUIDs, 244 random
    /// bits), which cannot be guessed; with no randomness there is none.
    pub(super) fn reserve(
        &self,
        resource: Option<&str>,
        actor: authz::Actor,
        access: AccessLevel,
    ) -> Reserved {
        // The record is written after the guard of `open` is let go.
        let reserved = self.place(resource, actor, access);
        if matches!(reserved, Reserved::NoRandomness) {
            log::report(&crate::random::RandomnessFailed {
                wanted: crate::random::Wanted::TransactionId,
            });
        }
        reserved
    }

    /// [`Self::reserve`] without the record, under the lock.
    fn place(&self, resource: Option<&str>, actor: authz::Actor, access: AccessLevel) -> Reserved {
        let mut open = self.open.lock();
        if open.ended {
            return Reserved::Ended;
        }
        open.handles.retain(|h| !h.commands.is_closed());
        if open.handles.len() >= PER_REQUEST {
            return Reserved::Full;
        }
        let id: Arc<str> = match (crate::random::uuid(), crate::random::uuid()) {
            (Ok(first), Ok(second)) => Arc::from(format!("{}{}", first.simple(), second.simple())),
            (Err(_), _) | (_, Err(_)) => return Reserved::NoRandomness,
        };
        let (commands, receiver) = mpsc::channel(QUEUE);
        open.handles.push(Handle {
            id: Arc::clone(&id),
            resource: resource.map(Arc::from),
            actor,
            access,
            commands,
        });
        Reserved::Made(Made {
            id,
            commands: receiver,
        })
    }
}

/// What the transaction's task is asked to do.
pub(super) enum Command {
    /// A statement, decided and allowed, to check, log and run.
    Statement {
        work: Box<Work>,
        reply: oneshot::Sender<Said>,
    },
    /// `tx.commit` (`commit`) or `tx.rollback`.
    End {
        finish: Finish,
        reply: oneshot::Sender<Said>,
    },
}

/// What became of the transaction after a statement.
pub(super) enum After {
    Open,
    /// Over, for this reason; its connection is given up already, or (the
    /// request ended before the statement was sent) still clean in it.
    Ended(&'static str),
}

/// A transaction about to begin: everything its task needs.
pub(super) struct Opened {
    pub(super) id: Arc<str>,
    pub(super) in_flight: Arc<InFlight>,
    pub(super) actor: authz::Actor,
    pub(super) target: On,
    pub(super) level: Level,
    pub(super) isolation: Option<Isolation>,
    pub(super) log: Arc<OperationLog>,
    pub(super) own: Arc<OwnDatabases>,
}

/// The task of one transaction, from its begin to its end. `began` gets the
/// answer to `tx.begin`.
pub(super) async fn run(
    opened: Opened,
    mut commands: mpsc::Receiver<Command>,
    began: oneshot::Sender<Said>,
) {
    let own_pool;
    let pool: Arc<Pool> = match &opened.target {
        On::Resource {
            resource: Some(resource),
            ..
        } => match opened.level {
            Level::Read => match resource.read_pool() {
                Some(pool) => pool,
                // Allowed means registered as a database; not reached.
                None => {
                    began.send(opened.failed(Failed::unavailable()).await).ok();
                    return;
                }
            },
            Level::Write => {
                if let Some(pool) = resource.write_pool() {
                    pool
                } else {
                    let answer = Failed::read_only_resource(
                        "the Resource was registered without a write login, so nothing can be written to it: ask a Platform administrator to register its write login, or begin with access \"read\"",
                    );
                    began.send(opened.failed(answer).await).ok();
                    return;
                }
            }
        },
        // Allowed means registered; this is not reached.
        On::Resource { resource: None, .. } => {
            began.send(Failed::unavailable().into()).ok();
            return;
        }
        On::Own => {
            own_pool = opened
                .own
                .pool(&opened.in_flight.facts.application, opened.level)
                .await;
            if let Some(pool) = &own_pool {
                Arc::clone(pool)
            } else {
                began.send(opened.failed(Failed::unavailable()).await).ok();
                return;
            }
        }
    };
    let end = RequestEnd {
        in_flight: &opened.in_flight,
        activity: Activity::InFlight,
    };
    let mut held = match opened.begin(&pool, end).await {
        Ok(held) => held,
        Err(answer) => {
            began.send(answer).ok();
            return;
        }
    };
    began.send(Said::ok(&Begun { tx: &opened.id })).ok();
    let cap = Instant::now() + CAP;
    let why = loop {
        let command = tokio::select! {
            biased;
            reason = end.given_up() => break reason.word(),
            () = tokio::time::sleep_until(cap) => break LimitWord::Time.word(),
            command = commands.recv() => match command {
                Some(command) => command,
                None => break ended_why(&opened.in_flight),
            },
        };
        match command {
            Command::Statement { work, reply } => {
                let (answer, after) = work.run_in_transaction(&mut held, cap, end).await;
                let why = match after {
                    After::Open => {
                        reply.send(answer).ok();
                        continue;
                    }
                    After::Ended(why) => why,
                };
                // Closed before anything is answered: a use of the id
                // after this answer is `no-transaction`.
                commands.close();
                opened.rolled_back_by_host(why).await;
                if held.is_open() {
                    held.finish(Finish::Rollback).await.ok();
                }
                reply.send(answer).ok();
                return;
            }
            Command::End { finish, reply } => {
                commands.close();
                reply.send(opened.end(held, finish).await).ok();
                return;
            }
        }
    };
    // Ended by the host while no statement ran.
    commands.close();
    opened.rolled_back_by_host(why).await;
    held.finish(Finish::Rollback).await.ok();
}

impl Opened {
    /// The entry of `begin`, `commit` or `rollback`, of this transaction
    /// (`transaction` its id) or of none.
    fn entry<'a>(&'a self, operation: Operation, transaction: Option<&'a str>) -> Entry<'a> {
        Entry {
            request: Some(&self.in_flight.facts.request),
            user: Some(&self.in_flight.facts.user.id),
            application: &self.in_flight.facts.application,
            version: VersionNumber::new(self.in_flight.facts.version).ok(),
            resource: self.target.name(),
            actor: self.actor.into(),
            operation,
            statement: Some(operation.word()),
            transaction,
            host: None,
            through: self.target.through(),
        }
    }

    /// A `begin` given up at its request's end before it had a connection:
    /// its whole entry, `failed` with the reason's word, and the answer
    /// that reaches nobody.
    async fn given_up_whole(&self, reason: Cancelled) -> Said {
        if let Err(error) = self
            .log
            .failed(&self.entry(Operation::Begin, None), reason.word())
            .await
        {
            self.target
                .unlogged(&self.in_flight.facts.application, &error);
        }
        ended_answer(reason)
    }

    /// A `begin` that failed before anything was sent: its whole entry,
    /// `failed` with `error` and no transaction, and `answer` (or
    /// `log-unavailable` if the entry cannot be written).
    async fn failed(&self, failure: Failed) -> Said {
        match self
            .log
            .failed(&self.entry(Operation::Begin, None), failure.entry_word())
            .await
        {
            Ok(()) => Said::failure(&failure),
            Err(error) => {
                self.target
                    .unlogged(&self.in_flight.facts.application, &error);
                Said::refusal(&Refusal::log_unavailable(self.target.name()))
            }
        }
    }

    /// Takes a connection from `pool`, writes the `begin` entry, and begins
    /// the transaction on it. If any of it fails, the answer to `tx.begin`.
    /// The request's end stops the wait for the connection and the begin
    /// at once: the `begin` entry is `failed` with the reason's word, the
    /// answer reaches nobody, and nothing of the transaction is left open.
    async fn begin<'p>(&self, pool: &'p Pool, end: RequestEnd<'_>) -> Result<Held<'p>, Said> {
        let mut held = match pool.checkout_until(self.level, &end).await {
            Ok(Ok(held)) => held,
            Ok(Err(_)) => return Err(self.failed(Failed::unavailable()).await),
            Err(reason) => return Err(self.given_up_whole(reason).await),
        };
        let entry = match self
            .log
            .begin(&self.entry(Operation::Begin, Some(&self.id)))
            .await
        {
            Ok(entry) => entry,
            Err(failure) => {
                self.target
                    .unlogged(&self.in_flight.facts.application, &failure);
                held.release();
                return Err(Said::refusal(&Refusal::log_unavailable(self.target.name())));
            }
        };
        let label = Label {
            user: &self.in_flight.facts.user.id,
            application: &self.in_flight.facts.application,
            request: &self.in_flight.facts.request,
            actor: self.target.label_actor(self.actor),
        };
        let began_in = match held.begin_until(self.isolation, label, &end).await {
            Ok(began_in) => began_in,
            Err(reason) => {
                let ending = Ending {
                    outcome: Outcome::Failed,
                    error: Some(reason.word()),
                    rows: None,
                    duration: None,
                    began_nothing: true,
                };
                if let Err(failure) = self.log.finish(entry, &ending).await {
                    self.target
                        .unlogged(&self.in_flight.facts.application, &failure);
                }
                held.halt(reason).await;
                return Err(ended_answer(reason));
            }
        };
        let ending = Ending {
            outcome: if began_in.is_ok() {
                Outcome::Allowed
            } else {
                Outcome::Failed
            },
            error: began_in
                .as_ref()
                .err()
                .map(|_| FailureKind::Unavailable.word()),
            rows: None,
            duration: began_in.as_ref().ok().copied(),
            began_nothing: began_in.is_err(),
        };
        if let Err(failure) = self.log.finish(entry, &ending).await {
            self.target
                .unlogged(&self.in_flight.facts.application, &failure);
        }
        match began_in {
            Ok(_) => Ok(held),
            Err(_) => Err(Failed::unavailable().into()),
        }
    }

    /// Ends the transaction as Application code asked: `COMMIT` or
    /// `ROLLBACK`, logged as `commit` or `rollback`. Committing a
    /// transaction Postgres has aborted rolls it back and answers
    /// `transaction-aborted`.
    async fn end(&self, held: Held<'_>, finish: Finish) -> Said {
        let commit = finish == Finish::Commit;
        let operation = if commit {
            Operation::Commit
        } else {
            Operation::Rollback
        };
        let entry = match self.log.begin(&self.entry(operation, Some(&self.id))).await {
            Ok(entry) => entry,
            Err(failure) => {
                self.target
                    .unlogged(&self.in_flight.facts.application, &failure);
                // Not committed: nothing is done that cannot be logged.
                held.finish(Finish::Rollback).await.ok();
                return Said::refusal(&Refusal::log_unavailable(self.target.name()));
            }
        };
        let aborted = commit && held.aborted();
        let started = Instant::now();
        let ended = held
            .finish(if commit && !aborted {
                Finish::Commit
            } else {
                Finish::Rollback
            })
            .await;
        let duration = Some(started.elapsed());
        // What it committed is shipped to the Change history once it is
        // answered: asked for now, not waited for (blackbox/CONTRACT.md,
        // "Shipping: When").
        if commit && !aborted && ended.is_ok() && self.target.name().is_none() {
            self.own.ship(&self.in_flight.facts.application);
        }
        let (outcome, failure) = match &ended {
            Ok(()) if aborted => (Outcome::Failed, Some(Failed::transaction_aborted())),
            Ok(()) => (Outcome::Allowed, None),
            Err(failure) => (Outcome::Failed, Some(Failed::of_executor(failure))),
        };
        let error = failure.as_ref().map(Failed::entry_word);
        let ending = Ending {
            outcome,
            error,
            rows: None,
            duration,
            began_nothing: false,
        };
        if let Err(failure) = self.log.finish(entry, &ending).await {
            self.target
                .unlogged(&self.in_flight.facts.application, &failure);
        }
        match &failure {
            Some(failure) => Said::failure(failure),
            None => Said::ok_empty(),
        }
    }

    /// The entry of a rollback the host makes on its own: `allowed`, its
    /// `error` saying why.
    async fn rolled_back_by_host(&self, why: &str) {
        let entry = self.entry(Operation::Rollback, Some(&self.id));
        if let Err(failure) = self.log.whole(&entry, Outcome::Allowed, Some(why)).await {
            self.target
                .unlogged(&self.in_flight.facts.application, &failure);
        }
    }
}
