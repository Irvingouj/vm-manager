use bytes::Bytes;
use hyper::{Method, StatusCode};
use serde::Serialize;
use serde_json::json;

use super::forms::Object;
use super::{Api, SignedInWith, not_signed_in};
use crate::answer::Answer;
use crate::log;
use crate::oidc::connection::{self as oidc_connection, By};
use crate::platform_db::DbError;
use crate::setup;
use crate::tool_credentials::{Digest, MakeError};
use crate::user::User;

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

impl Api {
    /// Why OIDC cannot be connected now, if it cannot: the stand-in first,
    /// then no installation's key.
    fn cannot_connect(&self) -> Option<Answer> {
        if self.signing.stand_in {
            return Some(Answer::error(
                StatusCode::CONFLICT,
                "stand-in-sign-in",
                "this installation was started with --stand-in-sign-in, which cannot be on together with OIDC: start it without the stand-in to connect OIDC",
            ));
        }
        if self.signing.oidc.is_none() {
            return Some(Answer::error(
                StatusCode::CONFLICT,
                "no-secret-key",
                "this installation was started without an installation's key (VIBE_SECRET_KEY), so it can keep no client secret: start it with one, then connect OIDC",
            ));
        }
        None
    }

    /// `PUT /v1/oidc` with the setup credential: who asks first (`401` for
    /// one that is not the live one, whatever else is wrong), then as for a
    /// Platform administrator.
    pub(super) async fn connect_with_setup(&self, digest: Digest, body: &[u8]) -> Answer {
        match setup::is_live(&self.signing.database, digest.bytes()).await {
            Ok(true) => {}
            Ok(false) => return oidc_connection::setup_refused(),
            Err(error) => return Answer::unavailable(&error),
        }
        if let Some(refused) = self.cannot_connect() {
            return refused;
        }
        match &self.signing.oidc {
            Some(oidc) => oidc.connect(body, By::Setup(digest.bytes())).await,
            None => oidc_connection::setup_refused(),
        }
    }

    /// `GET` and `PUT /v1/oidc`, by a Platform administrator.
    pub(super) async fn oidc(
        &self,
        user: &User,
        method: &Method,
        body: &[u8],
    ) -> Result<Answer, DbError> {
        if method == Method::GET {
            return Ok(match self.oidc_connection().await? {
                Some(stored) => Answer::json(StatusCode::OK, &stored.view()),
                None => Answer::not_found(
                    "OIDC is not connected: a Platform administrator connects it with `vibe admin connect-oidc`",
                ),
            });
        }
        if method != Method::PUT {
            return Ok(Answer::method_not_allowed(method, "GET or PUT"));
        }
        if let Some(refused) = self.cannot_connect() {
            return Ok(refused);
        }
        Ok(match &self.signing.oidc {
            Some(oidc) => oidc.connect(body, By::User(&user.id)).await,
            None => not_signed_in(),
        })
    }

    /// `GET /v1/installation`, by anyone: how to sign in.
    pub(super) fn installation(&self, method: &Method) -> Answer {
        if method != Method::GET {
            return Answer::method_not_allowed(method, "GET");
        }
        let (domain, sign_in, address) = self.installation_facts();
        Answer::json(
            StatusCode::OK,
            &json!({ "domain": domain, "sign_in": sign_in, "sign_in_address": address }),
        )
    }

    /// `POST /v1/tool-sign-ins`, by anyone.
    pub(super) async fn tool_sign_ins(&self, method: &Method, body: &[u8]) -> Answer {
        if method != Method::POST {
            return Answer::method_not_allowed(method, "POST");
        }
        match &self.signing.oidc {
            Some(oidc) => oidc.take_tool_sign_in(body).await,
            None => Answer::error(
                StatusCode::CONFLICT,
                "sign-in-not-confirmed",
                "no sign-in of the tool has been confirmed: this installation does not sign in through the browser",
            ),
        }
    }

    /// `GET /v1/me`: who is signed in.
    pub(super) fn me(&self, user: &User, method: &Method) -> Answer {
        if method != Method::GET {
            return Answer::method_not_allowed(method, "GET");
        }
        Answer::json(
            StatusCode::OK,
            &MeView {
                user: &user.id,
                groups: &user.groups,
                platform_administrator: self.is_administrator(user),
            },
        )
    }

    /// `POST /v1/tool-credentials`: a tool credential for a User signed in
    /// otherwise. The answer is the only one that ever holds a credential.
    pub(super) async fn make_credential(
        &self,
        user: &User,
        with: SignedInWith,
        method: &Method,
        body: &[u8],
    ) -> Answer {
        if method != Method::POST {
            return Answer::method_not_allowed(method, "POST");
        }
        if let SignedInWith::ToolCredential(_) = with {
            return Answer::error(
                StatusCode::FORBIDDEN,
                "not-with-a-tool-credential",
                "a tool credential cannot make another: sign in again with `vibe sign-in`",
            );
        }
        if !body.iter().all(u8::is_ascii_whitespace)
            && let Err(problem) = Object::read(body)
        {
            return Answer::malformed(&problem.to_string(), "an empty body, or {}");
        }
        let made = match self.credentials.make(user).await {
            Ok(made) => made,
            Err(MakeError::Database(error)) => return Answer::unavailable(&error),
            Err(MakeError::Randomness) => {
                log::record("randomness-failed", json!({ "for": "a tool credential" }));
                return Answer::error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "unavailable",
                    "the platform could not make a credential: try again shortly",
                );
            }
        };
        Answer::json(
            StatusCode::CREATED,
            &MadeView {
                credential: made.credential.expose(),
                user: &user.id,
                groups: &user.groups,
                platform_administrator: self.is_administrator(user),
                expires_at: &made.expires_at,
            },
        )
    }

    /// `DELETE /v1/tool-credentials/current`: ends the credential the
    /// request was signed in with.
    pub(super) async fn end_credential(
        &self,
        with: SignedInWith,
        method: &Method,
    ) -> Result<Answer, DbError> {
        if method != Method::DELETE {
            return Ok(Answer::method_not_allowed(method, "DELETE"));
        }
        let SignedInWith::ToolCredential(digest) = with else {
            return Ok(Answer::not_found(
                "this request was not signed in with a tool credential, so there is none to end: send it with the credential in `Authorization: Bearer`",
            ));
        };
        self.credentials.end(digest).await?;
        Ok(Answer {
            status: StatusCode::NO_CONTENT,
            body: Bytes::new(),
        })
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
