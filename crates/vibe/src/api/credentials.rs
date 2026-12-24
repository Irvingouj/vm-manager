use std::sync::Arc;

use axum::extract::{FromRequestParts, State};
use axum::http::request::Parts;
use bytes::Bytes;
use hyper::StatusCode;
use serde::Serialize;

use super::error::{ApiError, Sealing, Unavailable};
use super::extract::{
    Administrator, ApiJson, ApiJsonOrEmpty, Connecting, NoMembers, Sends, Signed,
};
use super::wire::{SHOW_IDENTITY, SHOW_IDENTITY_VALUE};
use super::{Api, ApiHost, SignedInWith};
use crate::answer::Answer;
use crate::log;
use crate::oidc::connection::{
    self as oidc_connection, By, ConnectionBody, FORM as CONNECTION_FORM, NotConnected, Status,
};
use crate::oidc::directory::NamedGroup;
use crate::oidc::tool::TakeBody;
use crate::platform_db::DbError;
use crate::setup;
use crate::sign_in::SignInWay;
use crate::tool_credentials::{IdentityDetails, MadeView, MakeError};

impl<S: Send + Sync> FromRequestParts<S> for IdentityDetails {
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Self::Rejection> {
        // A repeated or combined header is ambiguous. Only one exact value opts in.
        let mut values = parts.headers.get_all(SHOW_IDENTITY).iter();
        Ok(match (values.next(), values.next()) {
            (Some(value), None) if value.as_bytes() == SHOW_IDENTITY_VALUE.as_bytes() => {
                Self::NameAndEmail
            }
            _ => Self::IdOnly,
        })
    }
}

/// `GET /v1/me`.
#[derive(Serialize)]
struct MeView<'a> {
    user: &'a crate::user::UserId,
    #[serde(flatten)]
    person: crate::who::PersonShown,
    groups: &'a [String],
    groups_read: crate::user::GroupsRead,
    /// The Groups of the platform the User is a member of now, by name.
    platform_groups: Vec<String>,
    /// `groups` with their names, in their order.
    directory_groups: Vec<NamedGroup>,
    platform_administrator: bool,
}

/// The answer of `GET /v1/installation`.
#[derive(Serialize)]
pub(crate) struct InstallationView<'a> {
    pub(crate) domain: &'a str,
    pub(crate) sign_in: SignInWay,
    pub(crate) sign_in_address: Option<String>,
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
pub(super) async fn me<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    details: IdentityDetails,
) -> Result<Answer, ApiError> {
    // Never said on a guess: while memory does not know the Groups of the
    // platform, the answer is their own `503`.
    let platform_groups = host
        .api()
        .resources
        .membership()
        .groups_of(signed.user.id.as_str())
        .ok_or(ApiError::Unavailable(Unavailable::GroupsUnknown))?;
    // A stand-in can state any id. Never resolve it to a directory profile.
    let signing = &host.api().signing;
    let subject = match details {
        IdentityDetails::IdOnly => None,
        IdentityDetails::NameAndEmail => signing.method.oidc().map(|_| &signed.user.id),
    };
    let names =
        crate::oidc::directory::named(&signing.database, subject, &signed.user.groups).await?;
    Ok(Answer::json(
        StatusCode::OK,
        &MeView {
            user: &signed.user.id,
            person: names.person,
            groups: &signed.user.groups,
            groups_read: signed.user.groups_read,
            platform_groups,
            directory_groups: names.groups,
            platform_administrator: host.is_administrator(&signed.user),
        },
    ))
}

/// `GET /v1/installation`, by anyone: how to sign in.
pub(super) async fn installation<H: ApiHost>(
    State(host): State<Arc<H>>,
) -> Result<Answer, ApiError> {
    let facts = host
        .api()
        .installation_facts()
        .ok_or(ApiError::Unavailable(Unavailable::ConnectionUnknown))?;
    Ok(Answer::json(StatusCode::OK, &facts))
}

/// `POST /v1/tool-sign-ins`, by anyone. The body is read once the program
/// is known to sign in through the browser.
pub(super) async fn tool_sign_ins<H: ApiHost>(
    State(host): State<Arc<H>>,
    details: IdentityDetails,
    body: ApiJson<TakeBody>,
) -> Result<Answer, ApiError> {
    match host.api().signing.method.oidc() {
        Some(oidc) => Ok(oidc.take_tool_sign_in(body.read()?, details).await),
        None => Err(ApiError::SignInNotConfirmed),
    }
}

/// `POST /v1/tool-credentials`: a tool credential for a User signed in
/// otherwise. The answer is the only one that ever holds a credential.
pub(super) async fn make_credential<H: ApiHost>(
    State(host): State<Arc<H>>,
    signed: Signed,
    body: ApiJsonOrEmpty<NoMembers>,
) -> Result<Answer, ApiError> {
    if let SignedInWith::ToolCredential(_) = signed.with {
        return Err(ApiError::NotWithAToolCredential);
    }
    body.read()?;
    let made = match host.api().credentials.make(&signed.user).await {
        Ok(made) => made,
        Err(MakeError::Database(error)) => return Err(ApiError::Database(error)),
        Err(MakeError::Randomness) => {
            log::report(&crate::random::RandomnessFailed {
                wanted: crate::random::Wanted::ToolCredential,
            });
            return Err(ApiError::NoRandomness);
        }
    };
    Ok(Answer::json(
        StatusCode::CREATED,
        &MadeView {
            credential: made.credential.hidden(),
            user: &signed.user.id,
            person: crate::who::PersonShown::default(),
            groups: &signed.user.groups,
            platform_administrator: host.is_administrator(&signed.user),
            expires_at: made.expires_at,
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
    _administrator: Administrator,
    State(host): State<Arc<H>>,
) -> Result<Answer, ApiError> {
    let api = host.api();
    match api.oidc_connection().await? {
        Some(stored) => {
            let counts = oidc_connection::groups_counts(&api.signing.database).await?;
            Ok(Answer::json(
                StatusCode::OK,
                &stored.view().with_counts(counts),
            ))
        }
        None => Err(ApiError::OidcNotConnected),
    }
}

/// `PUT /v1/oidc`, by a Platform administrator, or with the setup
/// credential (who asks first: `401` for one that is not the live one,
/// whatever else is wrong), once the program can take a connection (`409`
/// when it cannot, before the body is looked at), then the body (`400`).
pub(super) async fn oidc_connect<H: ApiHost>(
    who: Connecting,
    State(host): State<Arc<H>>,
    body: ApiJson<ConnectionBody>,
) -> Result<Answer, ApiError> {
    let api = host.api();
    if let Connecting::Setup(digest) = &who
        && !setup::is_live(&api.signing.database, digest.bytes()).await?
    {
        return Err(ApiError::SetupRefused);
    }
    api.cannot_connect()?;
    let Some(oidc) = api.signing.method.oidc() else {
        return Err(match who {
            Connecting::Setup(_) => ApiError::SetupRefused,
            Connecting::Administrator(_) => ApiError::NotSignedIn,
        });
    };
    let body = body.read()?;
    let connected = match who {
        Connecting::Setup(digest) => oidc.connect(body, By::Setup(digest.bytes())).await,
        Connecting::Administrator(administrator) => {
            oidc.connect(body, By::User(&administrator.user.id)).await
        }
    };
    connected.map_err(|why| match why {
        NotConnected::SetupUsedUp => ApiError::SetupRefused,
        NotConnected::NoAdministrator => ApiError::NoAdministrator,
        NotConnected::AmbiguousEmail(email) => ApiError::AmbiguousEmail(email),
        NotConnected::TooMany(added) => ApiError::TooManyAdministrators(added),
        NotConnected::UnknownGroup(named) => ApiError::UnknownGroup(named),
    })
}

impl Api {
    /// Why OIDC cannot be connected now, if it cannot: the stand-in first,
    /// then no installation's key.
    fn cannot_connect(&self) -> Result<(), ApiError> {
        if self.signing.method.stand_in() {
            return Err(ApiError::StandInSignIn);
        }
        if self.signing.method.oidc().is_none() {
            return Err(ApiError::NoSecretKey(Sealing::Oidc));
        }
        Ok(())
    }

    /// What `GET /v1/installation` answers: the domain, how people sign in
    /// (`oidc`, `stand-in` or `none`), and with OIDC the sign-in address.
    /// A first connection whose reply was lost leaves the sign-in method unknown.
    pub(crate) fn installation_facts(&self) -> Option<InstallationView<'_>> {
        let status = self
            .signing
            .method
            .oidc()
            .map_or(Status::NotConfigured, |oidc| oidc.status());
        let (sign_in, address) = match status {
            Status::RecoveringFirst => return None,
            Status::Ready | Status::RecoveringReplacement => (
                SignInWay::Oidc,
                Some(self.signing.public.origin(
                    &format!("{}.{}", crate::origin::AUTH_NAME, self.domain),
                    None,
                )),
            ),
            Status::NotConfigured if self.signing.method.stand_in() => (SignInWay::StandIn, None),
            Status::NotConfigured => (SignInWay::Nobody, None),
        };
        Some(InstallationView {
            domain: &self.domain,
            sign_in,
            sign_in_address: address,
        })
    }

    /// The OIDC connection as `GET /v1/oidc` reads it; `None` when OIDC is
    /// not connected.
    pub(crate) async fn oidc_connection(&self) -> Result<Option<oidc_connection::Stored>, DbError> {
        oidc_connection::read(&self.signing.database).await
    }
}
