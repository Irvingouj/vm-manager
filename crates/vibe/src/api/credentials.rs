use std::sync::Arc;

use axum::extract::State;
use axum::http::Method;
use bytes::Bytes;
use hyper::StatusCode;
use serde::Serialize;
use serde_json::json;

use super::error::ApiError;
use super::extract::{
    Administrator, ApiJson, ApiJsonOrEmpty, Connecting, NoMembers, Sends, Signed,
};
use super::{Api, ApiHost, SignedInWith};
use crate::answer::Answer;
use crate::log;
use crate::oidc::connection::{
    self as oidc_connection, By, ConnectionBody, FORM as CONNECTION_FORM,
};
use crate::oidc::tool::TakeBody;
use crate::platform_db::DbError;
use crate::setup;
use crate::tool_credentials::MakeError;

/// `GET /v1/me`.
#[derive(Serialize)]
struct MeView<'a> {
    user: &'a str,
    groups: &'a [String],
    platform_administrator: bool,
}

/// The answer of `POST /v1/tool-credentials`.
#[derive(Serialize)]
struct MadeView<'a> {
    credential: &'a str,
    user: &'a str,
    groups: &'a [String],
    platform_administrator: bool,
    expires_at: &'a str,
}

/// The answer of `GET /v1/installation`.
#[derive(Serialize)]
struct InstallationView<'a> {
    domain: &'a str,
    sign_in: &'static str,
    sign_in_address: Option<String>,
}

impl Sends for NoMembers {
    const FORM: &'static str = "an empty body, or {}";
}

impl Sends for ConnectionBody {
    const FORM: &'static str = CONNECTION_FORM;
}

impl Sends for TakeBody {
    const FORM: &'static str = r#"{ "verifier": "<verifier>", "grant": "<grant>" (with a port) }"#;
}

/// `GET /v1/me`: who is signed in.
pub(super) async fn me<H: ApiHost>(State(host): State<Arc<H>>, signed: Signed) -> Answer {
    Answer::json(
        StatusCode::OK,
        &MeView {
            user: &signed.user.id,
            groups: &signed.user.groups,
            platform_administrator: host.is_administrator(&signed.user),
        },
    )
}

/// `GET /v1/installation`, by anyone: how to sign in.
pub(super) async fn installation<H: ApiHost>(State(host): State<Arc<H>>) -> Answer {
    let (domain, sign_in, sign_in_address) = host.api().installation_facts();
    Answer::json(
        StatusCode::OK,
        &InstallationView {
            domain,
            sign_in,
            sign_in_address,
        },
    )
}

/// `POST /v1/tool-sign-ins`, by anyone. The body is read once the program
/// is known to sign in through the browser.
pub(super) async fn tool_sign_ins<H: ApiHost>(
    State(host): State<Arc<H>>,
    body: Result<ApiJson<TakeBody>, ApiError>,
) -> Result<Answer, ApiError> {
    match &host.api().signing.oidc {
        Some(oidc) => Ok(oidc.take_tool_sign_in(body?.0).await),
        None => Err(ApiError::SignInNotConfirmed),
    }
}

/// `POST /v1/tool-credentials`: a tool credential for a User signed in
/// otherwise. The answer is the only one that ever holds a credential.
pub(super) async fn make_credential<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    body: Result<ApiJsonOrEmpty<NoMembers>, ApiError>,
) -> Result<Answer, ApiError> {
    if let SignedInWith::ToolCredential(_) = signed.with {
        return Err(ApiError::NotWithAToolCredential);
    }
    body?;
    let made = match host.api().credentials.make(&signed.user).await {
        Ok(made) => made,
        Err(MakeError::Database(error)) => return Err(ApiError::Database(error)),
        Err(MakeError::Randomness) => {
            log::record("randomness-failed", json!({ "for": "a tool credential" }));
            return Err(ApiError::NoRandomness);
        }
    };
    Ok(Answer::json(
        StatusCode::CREATED,
        &MadeView {
            credential: made.credential.expose(),
            user: &signed.user.id,
            groups: &signed.user.groups,
            platform_administrator: host.is_administrator(&signed.user),
            expires_at: &made.expires_at,
        },
    ))
}

/// `DELETE /v1/tool-credentials/current`: ends the credential the request
/// was signed in with.
pub(super) async fn end_credential<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
) -> Result<Answer, ApiError> {
    let SignedInWith::ToolCredential(digest) = signed.with else {
        return Err(ApiError::NoToolCredential);
    };
    host.api().credentials.end(digest).await?;
    Ok(Answer {
        status: StatusCode::NO_CONTENT,
        body: Bytes::new(),
    })
}

/// `GET /v1/oidc`, by a Platform administrator.
pub(super) async fn oidc_read<H: ApiHost>(
    State(host): State<Arc<H>>,
    _administrator: Administrator,
) -> Result<Answer, ApiError> {
    match host.api().oidc_connection().await? {
        Some(stored) => Ok(Answer::json(StatusCode::OK, &stored.view())),
        None => Err(ApiError::OidcNotConnected),
    }
}

/// `PUT /v1/oidc`, by a Platform administrator, or with the setup
/// credential (who asks first: `401` for one that is not the live one,
/// whatever else is wrong), once the program can take a connection (`409`
/// when it cannot, before the body is looked at), then the body (`400`).
pub(super) async fn oidc_connect<H: ApiHost>(
    State(host): State<Arc<H>>,
    who: Connecting,
    body: Result<ApiJson<ConnectionBody>, ApiError>,
) -> Result<Answer, ApiError> {
    let api = host.api();
    if let Connecting::Setup(digest) = &who
        && !setup::is_live(&api.signing.database, digest.bytes()).await?
    {
        return Err(ApiError::SetupRefused);
    }
    api.cannot_connect()?;
    let Some(oidc) = &api.signing.oidc else {
        return Err(match who {
            Connecting::Setup(_) => ApiError::SetupRefused,
            Connecting::Administrator(_) => ApiError::NotSignedIn,
        });
    };
    Ok(match who {
        Connecting::Setup(digest) => oidc.connect(body?.0, By::Setup(digest.bytes())).await,
        Connecting::Administrator(administrator) => {
            oidc.connect(body?.0, By::User(&administrator.user.id))
                .await
        }
    })
}

/// Any other method of `/v1/oidc`: `405`, once it is known that the caller
/// is a Platform administrator (`403` whatever the method is).
pub(super) async fn oidc_other<H: ApiHost>(
    _administrator: Administrator,
    method: Method,
) -> ApiError {
    ApiError::MethodNotAllowed {
        method,
        allow: &[Method::GET, Method::PUT],
    }
}

impl Api {
    /// Why OIDC cannot be connected now, if it cannot: the stand-in first,
    /// then no installation's key.
    fn cannot_connect(&self) -> Result<(), ApiError> {
        if self.signing.stand_in {
            return Err(ApiError::StandInSignIn);
        }
        if self.signing.oidc.is_none() {
            return Err(ApiError::NoSecretKey);
        }
        Ok(())
    }

    /// What `GET /v1/installation` answers: the domain, how people sign in
    /// (`oidc`, `stand-in` or `none`), and with OIDC the sign-in address.
    pub(crate) fn installation_facts(&self) -> (&str, &'static str, Option<String>) {
        let connected = self.signing.oidc.as_ref().and_then(|o| o.connected());
        let (sign_in, address) = match connected {
            Some(_) => (
                "oidc",
                Some(self.signing.public.origin(
                    &format!("{}.{}", crate::origin::AUTH_NAME, self.domain),
                    None,
                )),
            ),
            None if self.signing.stand_in => ("stand-in", None),
            None => ("none", None),
        };
        (&self.domain, sign_in, address)
    }

    /// The OIDC connection as `GET /v1/oidc` reads it; `None` when OIDC is
    /// not connected.
    pub(crate) async fn oidc_connection(&self) -> Result<Option<oidc_connection::Stored>, DbError> {
        oidc_connection::read(&self.signing.database).await
    }
}
