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
use super::inputs::{AppName, DigestPath, Named, VersionPath};
use super::wire::{
    StaticAskedIn, StaticFileView, StaticListedView, StaticMissingView, VersionStaticView,
};
use super::{Api, ApiHost};
use crate::answer::Answer;
use crate::body::{Chunks, ReadFailure};
use crate::registry::{ApplicationName, ReceiveError, Received, STALLED_AFTER};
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
    host.api().static_missing(&signed.user, &name, body).await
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
    /// Whether `user` may send files for `name`: a Contributor of the
    /// Application, or anyone when there is none of that name.
    async fn may_send_static(&self, name: &ApplicationName, user: &User) -> Result<(), ApiError> {
        match self.standing(name, user).await? {
            Some(standing) if !standing.is_contributor()? => {
                Err(ApiError::NotAContributor(Contributing::SendVersion))
            }
            Some(_) | None => Ok(()),
        }
    }

    async fn static_missing(
        &self,
        user: &User,
        name: &ApplicationName,
        body: ApiJson<StaticAskedIn>,
    ) -> Result<Answer, ApiError> {
        self.may_send_static(name, user).await?;
        let asked = body.read()?;
        let mut digests = Vec::with_capacity(asked.sha256.0.len());
        for text in &asked.sha256.0 {
            let Ok(digest) = Digest::new(text) else {
                return Err(ApiError::Invalid {
                    problem: super::forms::FormProblem::Fixed(
                        "an entry of sha256 is not 64 lower-case hex digits",
                    ),
                    form: MISSING_FORM,
                });
            };
            digests.push(digest);
        }
        let lacking = self.registry.static_missing(name, &digests).await?;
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
        digest: Result<Digest, ApiError>,
        headers: &HeaderMap,
        body: StreamedBody,
    ) -> Result<Answer, ApiError> {
        self.may_send_static(name, user).await?;
        let digest = digest?;
        // Past the bound at once when the length is stated.
        let stated = headers
            .get(hyper::header::CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|text| text.trim().parse::<u64>().ok());
        if stated.is_some_and(|stated| stated > MAX_FILE_BYTES) {
            return Err(ApiError::TooLarge(Bound::File));
        }
        let mut chunks = Chunks::new(body.0, MAX_FILE_BYTES, STALLED_AFTER);
        match self
            .registry
            .receive_static(name, &digest, user.id.as_str(), &mut chunks)
            .await
        {
            Ok(Received::Stored(size)) => Ok(file_answer(StatusCode::CREATED, &digest, size)),
            Ok(Received::Held(size)) => Ok(file_answer(StatusCode::OK, &digest, size)),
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
            .version_static(name, number)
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
