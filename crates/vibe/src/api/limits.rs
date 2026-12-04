//! The limits' paths of the API (blackbox/CONTRACT.md, "Limits per request:
//! Reading and setting them"): every limit, from memory, by anyone signed
//! in; a limit set or put back by a Platform administrator.

use std::sync::Arc;

use axum::extract::State;
use hyper::StatusCode;

use super::error::ApiError;
use super::extract::{Administrator, ApiJson, Signed};
use super::forms::{LIMIT_FORM, LimitIn};
use super::inputs::{Named, PathName};
use super::{Api, ApiHost};
use crate::answer::Answer;
use crate::limits::{ChangedView, LimitName, LimitView, LimitsView, Written};
use crate::log;

/// A limit's name in the path, `{name}`: exactly one of the table's.
pub(crate) struct LimitPath(pub(crate) LimitName);

impl PathName for LimitPath {
    const CAPTURE: &'static str = "name";

    fn read(text: &str) -> Option<Self> {
        LimitName::of(text).map(Self)
    }

    fn missing() -> ApiError {
        ApiError::NoLimit
    }
}

/// `GET /v1/limits`, by anyone signed in.
pub(super) async fn list<H: ApiHost>(
    State(host): State<Arc<H>>,
    _signed: Signed,
) -> Result<Answer, ApiError> {
    Ok(host.api().limits_listed())
}

/// `PUT /v1/limits/<name>`, by a Platform administrator.
pub(super) async fn set<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(LimitPath(name)): Named<LimitPath>,
    body: ApiJson<LimitIn>,
) -> Result<Answer, ApiError> {
    let value = body
        .read()?
        .read(name)
        .map_err(|problem| ApiError::Invalid {
            problem,
            form: LIMIT_FORM,
        })?;
    let api = host.api();
    let written = api.limits.set(value, &administrator.user.id).await?;
    if written.changed.is_yes() {
        log::report(&LimitSet {
            limit: name,
            value: value.get(),
            by: administrator.user.id.as_str(),
        });
    }
    Ok(changed(&written))
}

/// `DELETE /v1/limits/<name>`, by a Platform administrator.
pub(super) async fn put_back<H: ApiHost>(
    administrator: Administrator,
    State(host): State<Arc<H>>,
    Named(LimitPath(name)): Named<LimitPath>,
) -> Result<Answer, ApiError> {
    let written = host.api().limits.put_back(name).await?;
    if written.changed.is_yes() {
        log::report(&LimitPutBack {
            limit: name,
            by: administrator.user.id.as_str(),
        });
    }
    Ok(changed(&written))
}

/// The answer of a write: the limit as it holds now, and whether it changed.
fn changed(written: &Written) -> Answer {
    Answer::json(
        StatusCode::OK,
        &ChangedView {
            limit: LimitView::of(&written.held),
            changed: written.changed.is_yes(),
        },
    )
}

log::record_type! {
    /// A Platform administrator set a limit.
    LimitSet<'a> = "limit-set", Info { limit: LimitName, value: u64, by: &'a str }
}

log::record_type! {
    /// A Platform administrator put a limit back to its default.
    LimitPutBack<'a> = "limit-put-back", Info { limit: LimitName, by: &'a str }
}

impl Api {
    /// Every limit, in the table's order, from memory.
    pub(super) fn limits_listed(&self) -> Answer {
        Answer::json(
            StatusCode::OK,
            &LimitsView {
                limits: self.limits_shown(),
            },
        )
    }

    /// Every limit as the API answers it, for the installation's page too.
    pub(crate) fn limits_shown(&self) -> Vec<LimitView> {
        self.limits.all().iter().map(LimitView::of).collect()
    }
}

#[cfg(test)]
mod record_tests {
    use super::*;
    use crate::log::{Severity, pin};

    #[test]
    fn the_records_say_the_limit_the_value_and_who() {
        pin(
            &LimitSet {
                limit: LimitName::StatementTime,
                value: 15,
                by: "u1",
            },
            Severity::Info,
            r#"{"by":"u1","event":"limit-set","limit":"statement-time","time_ms":0,"value":15}"#,
        );
        pin(
            &LimitPutBack {
                limit: LimitName::StatementTime,
                by: "u1",
            },
            Severity::Info,
            r#"{"by":"u1","event":"limit-put-back","limit":"statement-time","time_ms":0}"#,
        );
    }
}
