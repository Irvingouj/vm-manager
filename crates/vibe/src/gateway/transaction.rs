//! Transactions (blackbox/CONTRACT.md, "Transactions"): one connection held
//! from `tx.begin` to its end, its statements decided, checked, limited and
//! logged as operations, one at a time.
//!
//! Where a transaction lives: each is a task of its own on the program's
//! runtime, owned by the gateway's operations ([`super::Operations`]), which
//! alone holds its connection ([`Held`]). The request that began it holds a
//! [`Handle`] in its [`Transactions`] (crate::runner::InFlight): the id, the
//! sending end of the task's command queue, and a signal that is dropped
//! when the request ends. Nothing global is keyed by an id: an id is looked
//! up only among the open transactions of the request in flight, so an id
//! never begun, already ended, ended by the host, or begun by another
//! request are all the same `no-transaction`.
//!
//! Who ends it, whichever comes first:
//!
//! - Application code, with `tx.commit` or `tx.rollback`;
//! - the request's end ([`Transactions::end`], called by the Request
//!   runner when the request is over, however it ends): rolled back. A
//!   statement running at that moment is cancelled, and the connection is
//!   closed (its backend ended from another connection if it does not come
//!   back within the grace period);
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
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use authz::AccessLevel;
use tokio::sync::{mpsc, oneshot};
use tokio::time::Instant;

use super::vocabulary::{FailureKind, LimitWord, Reason};
use super::wire::Begun;
use super::{Failed, On, OperationLogFailed, Refusal, Said, Work};
use crate::executor::{Finish, Held, Isolation, Label, Level, Pool};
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

/// The `error` of the host's `rollback` when the request ended.
pub(super) const REQUEST_ENDED: &str = "request-ended";

/// Why the host rolls back a transaction whose request has ended: the
/// Application was disabled (`application-disabled`), or the request is
/// over (`request-ended`).
pub(super) fn ended_why(in_flight: &InFlight) -> &'static str {
    if in_flight.stop.is_stopped() {
        Reason::ApplicationDisabled.word()
    } else {
        REQUEST_ENDED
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
    /// Dropped when the request ends (or the handle is taken away): the
    /// task then rolls back.
    _alive: oneshot::Sender<()>,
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
    pub(super) alive: oneshot::Receiver<()>,
}

impl Transactions {
    /// The request is over: every transaction it left open is rolled back
    /// by its own task, which sees its handle go.
    pub fn end(&self) {
        let handles = {
            let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
            open.ended = true;
            std::mem::take(&mut open.handles)
        };
        drop(handles);
    }

    /// The open transaction `id` of this request.
    pub(super) fn find(&self, id: &str) -> Option<Found> {
        let open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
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
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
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
        let (alive, signal) = oneshot::channel();
        open.handles.push(Handle {
            id: Arc::clone(&id),
            resource: resource.map(Arc::from),
            actor,
            access,
            commands,
            _alive: alive,
        });
        Reserved::Made(Made {
            id,
            commands: receiver,
            alive: signal,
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
    /// The request ended while the statement ran: the connection's state is
    /// not known.
    Abandoned,
}

/// Whether the request has ended, without waiting.
pub(super) fn has_ended(alive: &mut oneshot::Receiver<()>) -> bool {
    matches!(alive.try_recv(), Err(oneshot::error::TryRecvError::Closed))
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
    mut alive: oneshot::Receiver<()>,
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
            own_pool = match super::application_name(&opened.in_flight) {
                Some(name) => opened.own.pool(&name, opened.level).await,
                None => None,
            };
            if let Some(pool) = &own_pool {
                Arc::clone(pool)
            } else {
                began.send(opened.failed(Failed::unavailable()).await).ok();
                return;
            }
        }
    };
    let mut held = match opened.begin(&pool).await {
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
            _ = &mut alive => break ended_why(&opened.in_flight),
            () = tokio::time::sleep_until(cap) => break LimitWord::Time.word(),
            command = commands.recv() => match command {
                Some(command) => command,
                None => break ended_why(&opened.in_flight),
            },
        };
        match command {
            Command::Statement { work, reply } => {
                let (answer, after) = work.run_in_transaction(&mut held, cap, &mut alive).await;
                let why = match after {
                    After::Open => {
                        reply.send(answer).ok();
                        continue;
                    }
                    After::Ended(why) => why,
                    After::Abandoned => ended_why(&opened.in_flight),
                };
                // Closed before anything is answered: a use of the id
                // after this answer is `no-transaction`.
                commands.close();
                opened.rolled_back_by_host(why).await;
                match after {
                    After::Abandoned => held.halt().await,
                    _ if held.is_open() => {
                        held.finish(Finish::Rollback).await.ok();
                    }
                    _ => {}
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
            request: Some(&self.in_flight.request),
            user: Some(self.in_flight.user.id.as_str()),
            application: &self.in_flight.application,
            version: VersionNumber::running(self.in_flight.version),
            resource: self.target.name(),
            actor: self.actor.into(),
            operation,
            statement: Some(operation.word()),
            transaction,
            host: None,
        }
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
                self.unlogged(&error);
                Said::refusal(&Refusal::log_unavailable(self.target.name()))
            }
        }
    }

    /// Takes a connection from `pool`, writes the `begin` entry, and begins
    /// the transaction on it. If any of it fails, the answer to `tx.begin`.
    async fn begin<'p>(&self, pool: &'p Pool) -> Result<Held<'p>, Said> {
        let Ok(mut held) = pool.checkout(self.level).await else {
            return Err(self.failed(Failed::unavailable()).await);
        };
        let entry = match self
            .log
            .begin(&self.entry(Operation::Begin, Some(&self.id)))
            .await
        {
            Ok(entry) => entry,
            Err(failure) => {
                self.unlogged(&failure);
                held.release();
                return Err(Said::refusal(&Refusal::log_unavailable(self.target.name())));
            }
        };
        let label = Label {
            user: self.in_flight.user.id.as_str(),
            application: &self.in_flight.application,
            request: &self.in_flight.request,
            actor: self.target.label_actor(self.actor),
        };
        let began_in = held.begin(self.isolation, label).await;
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
            duration_ms: began_in.as_ref().ok().map(|d| millis(*d)),
            began_nothing: began_in.is_err(),
        };
        if let Err(failure) = self.log.finish(entry, &ending).await {
            self.unlogged(&failure);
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
                self.unlogged(&failure);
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
        let duration_ms = Some(millis(started.elapsed()));
        // What it committed is shipped to the Change history once it is
        // answered: asked for now, not waited for (blackbox/CONTRACT.md,
        // "Shipping: When").
        if commit
            && !aborted
            && ended.is_ok()
            && self.target.name().is_none()
            && let Some(name) = super::application_name(&self.in_flight)
        {
            self.own.ship(&name);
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
            duration_ms,
            began_nothing: false,
        };
        if let Err(failure) = self.log.finish(entry, &ending).await {
            self.unlogged(&failure);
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
            self.unlogged(&failure);
        }
    }

    /// A record of an entry that could not be written or completed. It
    /// carries no request id: it may come after its request ended.
    fn unlogged(&self, error: &crate::platform_db::DbError) {
        log::report(&OperationLogFailed {
            application: &self.in_flight.application,
            resource: self.target.name(),
            own_database: self.target.name().is_none(),
            error: error.to_string(),
        });
    }
}

fn millis(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}
