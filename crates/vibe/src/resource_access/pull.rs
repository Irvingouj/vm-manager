//! A structure pull needs a current Grant. Database access additionally
//! requires a place on this Resource and a started Operation log entry.

use std::sync::Arc;
use std::time::Duration;

use authz::AccessLevel;
use tokio::sync::oneshot;
use tokio::time::Instant;

use super::{OperationLogUnwritten, ReadProblem, held};
use crate::log;
use crate::oplog::{Ending, OperationLog, Outcome, Pull};
use crate::platform_db::{Client, DbError, PlatformDatabase, Transaction, statement_timeout};
use crate::request_id::RequestId;
use crate::resource_name::ResourceName;
use crate::resources::{Resource, ResourceKind, Resources};
use crate::structure;
use crate::user::User;
use crate::who::NamedView;

pub(crate) enum PullProblem {
    Read(ReadProblem),
    NoGrant { contact: String },
    Busy,
    Failed(structure::Failed),
}

impl From<ReadProblem> for PullProblem {
    fn from(problem: ReadProblem) -> Self {
        Self::Read(problem)
    }
}

impl From<DbError> for PullProblem {
    fn from(error: DbError) -> Self {
        Self::Read(ReadProblem::Database(error))
    }
}

/// Only the API knows the final JSON size. Its encoder returns TooLarge
/// before the Operation log is completed.
pub(crate) enum Structure<'a> {
    Storage {
        level: AccessLevel,
        contact: &'a str,
    },
    Database {
        level: AccessLevel,
        contact: &'a str,
        pulled: &'a structure::Pulled,
    },
}

struct Grant {
    level: AccessLevel,
    through: NamedView<'static>,
}

struct Started<'a> {
    database: &'a PlatformDatabase,
    log: &'a OperationLog,
    id: i64,
    resource: &'a Resource,
    level: AccessLevel,
}

struct Database<'a> {
    started: Started<'a>,
    places: Arc<structure::Places>,
}

impl Resources {
    pub(crate) async fn pull<T: Send + 'static>(
        &self,
        log: &Arc<OperationLog>,
        user: &User,
        request: &RequestId,
        name: &ResourceName,
        encode: impl FnOnce(&ResourceName, Structure<'_>) -> Result<T, structure::Failed>
        + Send
        + 'static,
    ) -> Result<T, PullProblem> {
        let resource = self.known(name).await?;
        // The signed User is requesting Structure on this registered
        // Resource, outside any Application. These are the fixed inputs to
        // authz::decide. Its remaining test is held >= Structure (the
        // least level), with the same winner and tie order as authz::held.
        let grant = held(
            &resource,
            user,
            &user.group_names(),
            &self.membership(),
            |held| Grant {
                level: held.level,
                // The Operation log uses this identity after releasing the Grant lock.
                through: NamedView::of_holder(held.through).into_owned(),
            },
        )?;
        let Some(grant) = grant.filter(|grant| grant.level >= AccessLevel::Structure) else {
            log.refused_structure(&Pull {
                request: request.as_str(),
                user: &user.id,
                resource: name,
                through: None,
            })
            .await?;
            return Err(PullProblem::NoGrant {
                contact: resource.contact().to_string(),
            });
        };
        // Attempt admission before the entry. Even a busy pull gets its
        // own started and finished entry, with no duration.
        let place = match resource.kind {
            ResourceKind::Storage => Admission::Storage,
            ResourceKind::Postgres => match resource.pulling().zip(self.pull_place()) {
                Some((resource, installation)) => {
                    Admission::Database(Arc::new(structure::Places {
                        _resource: resource,
                        _installation: installation,
                    }))
                }
                None => Admission::Busy,
            },
        };
        // Own both writes before sending the INSERT: cancellation while
        // Postgres returns the id must not strand an unfinished entry.
        let log = Arc::clone(log);
        let request = request.shared();
        // Only the id is needed after the caller goes away, not its Groups.
        let user = user.id.clone();
        let (mut reply, answer) = oneshot::channel();
        let database = self.pull_database();
        self.own_pull(async move {
            let pull = Pull {
                request: &request,
                user: &user,
                resource: &resource.name,
                through: Some(&grant.through),
            };
            let outcome = match log.begin_structure(&pull).await {
                Ok(id) => {
                    let started = Started {
                        database: &database,
                        log: &log,
                        id,
                        resource: &resource,
                        level: grant.level,
                    };
                    started
                        .run(place, &mut reply, |view| encode(&resource.name, view))
                        .await
                }
                Err(error) => Err(error.into()),
            };
            let _delivered = reply.send(outcome);
        })?;
        // Start, publication and a possible failure record each have
        // their own write deadline in addition to the catalog read.
        let wait = structure::PULL_TIME + 3 * crate::oplog::WRITE_TIMEOUT + Duration::from_secs(1);
        tokio::time::timeout(wait, answer)
            .await
            .map_err(|_| DbError::timed_out("waiting for a structure pull", wait))?
            .map_err(|_| DbError::closed())?
    }
}

enum Admission {
    Storage,
    Busy,
    Database(Arc<structure::Places>),
}

impl Started<'_> {
    async fn run<T>(
        self,
        place: Admission,
        reply: &mut oneshot::Sender<Result<T, PullProblem>>,
        encode: impl FnOnce(Structure<'_>) -> Result<T, structure::Failed>,
    ) -> Result<T, PullProblem> {
        match place {
            Admission::Storage => {
                let began = Instant::now();
                let answer = encode(Structure::Storage {
                    level: self.level,
                    contact: &self.resource.contact(),
                });
                self.complete(answer, began.elapsed()).await
            }
            Admission::Busy => {
                self.finish(Some(structure::BUSY), None).await;
                Err(PullProblem::Busy)
            }
            Admission::Database(places) => {
                Database {
                    started: self,
                    places,
                }
                .read(reply, encode)
                .await
            }
        }
    }
}

impl Database<'_> {
    async fn read<T>(
        self,
        reply: &mut oneshot::Sender<Result<T, PullProblem>>,
        encode: impl FnOnce(Structure<'_>) -> Result<T, structure::Failed>,
    ) -> Result<T, PullProblem> {
        let resource = self.started.resource;
        let began = Instant::now();
        let result = match resource.structure_and_roles() {
            // Only the read observes disconnection. Both log writes run
            // to completion under their own deadlines.
            Some(target) => {
                structure::pull(
                    &self.places,
                    &target.pool,
                    &resource.name,
                    &target.read_role,
                    target.write_role.as_deref(),
                    reply.closed(),
                )
                .await
            }
            None => Err(structure::Failed::Unavailable),
        };
        // Measure the pull itself. Encoding can still turn a database
        // result into a refusal at the byte bound.
        let took = began.elapsed();
        let pulled = match result {
            Ok(pulled) => pulled,
            Err(error) => return self.started.complete(Err(error), took).await,
        };
        let answer = match encode(Structure::Database {
            level: self.started.level,
            contact: &resource.contact(),
            pulled: &pulled,
        }) {
            Ok(answer) => answer,
            Err(error) => return self.started.complete(Err(error), took).await,
        };
        if let Err(error) = self.started.publish(&pulled, took).await {
            self.started
                .finish(Some(structure::Failed::Unavailable.word()), Some(took))
                .await;
            return Err(error.into());
        }
        Ok(answer)
    }
}

impl Started<'_> {
    /// Publish only after the API accepts the encoded size. Overlapping
    /// pulls are ordered by their started entries, never by how long a
    /// definition takes to build. Both remain usable as build baselines.
    async fn publish(&self, pulled: &structure::Pulled, took: Duration) -> Result<(), DbError> {
        let limit = crate::oplog::WRITE_TIMEOUT;
        let deadline = Instant::now() + limit;
        let timed_out = || DbError::timed_out("recording a structure pull", limit);
        let save = self.database.pool().run(async |client: &mut Client| {
            // Dropping the transaction on error or cancellation rolls
            // back both writes. No COMMIT is sent after a late statement.
            let tx = client.transaction().await?;
            tx.batch_execute(statement_timeout(limit).sql()).await?;
            self.observe(&tx, pulled).await?;
            OperationLog::allow_structure(&tx, self.id, took).await?;
            // A ready statement can win timeout_at on the same poll.
            // Give the deadline priority before polling COMMIT.
            tokio::select! {
                biased;
                () = tokio::time::sleep_until(deadline) => Err(timed_out()),
                result = tx.commit() => result.map_err(DbError::from),
            }
        });
        tokio::time::timeout_at(deadline, save)
            .await
            .map_err(|_| timed_out())?
    }

    async fn observe(
        &self,
        tx: &Transaction<'_>,
        pulled: &structure::Pulled,
    ) -> Result<(), DbError> {
        tx.execute(
            "WITH saved AS (
               INSERT INTO pulled_structures(resource_id, fingerprint, snapshot)
               VALUES ($1, $2, $3) ON CONFLICT DO NOTHING
             )
             INSERT INTO latest_pulls(resource_id, fingerprint, pull_id)
             VALUES ($1, $2, $4)
             ON CONFLICT (resource_id) DO UPDATE
             SET fingerprint = excluded.fingerprint, pull_id = excluded.pull_id
             WHERE latest_pulls.pull_id < excluded.pull_id",
            &[
                &self.resource.id(),
                &pulled.fingerprint.as_str(),
                &pulled.snapshot,
                &self.id,
            ],
        )
        .await?;
        // Either insert may legitimately affect zero rows: a repeated
        // fingerprint or a newer pull already published. Check both
        // postconditions before allowing the Operation log entry.
        tx.query_one(
            "SELECT p.pull_id FROM latest_pulls p JOIN pulled_structures s USING (resource_id)
              WHERE p.resource_id = $1 AND s.fingerprint = $2
                AND (p.pull_id > $3 OR (p.pull_id = $3 AND p.fingerprint = $2))",
            &[&self.resource.id(), &pulled.fingerprint.as_str(), &self.id],
        )
        .await?;
        Ok(())
    }

    async fn complete<T>(
        self,
        answer: Result<T, structure::Failed>,
        took: Duration,
    ) -> Result<T, PullProblem> {
        let error = answer.as_ref().err();
        let duration = (error != Some(&structure::Failed::Unavailable)).then_some(took);
        self.finish(error.map(|failed| failed.word()), duration)
            .await;
        answer.map_err(PullProblem::Failed)
    }

    async fn finish(self, error: Option<&'static str>, duration: Option<Duration>) {
        let result = if let Some(error) = error {
            self.log.fail_structure(self.id, error, duration).await
        } else {
            // Storage pulls have no database observation to publish.
            let ending = Ending {
                outcome: Outcome::Allowed,
                error: None,
                rows: None,
                duration,
                began_nothing: false,
            };
            self.log.finish(self.id, &ending).await
        };
        if let Err(error) = result {
            log::report(&OperationLogUnwritten {
                resource: &self.resource.name,
                error: error.to_string(),
            });
        }
    }
}
