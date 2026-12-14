//! A structure pull needs a current Grant. Database access additionally
//! requires a place on this Resource and a started Operation log entry.

use std::time::Duration;

use authz::AccessLevel;
use tokio::sync::SemaphorePermit;
use tokio::time::Instant;

use super::{OperationLogUnwritten, ReadProblem, held};
use crate::log;
use crate::oplog::{Ending, OperationLog, Outcome, Pull};
use crate::platform_db::DbError;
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
    log: &'a OperationLog,
    id: i64,
    resource: &'a Resource,
    level: AccessLevel,
}

struct Database<'a> {
    started: Started<'a>,
    _place: SemaphorePermit<'a>,
}

impl Resources {
    pub(crate) async fn pull<T>(
        &self,
        log: &OperationLog,
        user: &User,
        request: &RequestId,
        name: &ResourceName,
        encode: impl FnOnce(Structure<'_>) -> Result<T, structure::Failed>,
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
        let pull = Pull {
            request: request.as_str(),
            user: &user.id,
            resource: name,
            through: grant.as_ref().map(|grant| &grant.through),
        };
        let Some(grant) = grant
            .as_ref()
            .filter(|grant| grant.level >= AccessLevel::Structure)
        else {
            log.refused_structure(&pull).await?;
            return Err(PullProblem::NoGrant {
                contact: resource.contact().to_string(),
            });
        };
        // Attempt admission before the entry. Even a busy pull gets its
        // own started and finished entry, with no duration.
        let place = match resource.kind {
            ResourceKind::Storage => Admission::Storage,
            ResourceKind::Postgres => match resource.pulling() {
                Some(permit) => Admission::Database(permit),
                None => Admission::Busy,
            },
        };
        let started = Started {
            log,
            id: log.begin_structure(&pull).await?,
            resource: &resource,
            level: grant.level,
        };
        match place {
            Admission::Storage => {
                // The Storage pull measures only encoding, and touches no files.
                let began = Instant::now();
                let answer = encode(Structure::Storage {
                    level: started.level,
                    contact: &resource.contact(),
                });
                started.complete(answer, began.elapsed()).await
            }
            Admission::Busy => {
                started.finish(Some(structure::BUSY), None).await;
                Err(PullProblem::Busy)
            }
            Admission::Database(permit) => {
                Database {
                    started,
                    _place: permit,
                }
                .read(encode)
                .await
            }
        }
    }
}

enum Admission<'a> {
    Storage,
    Busy,
    Database(SemaphorePermit<'a>),
}

impl Database<'_> {
    async fn read<T>(
        self,
        encode: impl FnOnce(Structure<'_>) -> Result<T, structure::Failed>,
    ) -> Result<T, PullProblem> {
        let resource = self.started.resource;
        let began = Instant::now();
        let result = match resource.structure_and_roles() {
            Some(target) => {
                structure::pull(
                    &target.pool,
                    &resource.name,
                    &target.read_role,
                    target.write_role.as_deref(),
                )
                .await
            }
            None => Err(structure::Failed::Unavailable),
        };
        // Measure the pull itself. Encoding can still turn a database
        // result into a refusal at the byte bound.
        let took = began.elapsed();
        let answer = result.and_then(|pulled| {
            encode(Structure::Database {
                level: self.started.level,
                contact: &resource.contact(),
                pulled: &pulled,
            })
        });
        self.started.complete(answer, took).await
    }
}

impl Started<'_> {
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
        let ending = Ending {
            outcome: if error.is_some() {
                Outcome::Failed
            } else {
                Outcome::Allowed
            },
            error,
            rows: None,
            duration,
            began_nothing: false,
        };
        if let Err(error) = self.log.finish(self.id, &ending).await {
            log::report(&OperationLogUnwritten {
                resource: &self.resource.name,
                error: error.to_string(),
            });
        }
    }
}
