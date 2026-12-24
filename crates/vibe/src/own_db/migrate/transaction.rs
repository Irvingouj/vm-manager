//! This module alone owns a run's write transaction. Application statements
//! borrow it. Finishing requires the verified record, pending structure,
//! comparison turn and a role with its password removed.

use std::ops::ControlFlow;
use std::time::Duration;

use tokio::sync::MutexGuard;
use tokio::time::Instant;
use tokio_postgres::error::{Severity, SqlState};
use tokio_postgres::{Error, IsolationLevel};

use crate::executor::RewriteToken;
use crate::platform_db::{Client, Transaction};

use super::plan::{Evidence, Pending};
use super::{
    Budget, CLOSE_TIMEOUT, Deployment, FromRow, Learnt, MIGRATIONS_LOCK, Migration, OwnDatabases,
    Problem, REWRITE_END, Ran, Rewrites, Round, Session, StructureNotKept, TransactionKey,
    ensure_time, failed, log, read_record, record_digest, steps, structure_rows, timed_out,
    unavailable, within,
};

/// A lost reply must leave time for closing the migration role.
const RECOVERY_LIMIT: Duration = Duration::from_secs(2);

async fn lock(transaction: &Transaction<'_>) -> Result<(), Error> {
    transaction
        .execute(
            "SELECT pg_catalog.pg_advisory_xact_lock($1)",
            &[&MIGRATIONS_LOCK],
        )
        .await?;
    Ok(())
}

pub(super) async fn attempt(
    client: &mut Client,
    databases: &OwnDatabases,
    deployment: &Deployment<'_>,
    learnt: &Learnt,
    round: Round,
) -> Result<Ran, Problem> {
    let Some(locked) = Locked::begin(client, deployment).await? else {
        return Ok(Ran::Current);
    };
    let applied = match locked.apply(learnt, round).await? {
        ControlFlow::Break(found) => return Ok(Ran::Learnt(found)),
        ControlFlow::Continue(applied) => applied,
    };
    let verified = applied.verify().await?;
    verified
        .store_and_close_role(databases)
        .await?
        .finish()
        .await?;
    Ok(Ran::Committed)
}

struct Owner<'c> {
    transaction: Transaction<'c>,
    budget: Budget,
}

struct Locked<'c, 'a> {
    owner: Owner<'c>,
    deployment: &'a Deployment<'a>,
    pending: Pending<'a>,
    key: TransactionKey,
}

impl<'c, 'a> Locked<'c, 'a> {
    async fn begin(
        client: &'c mut Client,
        deployment: &'a Deployment<'a>,
    ) -> Result<Option<Self>, Problem> {
        let budget = Budget {
            deadline: deployment.deadline,
            cancel: client.cancel_token(),
        };
        let transaction = budget.host(client.transaction()).await?;
        budget.host(lock(&transaction)).await?;
        let applied = budget.host(read_record(&transaction)).await?;
        let Some(pending) = deployment.plan.under_lock(&applied)? else {
            // Nothing to write. Release the lock with this transaction.
            return Ok(None);
        };
        let row = budget
            .host(transaction.query_one("SELECT vm.transaction_key() AS transaction_key", &[]))
            .await?;
        let key = TransactionKey::from_row(&row).map_err(|e| unavailable(&e))?;
        Ok(Some(Self {
            owner: Owner {
                transaction,
                budget,
            },
            deployment,
            pending,
            key,
        }))
    }

    fn session(&self) -> Session<'_> {
        Session {
            transaction: &self.owner.transaction,
            budget: &self.owner.budget,
            key: &self.key,
            deployment: self.deployment,
        }
    }

    /// Knowledge from this run is usable only after rollback. A run
    /// which learnt something cannot enter the record-writing stage.
    async fn apply(
        self,
        learnt: &Learnt,
        round: Round,
    ) -> Result<ControlFlow<Learnt, Applied<'c, 'a>>, Problem> {
        let session = self.session();
        let mut rewrites = Rewrites {
            learnt,
            round,
            found: Learnt::new(),
        };
        let mut last = self.pending.first();
        let mut token = session.migrate(last, &mut rewrites).await?;
        for next in self.pending.rest() {
            last = next;
            token = session.migrate(last, &mut rewrites).await?;
        }
        if !rewrites.found.is_empty() {
            self.owner
                .budget
                .host(self.owner.transaction.rollback())
                .await?;
            return Ok(ControlFlow::Break(rewrites.found));
        }
        Ok(ControlFlow::Continue(Applied {
            locked: self,
            last: last.migration(),
            token,
        }))
    }
}

struct Applied<'c, 'a> {
    locked: Locked<'c, 'a>,
    last: &'a Migration,
    token: RewriteToken,
}

impl<'c, 'a> Applied<'c, 'a> {
    async fn verify(self) -> Result<Verified<'c, 'a>, Problem> {
        let session = self.locked.session();
        let transaction = session.transaction;
        let budget = session.budget;
        // Erase the run's rewrite state before recording as the platform.
        budget
            .migration(
                self.last,
                transaction.query_one(REWRITE_END, &[&self.token.as_parameter()]),
            )
            .await?;
        session.platform(None).await?;
        for entry in self.locked.pending.iter() {
            let position = i32::try_from(entry.position()).map_err(|_| {
                Problem::internal(
                    steps::MIGRATE.said("applying migrations: more than 2^31 of them"),
                )
            })?;
            let migration = entry.migration();
            budget
                .migration(
                    migration,
                    transaction.execute(
                        "SELECT vm.record_migration($1, $2, $3)",
                        &[&position, &migration.name, &migration.sql],
                    ),
                )
                .await?;
        }
        let record = budget.host(read_record(transaction)).await?;
        self.locked.pending.verify(&record)?;
        Ok(Verified {
            owner: self.locked.owner,
            deployment: self.locked.deployment,
            last: self.last,
            pending: self.locked.pending,
            digest: record_digest(record.iter().map(|row| &row.recorded)),
        })
    }
}

struct Verified<'c, 'a> {
    owner: Owner<'c>,
    deployment: &'a Deployment<'a>,
    last: &'a Migration,
    pending: Pending<'a>,
    digest: String,
}

impl<'c, 'a> Verified<'c, 'a> {
    async fn store_and_close_role(
        self,
        databases: &'a OwnDatabases,
    ) -> Result<ReadyToCommit<'c, 'a>, Problem> {
        let Self {
            owner,
            deployment,
            last,
            pending,
            digest,
        } = self;
        let known = deployment.known;
        let structure = owner
            .budget
            .host(structure_rows(&owner.transaction))
            .await?;
        // A later comparison can settle a crash by the record, but must
        // not decide while we can still commit.
        let comparing = tokio::time::timeout_at(owner.budget.deadline, known.comparing.lock())
            .await
            .map_err(|_| timed_out())?;
        tokio::time::timeout_at(
            owner.budget.deadline,
            databases.keep_pending(known.number, &structure, &digest),
        )
        .await
        .map_err(|_| timed_out())??;
        // The last statement. A password set by a migration must never
        // be usable once its changes are visible.
        owner
            .budget
            .host(
                owner
                    .transaction
                    .batch_execute("ALTER ROLE CURRENT_USER PASSWORD NULL"),
            )
            .await?;
        Ok(ReadyToCommit {
            owner,
            last,
            pending,
            settlement: Settlement {
                deployment,
                databases,
                digest,
                _comparing: comparing,
            },
        })
    }
}

struct ReadyToCommit<'c, 'a> {
    owner: Owner<'c>,
    last: &'a Migration,
    pending: Pending<'a>,
    settlement: Settlement<'a>,
}

/// The reply determines what we can tell the sender. A fresh reading
/// can resolve the database state without changing that answer.
enum Commit {
    Acknowledged,
    RolledBack(Problem),
    Uncertain(Problem),
}

impl Commit {
    fn reply(result: Option<Result<(), Error>>, last: &Migration) -> Self {
        match result {
            Some(Ok(())) => Self::Acknowledged,
            Some(Err(error)) if rejected(&error) => Self::RolledBack(failed(last, &error)),
            Some(Err(error)) => Self::Uncertain(unavailable(&error)),
            None => Self::Uncertain(Problem::timed_out(steps::MIGRATE, super::MIGRATION_TIMEOUT)),
        }
    }
}

/// A FATAL response can arrive after local commit. A connection error
/// (SQLSTATE class 08) or unknown statement completion says nothing about
/// rollback either. Never expose a disconnect message as a migration error.
fn rejected(error: &Error) -> bool {
    error.as_db_error().is_some_and(|db| {
        db.parsed_severity() == Some(Severity::Error)
            && !db.code().code().starts_with("08")
            && !matches!(
                *db.code(),
                SqlState::T_R_STATEMENT_COMPLETION_UNKNOWN
                    | SqlState::ADMIN_SHUTDOWN
                    | SqlState::CRASH_SHUTDOWN
                    | SqlState::CANNOT_CONNECT_NOW
            )
    })
}

impl ReadyToCommit<'_, '_> {
    async fn finish(self) -> Result<(), Problem> {
        let budget = self.owner.budget;
        ensure_time(budget.deadline)?;
        let reply = within(
            budget.deadline,
            &budget.cancel,
            self.owner.transaction.commit(),
        )
        .await;
        match Commit::reply(reply, self.last) {
            Commit::Acknowledged => {
                self.settlement.settle(Instant::now() + CLOSE_TIMEOUT).await;
                Ok(())
            }
            Commit::RolledBack(problem) => Err(problem),
            Commit::Uncertain(problem) => {
                let until = budget.deadline.min(Instant::now() + RECOVERY_LIMIT);
                self.settlement.reconcile(&self.pending, until).await;
                Err(problem)
            }
        }
    }
}

/// Keep comparisons out between the pending write and the end of any
/// recovery attempt. A digest qualifies every promotion of pending data.
struct Settlement<'a> {
    deployment: &'a Deployment<'a>,
    databases: &'a OwnDatabases,
    digest: String,
    _comparing: MutexGuard<'a, ()>,
}

impl Settlement<'_> {
    async fn reconcile(&self, pending: &Pending<'_>, until: Instant) {
        if ensure_time(until).is_err() {
            return;
        }
        let evidence = match tokio::time::timeout_at(until, self.read_back(pending)).await {
            Ok(Ok(evidence)) => evidence,
            Ok(Err(_)) | Err(_) => Evidence::Inconclusive,
        };
        match evidence {
            Evidence::Complete => self.settle(until).await,
            // A rollback leaves the previous structure in force. An
            // inconclusive read leaves the digest for a later comparison.
            Evidence::Previous | Evidence::Inconclusive => {}
        }
    }

    async fn read_back(&self, pending: &Pending<'_>) -> Result<Evidence, Problem> {
        let known = self.deployment.known;
        let names = self.databases.names(known.number)?;
        let mut connection = self.databases.connect_platform(&names, known).await?;
        let transaction = connection
            .client_mut()
            .build_transaction()
            .isolation_level(IsolationLevel::ReadCommitted)
            .read_only()
            .start()
            .await
            .map_err(|e| unavailable(&e))?;
        // The previous session may still be committing. The snapshot
        // for the record must be taken after the lock wait has ended.
        lock(&transaction).await.map_err(|e| unavailable(&e))?;
        let record = read_record(&transaction)
            .await
            .map_err(|e| unavailable(&e))?;
        transaction.rollback().await.map_err(|e| unavailable(&e))?;
        Ok(pending.evidence(&record))
    }

    async fn settle(&self, until: Instant) {
        let known = self.deployment.known;
        let remaining = until.saturating_duration_since(Instant::now());
        let timed_out = || Problem::timed_out(steps::STRUCTURE_KEEP, remaining);
        let settled = if remaining.is_zero() {
            Err(timed_out())
        } else {
            tokio::time::timeout_at(
                until,
                self.databases.settle_pending(known.number, &self.digest),
            )
            .await
            .unwrap_or_else(|_| Err(timed_out()))
        };
        match settled {
            Ok(()) => known.mark_compared(),
            Err(problem) => log::report(&StructureNotKept {
                application: self.deployment.application.as_str(),
                problem: problem.step(),
            }),
        }
    }
}
