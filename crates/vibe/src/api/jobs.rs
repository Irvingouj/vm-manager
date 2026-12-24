//! Management is scoped by the authenticated User even after loss of
//! Application access. Only admission and resume require access.
use super::extract::{ApiJson, Sends, Signed};
use super::inputs::{AppName, Named, PathName};
use super::{Api, ApiError, ApiHost, FormProblem, SignedInWith};
use crate::answer::Answer;
use crate::job_id::JobId;
use crate::jobs::{Change, Decision, Management, Queue, Submit};
use axum::extract::State;
use hyper::StatusCode;
use std::sync::Arc;

impl Sends for Submit {
    const FORM: &'static str = r#"{"name":"digest","payload_json":"null","every_seconds":3600}"#;
}

impl Sends for Change {
    const FORM: &'static str = r#"{"action":"pause" | "resume" | "cancel"}"#;
}

impl PathName for JobId {
    const CAPTURE: &'static str = "id";
    fn read(text: &str) -> Option<Self> {
        Self::try_from(text.to_owned()).ok()
    }
    fn missing() -> ApiError {
        ApiError::NoJob
    }
}

impl Api {
    fn jobs(&self) -> Queue<'_> {
        Queue {
            database: &self.signing.database,
            registry: &self.registry,
        }
    }

    fn management<'a>(
        &self,
        signed: &'a Signed,
        application: &'a crate::registry::ApplicationName,
    ) -> Result<Management<'a>, ApiError> {
        let caller = signed.manager()?;
        if matches!(caller.record().with, SignedInWith::Otherwise)
            && !self.signing.method.stand_in()
        {
            return Err(ApiError::NotSignedIn);
        }
        Ok(Management {
            application,
            caller,
        })
    }
}

fn invalid(form: &'static str) -> ApiError {
    ApiError::Invalid {
        problem: FormProblem::Fixed(
            "give a declared Job, at most 16 KiB of JSON and a valid interval, or a permitted action",
        ),
        form,
    }
}

fn answer(result: Decision, status: StatusCode, form: &'static str) -> Result<Answer, ApiError> {
    match result {
        Decision::Accepted(job) => Ok(Answer::json(status, &job)),
        Decision::Full => Err(ApiError::TooMany(super::error::Full::Jobs)),
        Decision::Invalid => Err(invalid(form)),
        Decision::NotAllowed | Decision::Missing => Err(ApiError::NoJob),
        Decision::Unavailable => Err(ApiError::NoRandomness),
    }
}

pub(super) async fn list<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(app)): Named<AppName>,
) -> Result<Answer, ApiError> {
    host.api().existing(&app).await?;
    let list = host.api().jobs().list(&app, &signed.user.id).await?;
    Ok(Answer::json(StatusCode::OK, &list))
}

pub(super) async fn submit<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(app)): Named<AppName>,
    body: ApiJson<Submit>,
) -> Result<Answer, ApiError> {
    let api = host.api();
    api.existing(&app).await?;
    let input = body.read().map_err(|_| invalid(Submit::FORM))?;
    let result = api
        .jobs()
        .submit(api.management(&signed, &app)?, input)
        .await?;
    answer(result, StatusCode::CREATED, Submit::FORM)
}

pub(super) async fn change<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(app)): Named<AppName>,
    Named(id): Named<JobId>,
    body: ApiJson<Change>,
) -> Result<Answer, ApiError> {
    let api = host.api();
    api.existing(&app).await?;
    let change = body.read().map_err(|_| invalid(Change::FORM))?;
    let result = api
        .jobs()
        .change(api.management(&signed, &app)?, &id, change.action)
        .await?;
    answer(result, StatusCode::OK, Change::FORM)
}
