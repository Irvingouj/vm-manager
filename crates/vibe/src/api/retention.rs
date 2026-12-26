//! The retention period's paths of the API (blackbox/CONTRACT.md, "Delete an
//! Application, and restore it within the retention period (#51): The
//! retention period setting (#199)"): the period from memory by anyone
//! signed in, and its change by a Platform administrator.

use std::sync::Arc;

use axum::extract::State;
use hyper::StatusCode;

use super::error::ApiError;
use super::extract::{Administrator, ApiJson, Signed};
use super::forms::{RETENTION_FORM, RetentionIn};
use super::{Api, ApiHost};
use crate::answer::Answer;
use crate::log;
use crate::retention::{ChangedView, Written};

/// `GET /v1/retention`, by anyone signed in, from memory.
pub(super) async fn show<H: ApiHost>(
    State(host): State<Arc<H>>,
    _signed: Signed,
) -> Result<Answer, ApiError> {
    Ok(host.api().retention_listed())
}

/// `PUT /v1/retention`, by a Platform administrator.
pub(super) async fn set<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    body: ApiJson<RetentionIn>,
) -> Result<Answer, ApiError> {
    let days = body.read()?.read().map_err(|problem| ApiError::Invalid {
        problem,
        form: RETENTION_FORM,
    })?;
    let written = host
        .api()
        .retention
        .set(days, &administrator.user.id)
        .await?;
    if written.changed.is_yes() {
        log::report(&RetentionSet {
            days: days.get(),
            by: administrator.user.id.as_str(),
        });
    }
    Ok(changed(written))
}

/// `DELETE /v1/retention`, by a Platform administrator.
pub(super) async fn put_back<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
) -> Result<Answer, ApiError> {
    let written = host.api().retention.put_back().await?;
    if written.changed.is_yes() {
        log::report(&RetentionPutBack {
            by: administrator.user.id.as_str(),
        });
    }
    Ok(changed(written))
}

/// The answer of a write: the period as it holds now, and whether it
/// changed.
fn changed(written: Written) -> Answer {
    Answer::json(
        StatusCode::OK,
        &ChangedView {
            retention: written.view,
            changed: written.changed.is_yes(),
        },
    )
}

log::record_type! {
    /// A Platform administrator set the retention period.
    RetentionSet<'a> = "retention-set", Info { days: u64, by: &'a str }
}

log::record_type! {
    /// A Platform administrator put the retention period back to its default.
    RetentionPutBack<'a> = "retention-put-back", Info { by: &'a str }
}

impl Api {
    /// The retention period as `GET /v1/retention` answers it, from memory.
    pub(super) fn retention_listed(&self) -> Answer {
        Answer::json(StatusCode::OK, &self.retention_shown())
    }

    /// The period as the API answers it, for the installation's page too.
    pub(crate) fn retention_shown(&self) -> crate::retention::View {
        self.retention.view()
    }
}

#[cfg(test)]
mod record_tests {
    use super::*;
    use crate::log::{Severity, pin};

    #[test]
    fn the_records_say_the_days_and_who() {
        pin(
            &RetentionSet { days: 14, by: "u1" },
            Severity::Info,
            r#"{"by":"u1","days":14,"event":"retention-set","time_ms":0}"#,
        );
        pin(
            &RetentionPutBack { by: "u1" },
            Severity::Info,
            r#"{"by":"u1","event":"retention-put-back","time_ms":0}"#,
        );
    }
}
