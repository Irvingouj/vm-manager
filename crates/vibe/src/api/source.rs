use std::sync::Arc;

use axum::extract::State;
use axum::response::{IntoResponse, Response};
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use hyper::StatusCode;

use super::ApiHost;
use super::error::{ApiError, Contributing, Unavailable};
use super::extract::{ApiJson, ReadBody, Sends, Signed};
use super::forms::FormProblem;
use super::inputs::{ApiQuery, AppName, Named};
use super::wire::{Checkout, Published, Pushes, Upload};
use crate::answer::Answer;
use crate::api_path::shape::SourceQuery;
use crate::hosted_git::external::RefUpdate;
use crate::hosted_git::{self, Outcome, Problem, Request, Service};
use crate::registry::{Attempt, Decision, Editor};
use hyper::{HeaderMap, header};

impl Sends for Upload {
    const FORM: &'static str = r#"{ "application_id": "positive integer", "expected": "previous commit or null", "git_commit": "commit", "pack": "base64 Git pack", "request_id": "32 lowercase hex digits", "confirmation": "external Git only; omit for hosted" }"#;
}

fn allowed<T>(decision: Decision<T>) -> Result<T, ApiError> {
    match decision {
        Decision::Allowed(value) => Ok(value),
        Decision::Refused(why) => Err(ApiError::denied_edit(why, Contributing::Source)),
    }
}

fn invalid() -> ApiError {
    ApiError::Invalid {
        problem: FormProblem::Fixed(
            "Send only the complete history of the selected commit, in a Git pack up to 5 MiB",
        ),
        form: Upload::FORM,
    }
}

async fn perform(
    editor: Editor<'_>,
    request: Request,
    attempt: Option<&Attempt>,
) -> Result<Outcome, ApiError> {
    outcome(allowed(editor.git(request, attempt).await?)?)
}

fn outcome(result: Result<Outcome, Problem>) -> Result<Outcome, ApiError> {
    result.map_err(|why| match why {
        Problem::External | Problem::Lost => ApiError::BadQuery(
            "External Git publication could not be verified. Check the binding and retry with fresh approval.".to_owned(),
        ),
        Problem::Invalid => invalid(),
        Problem::Missing => ApiError::NoSource,
        Problem::Stale => {
            ApiError::BadQuery("The Git tip changed. Fetch main and retry.".to_owned())
        }
        Problem::Io(_) | Problem::Busy => ApiError::Unavailable(Unavailable::Git),
    })
}

pub(super) async fn publish<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    body: ApiJson<Upload>,
) -> Response {
    // Keep the observation outside the transaction: even the last Contributor
    // check can refuse after Git has already accepted the update.
    let mut update = RefUpdate::NotSent;
    match publication(&*host, signed, name, body, &mut update).await {
        Ok(answer) => answer.into_response(),
        Err(error) => {
            let mut response = error.into_response();
            response.headers_mut().insert(
                super::wire::EXTERNAL_REF_UPDATE,
                header::HeaderValue::from_static(update.word()),
            );
            response
        }
    }
}

async fn publication(
    host: &impl ApiHost,
    signed: Signed,
    name: crate::application_name::ApplicationName,
    body: ApiJson<Upload>,
    update: &mut RefUpdate,
) -> Result<Answer, ApiError> {
    let editor = host
        .api()
        .editor(&name, &signed.user, Contributing::Source)
        .await?;
    let Upload {
        application_id,
        expected,
        confirmation,
        git_commit,
        pack,
        request_id,
    } = body.read()?;
    if application_id != editor.id() {
        return Err(ApiError::NoApplication);
    }
    if !hosted_git::publication_id(&request_id)
        || !hosted_git::commit(&git_commit)
        || expected
            .as_deref()
            .is_some_and(|tip| !hosted_git::commit(tip))
        || confirmation.as_ref().is_some_and(|c| c.len() != 64)
        || pack.len() > hosted_git::PACK_BYTES.div_ceil(3) * 4
    {
        return Err(invalid());
    }
    let pack = Bytes::from(STANDARD.decode(pack).map_err(|_| invalid())?);
    if pack.len() > hosted_git::PACK_BYTES {
        return Err(invalid());
    }
    let digest = crate::hex::sha256(
        format!(
            "{}\0{git_commit}\0{}\0{}",
            expected.as_deref().unwrap_or_default(),
            confirmation.as_deref().unwrap_or_default(),
            crate::hex::sha256(&pack)
        )
        .as_bytes(),
    );
    let attempt = Attempt {
        request_id,
        digest,
        receipt: crate::random::hex::<16>().map_err(|_| ApiError::NoRandomness)?,
    };
    // The worker owns the tip; retain its 40 digits for a recovered reply.
    let result = match confirmation {
        Some(value) => outcome(allowed(
            editor
                .external(
                    git_commit.clone(),
                    pack,
                    &attempt,
                    value,
                    &host.api().domain,
                    update,
                )
                .await?,
        )?)?,
        None => {
            perform(
                editor,
                Request::Publish {
                    expected,
                    tip: git_commit.clone(),
                    pack,
                },
                Some(&attempt),
            )
            .await?
        }
    };
    let receipt = match result {
        Outcome::Published { tip, .. } if tip.git_commit == git_commit => attempt.receipt,
        Outcome::Recovered(receipt) => receipt,
        _ => return Err(ApiError::Internal),
    };
    Ok(Answer::json(
        StatusCode::CREATED,
        &Published {
            application: name,
            application_id,
            git_commit,
            receipt,
        },
    ))
}

pub(super) async fn checkout<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    query: Result<ApiQuery<SourceQuery<String>>, ApiError>,
) -> Result<Answer, ApiError> {
    let editor = host
        .api()
        .editor(&name, &signed.user, Contributing::Source)
        .await?;
    let Outcome::Checkout { git_commit, pack } =
        perform(editor, Request::Checkout(query?.0.commit), None).await?
    else {
        return Err(ApiError::Internal);
    };
    Ok(Answer::json(
        StatusCode::OK,
        &Checkout {
            git_commit,
            pack: STANDARD.encode(pack),
        },
    ))
}

#[derive(serde::Deserialize)]
pub(super) struct Discovery {
    service: String,
}

words! {
    Media {
        Advertisement => "advertisement",
        Result => "result",
    }
}

fn response(service: Service, kind: Media, body: Bytes) -> Response {
    (
        [
            (
                header::CONTENT_TYPE,
                format!("application/x-{}-{}", service.word(), kind.word()),
            ),
            (header::CACHE_CONTROL, "private, no-store".to_owned()),
        ],
        body,
    )
        .into_response()
}

pub(super) struct GitId(i64);
impl super::inputs::PathName for GitId {
    const CAPTURE: &'static str = "application_id";
    fn read(text: &str) -> Option<Self> {
        let id = text.parse::<i64>().ok()?;
        (id > 0 && id.to_string() == text).then_some(Self(id))
    }
    fn missing() -> ApiError {
        ApiError::NoApplication
    }
}

pub(super) async fn discovery<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    Named(GitId(id)): Named<GitId>,
    query: Result<ApiQuery<Discovery>, ApiError>,
) -> Result<Response, ApiError> {
    let editor = allowed(
        host.api()
            .registry
            .edit_identity(&name, &signed.user, Some(id))
            .await?,
    )?;
    let service = Service::of(&query?.0.service)
        .ok_or_else(|| ApiError::BadQuery("Unknown Git service.".to_owned()))?;
    let Outcome::Reply(bytes) = perform(editor, Request::Discover(service), None).await? else {
        return Err(ApiError::Internal);
    };
    Ok(response(service, Media::Advertisement, bytes))
}

pub(super) async fn upload_pack<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    Named(GitId(id)): Named<GitId>,
    headers: HeaderMap,
    ReadBody(body): ReadBody,
) -> Result<Response, ApiError> {
    let editor = allowed(
        host.api()
            .registry
            .edit_identity(&name, &signed.user, Some(id))
            .await?,
    )?;
    rpc(editor, Service::Upload, &headers, body).await
}

pub(super) async fn receive_pack<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
    Named(GitId(id)): Named<GitId>,
    headers: HeaderMap,
    ReadBody(body): ReadBody,
) -> Result<Response, ApiError> {
    let editor = allowed(
        host.api()
            .registry
            .edit_identity(&name, &signed.user, Some(id))
            .await?,
    )?;
    rpc(editor, Service::Receive, &headers, body).await
}

async fn rpc(
    editor: Editor<'_>,
    service: Service,
    headers: &HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let mime = format!("application/x-{}-request", service.word());
    if !headers
        .get(header::CONTENT_TYPE)
        .is_some_and(|h| h == mime.as_str())
    {
        return Err(invalid());
    }
    let body = match headers.get(header::CONTENT_ENCODING) {
        None => body,
        Some(value) if value == "gzip" && service == Service::Upload => negotiation(&body)?,
        Some(_) => return Err(invalid()),
    };
    let request = match service {
        Service::Upload => Request::Upload(body),
        Service::Receive => Request::Receive(body),
    };
    let reply = match perform(editor, request, None).await? {
        Outcome::Reply(bytes) | Outcome::Published { reply: bytes, .. } => bytes,
        Outcome::Recovered(_) | Outcome::Checkout { .. } => return Err(ApiError::Internal),
    };
    Ok(response(service, Media::Result, reply))
}

// Git compresses larger lists of wanted and already-held object ids.
// Bound both the wire input and expansion before passing them to Git.
fn negotiation(body: &[u8]) -> Result<Bytes, ApiError> {
    use std::io::Read;
    const LIMIT: usize = 512 * 1024;
    if body.len() > LIMIT {
        return Err(invalid());
    }
    let mut decoded = Vec::new();
    flate2::read::GzDecoder::new(body)
        .take(u64::try_from(LIMIT + 1).map_err(|_| ApiError::Internal)?)
        .read_to_end(&mut decoded)
        .map_err(|_| invalid())?;
    if decoded.len() > LIMIT {
        return Err(invalid());
    }
    Ok(Bytes::from(decoded))
}

pub(super) async fn pushes<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    Named(AppName(name)): Named<AppName>,
) -> Result<Answer, ApiError> {
    let editor = host
        .api()
        .editor(&name, &signed.user, Contributing::Source)
        .await?;
    let application_id = editor.id();
    let history = allowed(editor.pushes().await?)?;
    Ok(Answer::json(
        StatusCode::OK,
        &Pushes {
            application_id,
            git_url: crate::api::wire::git_url(&host.api().domain, &name, application_id),
            application: name,
            pushes: history.pushes,
            destination: history.destination,
        },
    ))
}
