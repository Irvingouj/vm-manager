//! Statements, transactions and history. Each operation checks the
//! current Grants before it can use a connection.

use super::accounting::{ANSWER_WAIT, Admission, Audit, Authorized, Intent};
use super::args::{
    self, Args, Begin, Call, HistoryAsked, Resolved, Target, read_end, read_history,
};
use super::vocabulary::{FailureKind, LimitWord};
use super::{
    Activity, Busy, Decision, Failed, Guard, InFlight, On, OperationsBusy, Refusal, RequestEnd,
    ResourceCalls, Said, malformed, request, transaction, wire,
};
use crate::check;
use crate::executor::{
    Affected, Failure, Finish, Held, Label, Level, Outcome, Param, Pool, Values,
};
use crate::log;
use crate::oplog::{self, Ending, Operation};
use crate::own_db::{HistoryAnswer, HistoryRead, OwnDatabases};
use crate::platform_db::Verbatim;
use crate::shares::{Budget, Holding};
use crate::statement;
use authz::AccessLevel;
use std::{sync::Arc, time::Duration};
use tokio::sync::{mpsc, oneshot};

/// The longest a `history` read may take, the shipment before it included
/// (blackbox/CONTRACT.md, "Reading: the operation `history`: Limits").
const HISTORY_TIME: Duration = Duration::from_secs(10);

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

/// The most bytes of results the program holds at once.
pub const RESULTS_HELD: u64 = 256 * 1024 * 1024;

/// Of them, the most one Application holds; exactly that is taken.
pub const RESULTS_SHARE: u64 = 64 * 1024 * 1024;

/// What of a message to the engine process a result's rows may take as
/// JSON: the boundary's bound on a message less room for the rest of the
/// answer (its columns, its counts) and the frame's head.
const ROWS_IN_A_MESSAGE: usize = vibe_protocol::wire::MAX_FRAME_BYTES - 1024 * 1024;

/// JSON writes a byte of a result as at most this many (a control
/// character as `\u00XX`); a cell's and a row's own bytes on the wire (their
/// lengths) cover the quotes, commas and brackets around them.
const JSON_PER_BYTE: u64 = 6;

/// `outcome`, a result whose answer would pass one message to the engine
/// process made a result past `statement-size` (blackbox/CONTRACT.md,
/// "What the program holds of results at once": `limit` `bytes`, its entry
/// `failed` `bytes`): asked before the entry is completed, so the two say
/// the same, and before anything is written, so the exchange is not
/// broken. The rows are written to nowhere, and only when the bytes that
/// arrived could make an answer that large.
fn within_message(outcome: Outcome, results: &Holding) -> Outcome {
    let Ok(rows) = &outcome.result else {
        return outcome;
    };
    let room = u64::try_from(ROWS_IN_A_MESSAGE).unwrap_or(u64::MAX);
    if results.bytes().saturating_mul(JSON_PER_BYTE) <= room
        || vibe_protocol::wire::json_fits(&rows.rows, ROWS_IN_A_MESSAGE)
    {
        return outcome;
    }
    Outcome {
        result: Err(Failure::Limit(crate::executor::Limit::Bytes)),
        ..outcome
    }
}

pub(super) struct Database {
    pub(super) shared: ResourceCalls,
    pub(super) own: Arc<OwnDatabases>,
    pub(super) results: Arc<Budget>,
}

#[derive(Clone, Copy)]
pub(super) enum Command {
    Query,
    Execute,
    Infer,
    Begin,
    Commit,
    Rollback,
    History,
}

impl Database {
    pub(super) fn operate(
        &self,
        command: Command,
        in_flight: &Arc<InFlight>,
        activity: Activity,
        args: &Args,
        held: Guard,
    ) -> Decision {
        match command {
            Command::Query => self.on_database(Some(Kind::Query), in_flight, activity, args, held),
            Command::Execute => {
                self.on_database(Some(Kind::Execute), in_flight, activity, args, held)
            }
            Command::Infer => self.on_database(None, in_flight, activity, args, held),
            Command::History => self.history(in_flight, activity, args, held),
            Command::Begin => self.begin(in_flight, activity, args, held),
            Command::Commit => self.end(in_flight, activity, args, held, Finish::Commit),
            Command::Rollback => self.end(in_flight, activity, args, held, Finish::Rollback),
        }
    }

    fn on_database(
        &self,
        // `None` for an `sql` call: the statement says what it is.
        kind: Option<Kind>,
        in_flight: &Arc<InFlight>,
        activity: Activity,
        args: &Args,
        held: Guard,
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
                return self
                    .in_transaction(kind, in_flight, activity, call, parsed, held)
                    .of_operation(kind.operation());
            }
            Target::Own => Resolved::Own,
            Target::Resource(name) => Resolved::Resource(name),
        };
        let actor = call.actor;
        let decision = self.shared.authorize(
            in_flight,
            activity,
            Intent {
                actor,
                target,
                needed: kind.needed(),
                operation: kind.operation(),
                statement: parsed.without_values(call.sql),
                transaction: None,
            },
            held,
        );
        let authorized = match decision {
            Ok(authorized) => authorized,
            Err(decision) => return decision.of_operation(kind.operation()),
        };
        let statement = Statement::new(kind, call, parsed, Arc::clone(&self.results));
        let own = Arc::clone(&self.own);
        self.shared
            .run_authorized(authorized, move |audit| Work { audit, statement }.run(own))
            .of_operation(kind.operation())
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
        held: Guard,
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
            None => Resolved::Own,
            Some(name) => Resolved::Resource(name),
        };
        // In a `write` transaction a `query` runs as the write login in a
        // read-write transaction, where it could write: it needs `write`.
        let needed = kind.needed().max(found.access);
        let authorized = match self.shared.authorize(
            in_flight,
            activity,
            Intent {
                actor: found.actor,
                target,
                needed,
                operation: kind.operation(),
                statement: parsed.without_values(call.sql),
                transaction: Some(found.id),
            },
            held,
        ) {
            Ok(authorized) => authorized,
            Err(decision) => return decision,
        };
        let work = Work {
            audit: authorized.into_audit(),
            statement: Statement::new(kind, call, parsed, Arc::clone(&self.results)),
        };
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
        held: Guard,
    ) -> Decision {
        let begin = match Begin::read(args) {
            Ok(begin) => begin,
            Err(_) if activity.has_ended() => return Decision::refused(&Refusal::no_request()),
            Err(problem) => return malformed(problem.words()),
        };
        let authorized = match self.shared.authorize(
            in_flight,
            activity,
            Intent {
                actor: begin.actor,
                target: begin.target,
                needed: begin.access,
                operation: Operation::Begin,
                statement: "begin".to_owned(),
                transaction: None,
            },
            held,
        ) {
            Ok(authorized) => authorized,
            Err(decision) => return decision,
        };
        let reserved = in_flight.transactions.reserve(
            &self.shared.operations,
            authorized.target().name(),
            begin.actor,
            begin.access,
        );
        let made = match reserved {
            transaction::Reserved::Made(made) => made,
            // The request ended meanwhile.
            transaction::Reserved::Ended => return Decision::refused(&Refusal::no_request()),
            transaction::Reserved::Full => {
                return self.shared.run_authorized(authorized, |work| async move {
                    work.failed_unsent(Failed::limit(LimitWord::Transactions))
                        .await
                });
            }
            transaction::Reserved::ProgramFull | transaction::Reserved::NoRandomness => {
                return self.shared.run_authorized(authorized, |work| async move {
                    work.failed_unsent(Failed::unavailable()).await
                });
            }
        };
        let level = match begin.access {
            AccessLevel::Write => Level::Write,
            AccessLevel::Read | AccessLevel::Structure => Level::Read,
        };
        let work = authorized.into_audit();
        let opened = transaction::Opened {
            _place: made.place,
            id: made.id,
            in_flight: work.in_flight,
            actor: begin.actor,
            target: work.target,
            level,
            isolation: begin.isolation,
            log: work.log,
            own: Arc::clone(&self.own),
        };
        let (began, answer) = oneshot::channel();
        self.shared
            .operations
            .spawn(transaction::run(opened, made.commands, began));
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
        _held: Guard,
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
        held: Guard,
    ) -> Decision {
        let HistoryAsked { actor, read } = match read_history(args) {
            Ok(read) => read,
            Err(_) if activity.has_ended() => return Decision::refused(&Refusal::no_request()),
            Err(problem) => return malformed(problem.words()),
        };
        let authorized = match self.shared.authorize(
            in_flight,
            activity,
            Intent {
                actor,
                target: Resolved::Own,
                needed: AccessLevel::Read,
                operation: Operation::History,
                statement: format!("history \"{}\".\"{}\"", read.schema, read.table),
                transaction: None,
            },
            held,
        ) {
            Ok(authorized) => authorized,
            Err(decision) => return decision,
        };
        let own = Arc::clone(&self.own);
        self.shared
            .operations
            .history(authorized, move |work, admission| async move {
                work.read_history(&admission, &own, &read).await
            })
    }
}

/// Only a query or execute can own SQL, parameters and a result reservation.
struct Statement {
    kind: Kind,
    sql: String,
    params: Vec<Param>,
    values: Values,
    parsed: statement::Parsed,
    results: Arc<Budget>,
}

impl Statement {
    fn new(kind: Kind, call: Call<'_>, parsed: statement::Parsed, results: Arc<Budget>) -> Self {
        Self {
            kind,
            // The operation can outlive the engine call that lent its SQL.
            sql: call.sql.to_owned(),
            params: call.params,
            values: call.values,
            parsed,
            results,
        }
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
}

impl Kind {
    fn operation(self) -> Operation {
        match self {
            Self::Query => Operation::Query,
            Self::Execute => Operation::Execute,
        }
    }

    fn needed(self) -> AccessLevel {
        match self {
            Self::Query => AccessLevel::Read,
            Self::Execute => AccessLevel::Write,
        }
    }
}

/// A statement with its own checked Grant, including inside a transaction.
pub(super) struct Work {
    audit: Audit,
    statement: Statement,
}

impl Work {
    async fn run(self, own: Arc<OwnDatabases>) -> Said {
        let pool: Arc<Pool> = match &self.audit.target {
            On::Resource { resource: None, .. } | On::Private(_) => {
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
                    return self.audit.failed_unsent(Failed::unavailable()).await;
                }
                match self.statement.kind {
                    Kind::Query => match resource.read_pool() {
                        Some(pool) => pool,
                        // Allowed means registered as a database: not reached.
                        None => return Failed::unavailable().into(),
                    },
                    Kind::Execute => match resource.write_pool() {
                        Some(pool) => pool,
                        None => {
                            return self.audit.failed_unsent(Failed::read_only_resource(
                                    "the Resource was registered without a write login, so nothing can be written to it: ask a Platform administrator to register its write login, or use query",
                                ))
                                .await;
                        }
                    },
                }
            }
            On::Own => {
                let level = if self.statement.kind == Kind::Execute {
                    Level::Write
                } else {
                    Level::Read
                };
                match own
                    .pool(self.audit.in_flight.facts.application(), level)
                    .await
                {
                    Some(pool) => pool,
                    None => return self.audit.failed_unsent(Failed::unavailable()).await,
                }
            }
        };
        if let Err(refused) = check::check_parsed(&self.statement.parsed) {
            return self.audit.failed_unsent(Failed::statement(&refused)).await;
        }
        let id = match self.audit.begin().await {
            Ok(id) => id,
            Err(said) => return said,
        };
        let label = Label {
            user: &self.audit.in_flight.facts.user().id,
            application: self.audit.in_flight.facts.application(),
            request: &self.audit.in_flight.facts.request,
            actor: self.audit.target.label_actor(self.audit.actor),
        };
        let level = match self.statement.kind {
            Kind::Query => Level::Read,
            Kind::Execute => Level::Write,
        };
        // Given up when its request ends or its Application is disabled
        // meanwhile, whether the code awaits it or not: what runs is
        // cancelled and the entry says why.
        let end = self.audit.in_flight.request_end(Activity::InFlight);
        // The result's place among what the program holds of results: it
        // grows as the rows arrive and travels with the answer until that
        // is written to the engine process.
        let results = Holding::new(
            &self.statement.results,
            self.audit.in_flight.facts.application(),
        );
        let ran = pool
            .run_until(
                level,
                &self.statement.sql,
                &self.statement.params,
                self.statement.values,
                label,
                Some(&results),
                &end,
            )
            .await;
        let outcome = match ran {
            Ok(outcome) => within_message(outcome, &results),
            Err(reason) => return self.audit.given_up(id, reason).await,
        };
        // What a write committed on the own database is shipped to the
        // Change history once it is answered: asked for now, not waited for
        // (blackbox/CONTRACT.md, "Shipping: When").
        if self.statement.kind == Kind::Execute
            && matches!(self.audit.target, On::Own)
            && outcome.result.is_ok()
        {
            own.ship(self.audit.in_flight.facts.application());
        }
        let ending = self.ending_of(&outcome);
        self.audit.finish(id, &ending).await;
        self.answer_of(outcome).holding(results)
    }
}

impl Audit {
    /// An operation given up for `reason` (its request ended, or its
    /// Application was disabled) after its entry `id` was begun: the entry
    /// is `failed` with the reason's word. The answer reaches no code when
    /// the request is over; a disabled Application's is the disabled
    /// answer.
    async fn given_up(&self, id: i64, reason: crate::executor::Cancelled) -> Said {
        let ending = Ending {
            outcome: oplog::Outcome::Failed,
            error: Some(reason.word()),
            rows: None,
            duration: None,
            began_nothing: false,
        };
        self.finish(id, &ending).await;
        transaction::ended_answer(reason)
    }
}

impl Authorized {
    /// `history`, allowed: its entry written before anything is read, the
    /// read ([`OwnDatabases::read_history`]) within [`HISTORY_TIME`],
    /// shipment included, and the entry completed with the number of
    /// changes answered.
    async fn read_history(
        &self,
        admission: &Admission,
        own: &OwnDatabases,
        read: &HistoryRead,
    ) -> Said {
        let audit = self.audit();
        let id = match audit.begin().await {
            Ok(id) => id,
            Err(said) => return said,
        };
        let started = tokio::time::Instant::now();
        let deadline = started + HISTORY_TIME;
        let end = audit.in_flight.request_end(Activity::InFlight);
        let facts = &audit.in_flight.facts;
        // Keep the places outside the timeout so even a timed-out query
        // retains both until its original entry has been completed.
        let mut places = None;
        let query = async {
            let pool = own
                .wait_for_shipment(facts.application(), deadline, &end)
                .await?;
            places = Some(admission.after_shipment(self).await?);
            // Own database authority depends only on the live request and
            // its disable signal. No Resource Grant participates.
            if end.has_ended() {
                return Err(Failure::Unavailable);
            }
            let label = Label {
                user: &facts.user().id,
                application: facts.application(),
                request: &facts.request,
                actor: Some(audit.actor.into()),
            };
            own.read_history(facts.application(), &pool, read, label, deadline, &end)
                .await
        };
        let read = tokio::time::timeout_at(deadline, query)
            .await
            .unwrap_or(Err(Failure::Limit(crate::executor::Limit::Time)));
        let answer = audit.finish_history(id, started, end, read).await;
        drop(places);
        answer
    }
}

impl Audit {
    async fn finish_history(
        &self,
        id: i64,
        started: tokio::time::Instant,
        end: RequestEnd<'_>,
        read: Result<HistoryAnswer, Failure>,
    ) -> Said {
        if read.is_err() && end.has_ended() {
            return self
                .given_up(id, request::ended_reason(&self.in_flight.stop))
                .await;
        }
        let duration = Some(started.elapsed());
        let (changes, answer, error) = match read {
            Ok(read) => (Some(read.changes), Said::changes(read.answer), None),
            Err(failure) => {
                let error = Failed::of_executor(&failure).entry_word().to_owned();
                let answer = Said::failure(&Failed::of_executor(&failure));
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
        self.finish(id, &ending).await;
        answer
    }
}

impl Work {
    /// A statement in its transaction, on the transaction's connection
    /// `held`: checked, logged and run as any statement is, its time cut at
    /// the transaction's `cap`. If the request ends (`end` says so) before
    /// or while it runs, it is given up. Answers what Application code
    /// receives, and what became of the transaction.
    pub(super) async fn run_in_transaction(
        self,
        held: &mut Held<'_>,
        cap: tokio::time::Instant,
        end: RequestEnd<'_>,
    ) -> transaction::After {
        if let Err(refused) = check::check_parsed(&self.statement.parsed) {
            let answer = self.audit.failed_unsent(Failed::statement(&refused)).await;
            return transaction::After::Open(answer);
        }
        let id = match self.audit.begin().await {
            Ok(id) => id,
            Err(said) => return transaction::After::Open(said),
        };
        let request_ended = Ending {
            outcome: oplog::Outcome::Failed,
            error: Some(request::ended_why(&self.audit.in_flight.stop)),
            rows: None,
            duration: None,
            began_nothing: false,
        };
        // The request may have ended while the entry was written: then
        // nothing is sent.
        if end.has_ended() {
            self.audit.finish(id, &request_ended).await;
            return transaction::After::Ended {
                answer: Failed::no_transaction().into(),
                why: request::ended_why(&self.audit.in_flight.stop),
            };
        }
        let written = Verbatim::as_written(&self.statement.sql);
        let results = Holding::new(
            &self.statement.results,
            self.audit.in_flight.facts.application(),
        );
        let ran = held
            .run_until(
                written.sql(),
                &self.statement.params,
                self.statement.values,
                cap,
                Some(&results),
                &end,
            )
            .await;
        let outcome = match ran {
            Ok(outcome) => {
                let outcome = within_message(outcome, &results);
                // A result too large for one message ends its transaction
                // as a result past `statement-size` does: rolled back, its
                // connection closed.
                if matches!(
                    outcome.result,
                    Err(Failure::Limit(crate::executor::Limit::Bytes))
                ) {
                    held.close();
                }
                outcome
            }
            Err(reason) => {
                // The request ended while the statement ran: the executor
                // cancelled it (and ended it from outside past the grace),
                // and the transaction is over.
                let ending = Ending {
                    error: Some(reason.word()),
                    ..request_ended
                };
                self.audit.finish(id, &ending).await;
                return transaction::After::Ended {
                    answer: Failed::no_transaction().into(),
                    why: reason.word(),
                };
            }
        };
        let ending = self.ending_of(&outcome);
        self.audit.finish(id, &ending).await;
        if held.is_open() {
            transaction::After::Open(self.answer_of(outcome).holding(results))
        } else {
            let why = match &outcome.result {
                Err(Failure::Limit(limit)) => wire::limit_word(*limit).word(),
                _ => FailureKind::Unavailable.word(),
            };
            transaction::After::Ended {
                answer: self.answer_of(outcome).holding(results),
                why,
            }
        }
    }

    /// How the operation's entry is completed, from its outcome.
    fn ending_of<'o>(&self, outcome: &'o Outcome) -> Ending<'o> {
        let duration = outcome.duration;
        match &outcome.result {
            Ok(rows) => Ending {
                outcome: oplog::Outcome::Allowed,
                error: None,
                rows: match self.statement.kind {
                    // The rows affected, as Postgres counted them.
                    Kind::Execute => rows
                        .affected
                        .or_else(|| u64::try_from(rows.rows.len()).ok()),
                    Kind::Query => u64::try_from(rows.rows.len()).ok(),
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
                if self.statement.kind == Kind::Execute {
                    Affected::Included
                } else {
                    Affected::Omitted
                },
                self.statement.values,
            )),
            Err(failure) => Said::failure(&Failed::of_executor(&failure)),
        }
    }
}
