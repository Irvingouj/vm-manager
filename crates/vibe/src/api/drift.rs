//! The serving Version's shared database drift, with current authority
//! checked again after the potentially expensive comparisons.

use std::sync::Arc;

use axum::extract::State;
use hyper::StatusCode;
use serde::{Deserialize, Serialize};

use super::error::ApiError;
use super::extract::{Administrator, Signed};
use super::inputs::{ApiQuery, AppName, Named};
use super::{ADMIN_READ_TIME, Api, ApiHost};
use crate::answer::Answer;
use crate::api_path::shape::DriftQuery;
use crate::platform_db::DbError;
use crate::registry::{
    ApplicationName,
    drift::{Cursor, Finding, PAGE},
};
use crate::resource_access::Seen;
use crate::resource_name::ResourceName;
use crate::structure::{
    Fingerprint,
    snapshot::{ObjectChange, Summary},
};
use crate::user::User;
use crate::version_number::VersionNumber;

#[derive(Serialize, Deserialize)]
pub(crate) struct Report {
    pub entries: Vec<Entry>,
    pub next: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Entry {
    pub application: ApplicationName,
    pub version: VersionNumber,
    pub resource: ResourceName,
    pub built: Fingerprint,
    pub current: Option<Fingerprint>,
    pub changes: Option<Vec<ObjectChange>>,
    pub breaking: Option<bool>,
    pub more: Option<usize>,
}

type Query = Result<ApiQuery<DriftQuery<String>>, ApiError>;

pub(super) async fn application<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    query: Query,
) -> Result<Answer, ApiError> {
    host.api()
        .report_drift(&signed.user, Some(&name), query)
        .await
}

pub(super) async fn all<H: ApiHost>(
    admin: Administrator,
    State(host): State<Arc<H>>,
    query: ApiQuery<DriftQuery<String>>,
) -> Result<Answer, ApiError> {
    host.api().report_drift(&admin.user, None, Ok(query)).await
}

fn cursor(text: &str) -> Result<Cursor, ApiError> {
    let malformed = || ApiError::BadQuery("?after must be application:resource".into());
    // Neither name permits brackets or another colon.
    let parts = crate::host_port::split(text).map_err(|_| malformed())?;
    if parts.bracketed {
        return Err(malformed());
    }
    Ok(Cursor {
        application: ApplicationName::new(parts.host).map_err(|_| malformed())?,
        resource: ResourceName::new(parts.port.ok_or_else(malformed)?).map_err(|_| malformed())?,
    })
}

impl Api {
    async fn check_report(
        &self,
        user: &User,
        application: Option<&ApplicationName>,
        expected: Option<i64>,
    ) -> Result<Option<i64>, ApiError> {
        if let Some(name) = application {
            Ok(Some(
                self.check_versions_reader_at(name, user, expected).await?,
            ))
        } else {
            if !self.is_administrator(user) {
                return Err(ApiError::NotAnAdministrator);
            }
            Ok(None)
        }
    }

    async fn report_drift(
        &self,
        user: &User,
        application: Option<&ApplicationName>,
        query: Query,
    ) -> Result<Answer, ApiError> {
        tokio::time::timeout(ADMIN_READ_TIME, async {
            let expected = self.check_report(user, application, None).await?;
            let after = query?.0.after.as_deref().map(cursor).transpose()?;
            let mut findings = self
                .registry
                .drift(application, expected, after.as_ref(), ADMIN_READ_TIME)
                .await?;
            let continued = findings.len() > PAGE;
            findings.truncate(PAGE);
            let next = findings
                .last()
                .filter(|_| continued)
                .map(|last| format!("{}:{}", last.application, last.resource));
            let details = self.drift_details(user, &findings).await?;
            self.check_report(user, application, expected).await?;
            let administrator = self.is_administrator(user);
            let entries = findings
                .into_iter()
                .zip(details)
                .map(|(finding, details)| {
                    let visible = administrator
                        || self.resources.may_see_structure(
                            user,
                            &finding.resource,
                            finding.resource_id,
                        );
                    Entry::of(finding, if visible { details } else { Details::Hidden })
                })
                .collect();
            Ok(Answer::json(StatusCode::OK, &Report { entries, next }))
        })
        .await
        .map_err(|_| DbError::timed_out("reading the drift report", ADMIN_READ_TIME))?
    }

    async fn drift_details(
        &self,
        user: &User,
        findings: &[Finding],
    ) -> Result<Vec<Details>, DbError> {
        let grants = if self.is_administrator(user) {
            None
        } else {
            let names = findings.iter().map(|f| f.resource.as_str()).collect();
            Some(self.resources.seen(user, names).await)
        };
        let mut details = Vec::with_capacity(findings.len());
        for finding in findings {
            let visible = grants.as_ref().is_none_or(|seen| {
                matches!(seen.get(finding.resource.as_str()), Some(Seen::Known(access))
                    if access.level.is_some() && access.resource.id() == finding.resource_id)
            });
            details.push(if visible {
                Details::Visible(self.registry.compare(finding).await?)
            } else {
                Details::Hidden
            });
        }
        Ok(details)
    }
}

enum Details {
    Hidden,
    Visible(Option<Summary>),
}

impl Entry {
    fn of(finding: Finding, details: Details) -> Self {
        let (current, summary) = match details {
            Details::Hidden => (None, None),
            Details::Visible(summary) => (Some(finding.current), summary),
        };
        Self {
            application: finding.application,
            version: finding.version,
            resource: finding.resource,
            built: finding.built,
            current,
            breaking: summary.as_ref().map(|s| s.breaking),
            more: summary.as_ref().map(|s| s.more),
            changes: summary.map(|s| s.changes),
        }
    }
}
