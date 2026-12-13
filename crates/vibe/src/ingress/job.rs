//! Internal dispatch. The durable start consumes the checked reservation
//! and returns the only event the Request runner can send to the engine.

use std::sync::Arc;

use hyper::{Method, StatusCode};

use super::{Answered, Ingress, Known, answer};
use crate::boundary::EndLimit;
use crate::jobs::{Deferral, Dispatch, Reason, ResultOfRun};
use crate::platform_db::PlatformDatabase;
use crate::request_id::RequestId;
use crate::runner::Outcome;
use crate::runner::admission::{Denied, NotStarted, Refusal};

pub(crate) enum JobOutcome {
    Missing,
    NotShared,
    Disabled,
    AuthorityEnded,
    Obsolete,
    Deferred(Deferral),
    Interrupted,
    Succeeded,
    Failed,
    Limited(EndLimit),
    Busy,
}

impl JobOutcome {
    pub(crate) fn result(self) -> ResultOfRun {
        match self {
            Self::Missing | Self::NotShared | Self::Disabled | Self::Interrupted => {
                ResultOfRun::Blocked(Reason::Access)
            }
            Self::AuthorityEnded => ResultOfRun::Blocked(Reason::Authority),
            Self::Obsolete => ResultOfRun::Obsolete,
            Self::Deferred(cause) => ResultOfRun::Later(cause),
            Self::Succeeded => ResultOfRun::Succeeded,
            // Even a busy runner is past the committed start.
            Self::Failed | Self::Limited(_) | Self::Busy => ResultOfRun::Failed,
        }
    }

    // Compatibility fields for the Logs, never inputs to settlement.
    pub(crate) const METHOD: Method = Method::POST;
    pub(crate) const PATH: &'static str = "/";

    pub(crate) fn status(&self) -> StatusCode {
        match self {
            Self::Missing => StatusCode::NOT_FOUND,
            Self::NotShared => StatusCode::FORBIDDEN,
            Self::AuthorityEnded | Self::Obsolete => StatusCode::UNAUTHORIZED,
            Self::Disabled | Self::Deferred(_) | Self::Interrupted | Self::Busy => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Self::Succeeded => StatusCode::NO_CONTENT,
            Self::Failed | Self::Limited(_) => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

impl Ingress {
    pub(crate) async fn serve_job(
        &self,
        database: &PlatformDatabase,
        job: Dispatch<'_>,
        id: &RequestId,
    ) -> Answered<JobOutcome> {
        let known = Known {
            request: id.as_str(),
            application: None,
            version: None,
            user: None,
            method: JobOutcome::METHOD.as_str(),
            path: JobOutcome::PATH,
        };
        let admitted = match self.admission(id).job(job).await {
            Ok(admitted) => admitted,
            Err(Denied {
                reason: refusal,
                source: job,
            }) => {
                let known = Known {
                    user: Some(job.user().id.as_str()),
                    application: (!matches!(refusal, Refusal::Missing))
                        .then_some(job.application()),
                    ..known
                };
                return answer(
                    &known,
                    match refusal {
                        Refusal::Missing => JobOutcome::Missing,
                        Refusal::NotShared => JobOutcome::NotShared,
                        Refusal::Disabled => JobOutcome::Disabled,
                        Refusal::Unknown => JobOutcome::Deferred(Deferral::Dispatch),
                    },
                );
            }
        };
        let prepared = match admitted.start(database, &self.domain).await {
            Ok(prepared) => prepared,
            Err(NotStarted::Undeclared) => return answer(&known, JobOutcome::Missing),
            Err(NotStarted::Obsolete) => return answer(&known, JobOutcome::Obsolete),
            Err(NotStarted::AuthorityEnded) => return answer(&known, JobOutcome::AuthorityEnded),
            Err(NotStarted::Deferred(cause)) => return answer(&known, JobOutcome::Deferred(cause)),
        };
        let in_flight = Arc::clone(prepared.in_flight());
        let outcome = self.runner.run(prepared).await.after_stop(&in_flight.stop);
        let ran = outcome.given();
        let result = match outcome {
            Outcome::Answered(_) => JobOutcome::Succeeded,
            Outcome::Failed => JobOutcome::Failed,
            Outcome::Limit(limit) => JobOutcome::Limited(limit),
            Outcome::RetryAfter(_) => JobOutcome::Busy,
            Outcome::Stopped { .. } => JobOutcome::Interrupted,
        };
        if ran {
            self.account(
                &in_flight,
                &JobOutcome::METHOD,
                JobOutcome::PATH,
                result.status(),
            );
        }
        answer(
            &Known {
                user: Some(in_flight.user.id.as_str()),
                application: Some(&in_flight.application),
                version: Some(in_flight.version),
                ..known
            },
            result,
        )
    }
}
