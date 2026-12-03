//! The administrators' list's paths of the API (blackbox/CONTRACT.md, "The
//! administrators' list, and Group information that is missing: On the
//! platform's API"): the list, and a change of it, by a Platform
//! administrator. The list itself is crate::administrators'.

use std::sync::Arc;

use axum::extract::State;
use hyper::StatusCode;

use super::error::ApiError;
use super::extract::{Administrator, ApiJson};
use super::forms::{ADMINISTRATORS_FORM, ChangeIn, FormProblem, OfAdministrators};
use super::{Api, ApiHost};
use crate::administrators::{Applied, By, Change, ChangedView, ListView, Made};
use crate::answer::{Answer, ErrorBody, ErrorWords, NoExtras};
use crate::user::User;

/// `GET /v1/administrators`.
pub(super) async fn list<H: ApiHost>(
    _administrator: Administrator,
    State(host): State<Arc<H>>,
) -> Result<Answer, ApiError> {
    let list = host.api().signing.administrators.list().await?;
    Ok(Answer::json(StatusCode::OK, &ListView::of(&list)))
}

/// `POST /v1/administrators`.
pub(super) async fn change<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    body: ApiJson<ChangeIn<OfAdministrators>>,
) -> Result<Answer, ApiError> {
    let change = body
        .read()?
        .into_administrators_change()
        .map_err(|problem| ApiError::Invalid {
            problem,
            form: ADMINISTRATORS_FORM,
        })?;
    let made = host
        .api()
        .change_administrators(&administrator.user, change)
        .await?;
    Ok(Answer::json(StatusCode::OK, &ChangedView::of(&made)))
}

impl Api {
    /// A change of the administrators' list by `user`, from the API or the
    /// Dashboard (crate::dashboard): made whole, in memory before this
    /// answers, and logged when it changed something; or the refusal.
    pub(crate) async fn change_administrators(
        &self,
        user: &User,
        change: Change,
    ) -> Result<Made, ApiError> {
        match self
            .signing
            .administrators
            .change(By::User(&user.id), change)
            .await?
        {
            Applied::Made(made) => {
                made.report(user.id.as_str());
                Ok(made)
            }
            Applied::AmbiguousEmail(email) => Err(ApiError::AmbiguousEmail(email)),
            Applied::LastAdministrator(removed) => Err(ApiError::LastAdministrator(removed)),
            Applied::TooMany(added) => Err(ApiError::TooManyAdministrators(added)),
            Applied::UnknownGroup(named) => Err(ApiError::UnknownGroup(named)),
            Applied::SameInBoth(person) => Err(ApiError::Invalid {
                problem: FormProblem::SameInBoth { person },
                form: ADMINISTRATORS_FORM,
            }),
            // The readers refuse an address that is none before, and a
            // change of the list never asks for an entry to be left.
            Applied::NotAnAddress | Applied::NoAdministrator => Err(ApiError::Internal),
        }
    }
}

/// `vibe setup administrator`'s change as the API would have answered it:
/// what was made, or the refusal's body, its reason and message the API's
/// (`ambiguous-email`, `too-many`, `unknown-group`).
pub fn made_on_host(applied: Applied) -> Result<Made, ErrorBody> {
    let error = match applied {
        Applied::Made(made) => return Ok(made),
        Applied::AmbiguousEmail(email) => ApiError::AmbiguousEmail(email),
        Applied::TooMany(added) => ApiError::TooManyAdministrators(added),
        Applied::LastAdministrator(removed) => ApiError::LastAdministrator(removed),
        Applied::UnknownGroup(named) => ApiError::UnknownGroup(named),
        Applied::SameInBoth(person) => ApiError::Invalid {
            problem: FormProblem::SameInBoth { person },
            form: ADMINISTRATORS_FORM,
        },
        Applied::NotAnAddress | Applied::NoAdministrator => ApiError::Internal,
    };
    Err(ErrorBody {
        error: ErrorWords {
            reason: error.reason().word().to_owned(),
            message: error.message(),
            extras: NoExtras {},
        },
    })
}
