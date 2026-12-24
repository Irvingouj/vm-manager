//! The routes of an Application's static files (blackbox/CONTRACT.md,
//! "Static files: On the platform's API"): which of a list of files the
//! installation lacks for a name, a file sent for a name, and a Version's
//! files listed. Who may send is whoever may deploy to the name: a
//! Contributor of the Application, or any signed-in User when there is no
//! Application of that name yet (the tool creates it first, as before).

use std::borrow::Cow;
use std::sync::Arc;

use axum::extract::State;
use hyper::{HeaderMap, StatusCode};

use super::error::{ApiError, Bound, Contributing};
use super::extract::{ApiJson, Sends, Signed, StreamedBody};
use super::inputs::{AppName, DigestPath, GitId, Named, VersionPath};
use super::wire::{
    StaticAskedIn, StaticFileView, StaticListedView, StaticMissingView, VersionStaticView,
};
use super::{Api, ApiHost};
use crate::answer::Answer;
use crate::body::{Chunks, ReadFailure};
use crate::registry::{ApplicationName, Decision, ReceiveError, Received, STALLED_AFTER};
use crate::static_site::{Digest, Listed, MAX_FILE_BYTES};
use crate::user::User;
use crate::version_number::VersionNumber;

/// `POST /v1/applications/<name>/static/missing`'s form.
const MISSING_FORM: &str = r#"{ "sha256": [ "<64 lower-case hex digits>" ] (at most 2,000) }"#;

impl Sends for StaticAskedIn {
    const FORM: &'static str = MISSING_FORM;
}

/// `POST /v1/applications/<name>/static/missing`.
pub(super) async fn missing<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    body: ApiJson<StaticAskedIn>,
) -> Result<Answer, ApiError> {
    host.api()
        .static_missing(&signed.user, &name, None, body)
        .await
}

/// `POST /v1/applications/<name>/static/<application_id>/missing`.
pub(super) async fn missing_by_id<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    Named(GitId(id)): Named<GitId>,
    body: ApiJson<StaticAskedIn>,
) -> Result<Answer, ApiError> {
    host.api()
        .static_missing(&signed.user, &name, Some(id), body)
        .await
}

/// `PUT /v1/applications/<name>/static/files/<sha256>`.
pub(super) async fn send_file<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    digest: Result<Named<DigestPath>, ApiError>,
    headers: HeaderMap,
    body: StreamedBody,
) -> Result<Answer, ApiError> {
    host.api()
        .static_send(
            &signed.user,
            &name,
            None,
            digest.map(|digest| digest.0.0),
            &headers,
            body,
        )
        .await
}

/// `PUT /v1/applications/<name>/static/<application_id>/files/<sha256>`.
pub(super) async fn send_file_by_id<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    Named(GitId(id)): Named<GitId>,
    digest: Result<Named<DigestPath>, ApiError>,
    headers: HeaderMap,
    body: StreamedBody,
) -> Result<Answer, ApiError> {
    host.api()
        .static_send(
            &signed.user,
            &name,
            Some(id),
            digest.map(|digest| digest.0.0),
            &headers,
            body,
        )
        .await
}

/// `GET /v1/applications/<name>/versions/<number>/static`.
pub(super) async fn version_static<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    number: Result<Named<VersionPath>, ApiError>,
) -> Result<Answer, ApiError> {
    host.api()
        .static_of_version(&signed.user, &name, number.map(|number| number.0.0))
        .await
}

impl Api {
    /// For a valid request the registry checks authority in the same
    /// transaction as admission. Keep the same refusal order for bad input.
    async fn static_input<T>(
        &self,
        name: &ApplicationName,
        user: &User,
        expected: Option<i64>,
        input: Result<T, ApiError>,
    ) -> Result<T, ApiError> {
        if input.is_err() {
            permitted(self.registry.static_access(name, user, expected).await?)?;
        }
        input
    }

    async fn static_missing(
        &self,
        user: &User,
        name: &ApplicationName,
        expected: Option<i64>,
        body: ApiJson<StaticAskedIn>,
    ) -> Result<Answer, ApiError> {
        let digests = self
            .static_input(name, user, expected, asked_digests(body))
            .await?;
        let lacking = permitted(
            self.registry
                .static_missing(name, user, expected, &digests)
                .await?,
        )?;
        Ok(Answer::json(
            StatusCode::OK,
            &StaticMissingView {
                missing: lacking
                    .iter()
                    .map(|digest| Cow::Borrowed(digest.as_str()))
                    .collect(),
            },
        ))
    }

    /// A file sent: who may, then the digest in the path, then the body,
    /// taken in pieces (at most 25 MiB; 30 seconds without a byte).
    async fn static_send(
        &self,
        user: &User,
        name: &ApplicationName,
        expected: Option<i64>,
        digest: Result<Digest, ApiError>,
        headers: &HeaderMap,
        body: StreamedBody,
    ) -> Result<Answer, ApiError> {
        // Past the bound at once when the length is stated.
        let stated = headers
            .get(hyper::header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|text| text.trim().parse::<u64>().ok());
        let digest = digest.and_then(|digest| {
            if stated.is_some_and(|stated| stated > MAX_FILE_BYTES) {
                Err(ApiError::TooLarge(Bound::File))
            } else {
                Ok(digest)
            }
        });
        let digest = self.static_input(name, user, expected, digest).await?;
        let mut chunks = Chunks::new(body.0, MAX_FILE_BYTES, STALLED_AFTER);
        match self
            .registry
            .receive_static(name, expected, &digest, user, &mut chunks)
            .await
        {
            Ok(result) => match permitted(result)? {
                Received::Stored(size) => Ok(file_answer(StatusCode::CREATED, &digest, size)),
                Received::Held(size) => Ok(file_answer(StatusCode::OK, &digest, size)),
            },
            Err(ReceiveError::Mismatch) => Err(ApiError::Sha256Mismatch),
            Err(ReceiveError::Body(ReadFailure::TooLarge)) => Err(ApiError::TooLarge(Bound::File)),
            Err(ReceiveError::Body(ReadFailure::TimedOut)) => Err(ApiError::TimedOut),
            Err(ReceiveError::Body(ReadFailure::Unreadable)) => Err(ApiError::BodyCut),
            Err(ReceiveError::Database(error)) => Err(error.into()),
        }
    }

    async fn static_of_version(
        &self,
        user: &User,
        name: &ApplicationName,
        number: Result<VersionNumber, ApiError>,
    ) -> Result<Answer, ApiError> {
        let version = self.readable_version(user, name, number).await?;
        let number = i32::try_from(version.number).map_err(|_| ApiError::NoVersion)?;
        let listed = self
            .registry
            .version_static(version.application_id, name, number)
            .await?
            .ok_or(ApiError::NoStaticFiles)?;
        Ok(Answer::json(
            StatusCode::OK,
            &VersionStaticView {
                not_found: listed.not_found,
                files: listed
                    .files
                    .iter()
                    .map(|Listed { path, file }| StaticListedView {
                        path: Cow::Borrowed(path.as_str()),
                        sha256: Cow::Borrowed(file.digest.as_str()),
                        size: file.size,
                    })
                    .collect(),
            },
        ))
    }
}

/// The answer of a file held: its digest and size.
fn file_answer(status: StatusCode, digest: &Digest, size: u64) -> Answer {
    Answer::json(
        status,
        &StaticFileView {
            sha256: Cow::Borrowed(digest.as_str()),
            size,
        },
    )
}

fn permitted<T>(decision: Decision<T>) -> Result<T, ApiError> {
    match decision {
        Decision::Allowed(value) => Ok(value),
        Decision::Refused(why) => Err(ApiError::denied_edit(why, Contributing::SendVersion)),
    }
}

fn asked_digests(body: ApiJson<StaticAskedIn>) -> Result<Vec<Digest>, ApiError> {
    body.read()?
        .sha256
        .0
        .iter()
        .map(|text| {
            Digest::new(text).map_err(|_| ApiError::Invalid {
                problem: super::forms::FormProblem::Fixed(
                    "an entry of sha256 is not 64 lower-case hex digits",
                ),
                form: MISSING_FORM,
            })
        })
        .collect()
}
