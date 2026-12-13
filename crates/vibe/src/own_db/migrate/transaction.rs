//! This module alone owns a run's write transaction. Application statements
//! borrow it. Finishing requires the verified record, pending structure,
//! comparison turn and a role with its password removed.

use std::ops::ControlFlow;

use tokio::sync::MutexGuard;

use crate::executor::RewriteToken;
use crate::platform_db::{Client, Transaction};

use super::plan::Pending;
use super::{
    Budget, CLOSE_TIMEOUT, Deployment, FromRow, Learnt, MIGRATIONS_LOCK, Migration, OwnDatabases,
    Problem, REWRITE_END, Ran, Rewrites, Round, Session, StructureNotKept, TransactionKey, log,
    read_record, record_digest, steps, structure_rows, timed_out, unavailable,
};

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
        budget
            .host(transaction.execute(
                "SELECT pg_catalog.pg_advisory_xact_lock($1)",
                &[&MIGRATIONS_LOCK],
            ))
            .await?;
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
            digest: record_digest(record.iter().map(|row| &row.recorded)),
        })
    }
}

struct Verified<'c, 'a> {
    owner: Owner<'c>,
    deployment: &'a Deployment<'a>,
    last: &'a Migration,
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
            deployment,
            databases,
            last,
            digest,
            _comparing: comparing,
        })
    }
}

struct ReadyToCommit<'c, 'a> {
    owner: Owner<'c>,
    deployment: &'a Deployment<'a>,
    databases: &'a OwnDatabases,
    last: &'a Migration,
    digest: String,
    _comparing: MutexGuard<'a, ()>,
}

impl ReadyToCommit<'_, '_> {
    async fn finish(self) -> Result<(), Problem> {
        // Attribute any deferred failure to the last migration. For an
        // unknown result the pending comparison stays in place.
        self.owner
            .budget
            .migration(self.last, self.owner.transaction.commit())
            .await?;
        let known = self.deployment.known;
        let settled = tokio::time::timeout(
            CLOSE_TIMEOUT,
            self.databases.settle_pending(known.number, &self.digest),
        )
        .await
        .unwrap_or_else(|_| Err(Problem::timed_out(steps::STRUCTURE_KEEP, CLOSE_TIMEOUT)));
        match settled {
            Ok(()) => known.mark_compared(),
            Err(problem) => log::report(&StructureNotKept {
                application: self.deployment.application.as_str(),
                problem: problem.step(),
            }),
        }
        Ok(())
    }
}
