//! The API's refusals: [`ApiError`] is the one type a handler or an
//! extractor of the axum-routed API refuses with (ADR 0030), and the one
//! place that writes its answer. A status and a `reason` are written here,
//! in [`ApiError::status`] and [`ApiError::reason`] (rule 12: an outsider
//! reads them, so each is an exhaustive `match`, never `Display`); the
//! `message` is a sentence for a person and may change.
//!
//! The envelope is [`crate::answer`]'s; a refusal that comes from a module
//! earlier than `api` (the OIDC connection's, the tool sign-in's) is an
//! [`Answer`] already, and [`answered`] writes both the same way: JSON, a
//! `content-type` for every status but `204`, and `retry-after` on a `503`.
//! `Allow` is written on a `405`, for the methods the path takes (`HEAD` is
//! never among them: on the API it is `405`).
//!
//! [`Unidentified`] is what the first step, who is calling, refuses with:
//! the plain-text `401` of someone not signed in, or a `503`.

use std::sync::Arc;

use axum::body::Body;
use axum::http::header::{ALLOW, CONTENT_TYPE};
use axum::http::{HeaderValue, Method, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use http_body_util::Full;

use crate::answer::Answer;
use crate::platform_db::DbError;

/// How large a body may be on the path it came to: what the answer says of
/// the bound it passed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Bound {
    /// 64 KiB: a body of someone not signed in, and of the requests that
    /// take a short one whoever sends them.
    Small,
    /// 16 MiB: a bundle.
    Bundle,
}

/// What is wrong with a JSON body, in words that never hold a value of it:
/// at most the name of a member, which the request wrote itself, and the
/// place in the body.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BodyProblem {
    /// Not JSON at all (or not UTF-8, or cut short).
    NotJson,
    /// JSON, but not an object.
    NotAnObject,
    /// A member the body must have is not there.
    Missing(String),
    /// A member the body must not have.
    Unknown(String),
    /// A member given twice.
    Twice(String),
    /// A member is not of the type asked for: where it is (the names of the
    /// members down to it, as `a.b[2]`; never a value) and the place in the
    /// text.
    WrongType {
        path: String,
        line: usize,
        column: usize,
    },
}

impl BodyProblem {
    /// What serde_json's `error` says, as a problem. serde's own text can
    /// hold a value (`invalid type: string "..."`), so it is never passed
    /// on: only the member's name, between the backticks serde puts it in
    /// for the three problems that are about a name, and the place.
    pub(crate) fn of(error: &serde_json::Error, path: &serde_path_to_error::Path) -> Self {
        use serde_json::error::Category;
        if error.classify() != Category::Data {
            return Self::NotJson;
        }
        let said = error.to_string();
        let named = |prefix: &str| {
            said.strip_prefix(prefix)
                .and_then(|rest| rest.split('`').next())
                .map(|name| name.chars().take(MOST_NAME_CHARS).collect::<String>())
        };
        if let Some(name) = named("missing field `") {
            Self::Missing(name)
        } else if let Some(name) = named("unknown field `") {
            Self::Unknown(name)
        } else if let Some(name) = named("duplicate field `") {
            Self::Twice(name)
        } else if said.starts_with("invalid type:") && is_about_an_object(&said) {
            Self::NotAnObject
        } else {
            Self::WrongType {
                path: words_of(path),
                line: error.line(),
                column: error.column(),
            }
        }
    }

    /// The words, for the answer's `message`.
    fn words(&self) -> String {
        match self {
            Self::NotJson => "it is not JSON".to_owned(),
            Self::NotAnObject => "it is not a JSON object".to_owned(),
            Self::Missing(name) => format!("{name} is missing"),
            Self::Unknown(name) => format!("{name} is not a member this takes"),
            Self::Twice(name) => format!("{name} is given twice"),
            Self::WrongType { path, line, column } if path.is_empty() => {
                format!("the body is not of the type asked for, at line {line}, column {column}")
            }
            Self::WrongType { path, line, column } => {
                format!("{path} is not of the type asked for, at line {line}, column {column}")
            }
        }
    }
}

/// The most characters of a member's name a message repeats.
const MOST_NAME_CHARS: usize = 64;

/// The path to a member as `a.b[2]`: the names of the members of the shape,
/// and a name the request wrote itself (a key of a map) cut to
/// [`MOST_NAME_CHARS`]. Never a value.
fn words_of(path: &serde_path_to_error::Path) -> String {
    use serde_path_to_error::Segment;
    let mut words = String::new();
    for segment in path.iter() {
        match segment {
            Segment::Seq { index } => words.push_str(&format!("[{index}]")),
            Segment::Map { key } | Segment::Enum { variant: key } => {
                if !words.is_empty() {
                    words.push('.');
                }
                words.extend(key.chars().take(MOST_NAME_CHARS));
            }
            Segment::Unknown => {}
        }
    }
    words
}

/// Whether serde's `invalid type` text ends in what [`crate::open::ObjectOnly`]
/// expects. Only a choice between two fixed sentences: the text is never
/// repeated.
fn is_about_an_object(said: &str) -> bool {
    let without_place = said
        .rsplit_once(" at line ")
        .map_or(said, |(before, _)| before);
    without_place.ends_with(", expected an object")
}

/// Why the API refuses a request.
#[derive(Debug, thiserror::Error)]
pub(crate) enum ApiError {
    /// `401`: nobody is signed in, or a request that needs a User has none.
    #[error("not signed in")]
    NotSignedIn,
    /// `401`: the setup credential is not the live one.
    #[error("the setup credential is not the live one")]
    SetupRefused,
    /// `403`: only Platform administrators may.
    #[error("not a Platform administrator")]
    NotAnAdministrator,
    /// `403`: a tool credential cannot make another.
    #[error("a tool credential cannot make another")]
    NotWithAToolCredential,
    /// `404`: the request was not signed in with a tool credential.
    #[error("no tool credential to end")]
    NoToolCredential,
    /// `404`: OIDC is not connected.
    #[error("OIDC is not connected")]
    OidcNotConnected,
    /// `409`: the stand-in sign-in is on, which cannot be with OIDC.
    #[error("the stand-in sign-in is on")]
    StandInSignIn,
    /// `409`: the program has no installation's key.
    #[error("no installation's key")]
    NoSecretKey,
    /// `409`: the installation does not sign in through the browser.
    #[error("no sign-in of the tool can be confirmed")]
    SignInNotConfirmed,
    /// `405`: the path does not take this method.
    #[error("{method} is not allowed")]
    MethodNotAllowed {
        method: Method,
        allow: Arc<[Method]>,
    },
    /// `400`: the body is not the JSON asked for.
    #[error("the body is not the JSON asked for")]
    Malformed {
        problem: BodyProblem,
        form: &'static str,
    },
    /// `400`: the query is not what the path takes.
    #[error("the query is not what the path takes")]
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "taken by the routes of the next batches (api/inputs.rs)"
        )
    )]
    BadQuery(&'static str),
    /// `400`: a segment of the path is not written as it must be.
    #[error("a segment of the path is not written as it must be")]
    #[cfg_attr(
        not(test),
        expect(
            dead_code,
            reason = "taken by the routes of the next batches (api/inputs.rs)"
        )
    )]
    BadSegment(&'static str),
    /// `404`: no Application of this name.
    #[error("no such Application")]
    NoApplication,
    /// `404`: no Resource of this name.
    #[error("no such Resource")]
    NoResource,
    /// `413`: the body is larger than the bound.
    #[error("the body is larger than {0:?}")]
    TooLarge(Bound),
    /// `408`: the body did not arrive in time.
    #[error("the body did not arrive in time")]
    TimedOut,
    /// `503`: the platform database cannot be reached (logged when it is
    /// answered).
    #[error(transparent)]
    Database(#[from] DbError),
    /// `503`: the identity provider cannot be asked for the Groups.
    #[error("the company's sign-in cannot be asked")]
    SignInUnreachable,
    /// `503`: the platform could not make a credential.
    #[error("no randomness")]
    NoRandomness,
    /// `500`: the route was registered without what its extractors need.
    #[error("a route was registered without its gate")]
    Internal,
}

impl ApiError {
    /// The status the answer has.
    pub(crate) fn status(&self) -> StatusCode {
        match self {
            Self::NotSignedIn | Self::SetupRefused => StatusCode::UNAUTHORIZED,
            Self::NotAnAdministrator | Self::NotWithAToolCredential => StatusCode::FORBIDDEN,
            Self::NoToolCredential
            | Self::OidcNotConnected
            | Self::NoApplication
            | Self::NoResource => StatusCode::NOT_FOUND,
            Self::StandInSignIn | Self::NoSecretKey | Self::SignInNotConfirmed => {
                StatusCode::CONFLICT
            }
            Self::MethodNotAllowed { .. } => StatusCode::METHOD_NOT_ALLOWED,
            Self::Malformed { .. } | Self::BadQuery(_) | Self::BadSegment(_) => {
                StatusCode::BAD_REQUEST
            }
            Self::TooLarge(_) => StatusCode::PAYLOAD_TOO_LARGE,
            Self::TimedOut => StatusCode::REQUEST_TIMEOUT,
            Self::Database(_) | Self::SignInUnreachable | Self::NoRandomness => {
                StatusCode::SERVICE_UNAVAILABLE
            }
            Self::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }

    /// The `reason`: a word, the same on every installation.
    pub(crate) fn reason(&self) -> &'static str {
        match self {
            Self::NotSignedIn | Self::SetupRefused => "not-signed-in",
            Self::NotAnAdministrator => "not-an-administrator",
            Self::NotWithAToolCredential => "not-with-a-tool-credential",
            Self::NoToolCredential
            | Self::OidcNotConnected
            | Self::NoApplication
            | Self::NoResource => "not-found",
            Self::StandInSignIn => "stand-in-sign-in",
            Self::NoSecretKey => "no-secret-key",
            Self::SignInNotConfirmed => "sign-in-not-confirmed",
            Self::MethodNotAllowed { .. } => "method-not-allowed",
            Self::Malformed { .. } | Self::BadQuery(_) | Self::BadSegment(_) => "malformed",
            Self::TooLarge(_) => "too-large",
            Self::TimedOut => "timed-out",
            Self::Database(_) | Self::SignInUnreachable | Self::NoRandomness => "unavailable",
            Self::Internal => "internal",
        }
    }

    /// The sentence for a person: what the answer's `message` carries.
    fn message(&self) -> String {
        match self {
            Self::NotSignedIn => {
                "not signed in: sign in with `vibe sign-in`, then ask again".to_owned()
            }
            Self::SetupRefused => {
                "the setup credential is used up, replaced or expired: run `vibe setup` again"
                    .to_owned()
            }
            Self::NotAnAdministrator => {
                "only Platform administrators may do this: ask one".to_owned()
            }
            Self::NotWithAToolCredential => {
                "a tool credential cannot make another: sign in again with `vibe sign-in`"
                    .to_owned()
            }
            Self::NoToolCredential => "this request was not signed in with a tool credential, so there is none to end: send it with the credential in `Authorization: Bearer`".to_owned(),
            Self::OidcNotConnected => "OIDC is not connected: a Platform administrator connects it with `vibe admin connect-oidc`".to_owned(),
            Self::StandInSignIn => "this installation was started with --stand-in-sign-in, which cannot be on together with OIDC: start it without the stand-in to connect OIDC".to_owned(),
            Self::NoSecretKey => "this installation was started without an installation's key (VIBE_SECRET_KEY), so it can keep no client secret: start it with one, then connect OIDC".to_owned(),
            Self::SignInNotConfirmed => "no sign-in of the tool has been confirmed: this installation does not sign in through the browser".to_owned(),
            Self::MethodNotAllowed { method, allow } => {
                let methods: Vec<&str> = allow.iter().map(Method::as_str).collect();
                format!(
                    "this path does not take {method}: use {}",
                    methods.join(" or ")
                )
            }
            Self::Malformed { problem, form } => format!(
                "the body is not the JSON asked for ({}): send {form}",
                problem.words()
            ),
            Self::BadQuery(words) | Self::BadSegment(words) => (*words).to_owned(),
            Self::NoApplication => {
                "no such Application: create it with POST /v1/applications".to_owned()
            }
            Self::NoResource => "no such Resource: list them at /v1/resources".to_owned(),
            Self::TooLarge(Bound::Small) => {
                "the body is larger than 64 KiB: send what this path takes".to_owned()
            }
            Self::TooLarge(Bound::Bundle) => {
                "the body is larger than 16 MiB: send a smaller bundle".to_owned()
            }
            Self::TimedOut => "the body did not arrive in time: send it again".to_owned(),
            Self::Database(_) => {
                "the platform could not reach its database: try again shortly".to_owned()
            }
            Self::SignInUnreachable => "the company's sign-in cannot be asked for your Groups just now: try again shortly".to_owned(),
            Self::NoRandomness => {
                "the platform could not make a credential: try again shortly".to_owned()
            }
            Self::Internal => "the platform could not answer this request".to_owned(),
        }
    }

    /// The answer, as [`Answer`] holds one.
    pub(crate) fn answer(&self) -> Answer {
        match self {
            // Also logs, once, as every other `503` of the database does.
            Self::Database(error) => Answer::unavailable(error),
            other => Answer::error(other.status(), other.reason(), &other.message()),
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let mut response = self.answer().into_response();
        if let Self::MethodNotAllowed { allow, .. } = &self {
            let methods: Vec<&str> = allow.iter().map(Method::as_str).collect();
            if let Ok(value) = HeaderValue::from_str(&methods.join(", ")) {
                response.headers_mut().insert(ALLOW, value);
            }
        }
        response
    }
}

/// An [`Answer`] as an HTTP response: JSON (not for `204`, which has no
/// body), and `retry-after` on a `503`.
pub(crate) fn answered(answer: Answer) -> hyper::Response<Full<Bytes>> {
    let mut response = hyper::Response::new(Full::new(answer.body));
    *response.status_mut() = answer.status;
    if answer.status != StatusCode::NO_CONTENT {
        response
            .headers_mut()
            .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    }
    if answer.status == StatusCode::SERVICE_UNAVAILABLE {
        crate::theme::retry_after(response.headers_mut());
    }
    response
}

impl IntoResponse for Answer {
    fn into_response(self) -> Response {
        answered(self).map(Body::new)
    }
}

/// Why the first step, who is calling, refuses.
#[derive(Debug, thiserror::Error)]
pub(crate) enum Unidentified {
    /// Nobody is signed in, or what was presented signs nobody in.
    #[error("not signed in")]
    NotSignedIn,
    /// The platform database cannot be reached.
    #[error(transparent)]
    Database(#[from] DbError),
    /// The identity provider cannot be asked for the Groups.
    #[error("the company's sign-in cannot be asked")]
    SignInUnreachable,
}

impl Unidentified {
    /// The JSON answer; `None` for the plain-text `401`, which is the same
    /// on every host of the platform's own and is written by
    /// [`Unidentified::into_response`].
    pub(crate) fn answer(self) -> Option<Answer> {
        match self {
            Self::NotSignedIn => None,
            Self::Database(error) => Some(ApiError::Database(error).answer()),
            Self::SignInUnreachable => Some(ApiError::SignInUnreachable.answer()),
        }
    }
}

impl IntoResponse for Unidentified {
    fn into_response(self) -> Response {
        match self.answer() {
            Some(answer) => answer.into_response(),
            None => crate::sign_in::not_signed_in_refusal().map(Body::new),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    async fn read(response: Response) -> (StatusCode, hyper::HeaderMap, String) {
        let (parts, body) = response.into_parts();
        let bytes = body.collect().await.expect("a body").to_bytes();
        (
            parts.status,
            parts.headers,
            String::from_utf8_lossy(&bytes).into_owned(),
        )
    }

    #[tokio::test]
    async fn a_refusal_is_the_envelope_with_its_status_and_reason() {
        let (status, headers, body) = read(ApiError::NotAnAdministrator.into_response()).await;
        assert_eq!(status, StatusCode::FORBIDDEN);
        assert_eq!(headers[CONTENT_TYPE], "application/json");
        assert!(headers.get(ALLOW).is_none());
        assert_eq!(
            body,
            r#"{"error":{"reason":"not-an-administrator","message":"only Platform administrators may do this: ask one"}}"#
        );
    }

    #[tokio::test]
    async fn a_503_asks_to_try_again_and_a_405_says_what_the_path_takes() {
        let (status, headers, _) = read(ApiError::SignInUnreachable.into_response()).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(headers["retry-after"], "10");
        let refused = ApiError::MethodNotAllowed {
            method: Method::POST,
            allow: Arc::from([Method::GET, Method::PUT]),
        };
        let (status, headers, body) = read(refused.into_response()).await;
        assert_eq!(status, StatusCode::METHOD_NOT_ALLOWED);
        assert_eq!(headers[ALLOW], "GET, PUT");
        assert!(headers.get("retry-after").is_none());
        assert!(body.contains("this path does not take POST: use GET or PUT"));
    }

    #[tokio::test]
    async fn the_plain_401_is_text_with_the_platforms_own_headers() {
        let (status, headers, body) = read(Unidentified::NotSignedIn.into_response()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert_eq!(headers[CONTENT_TYPE], "text/plain; charset=utf-8");
        assert_eq!(headers["cache-control"], "no-store");
        assert_eq!(body, "Not signed in.\n");
    }

    #[test]
    fn every_status_has_its_reason_and_a_204_has_no_content_type() {
        let refused = [
            (ApiError::NotSignedIn, 401, "not-signed-in"),
            (ApiError::SetupRefused, 401, "not-signed-in"),
            (ApiError::NoToolCredential, 404, "not-found"),
            (ApiError::StandInSignIn, 409, "stand-in-sign-in"),
            (ApiError::TooLarge(Bound::Small), 413, "too-large"),
            (ApiError::TimedOut, 408, "timed-out"),
            (ApiError::NoRandomness, 503, "unavailable"),
            (ApiError::Internal, 500, "internal"),
        ];
        for (error, status, reason) in refused {
            assert_eq!(error.status().as_u16(), status, "{error}");
            assert_eq!(error.reason(), reason, "{error}");
        }
        let empty = answered(Answer {
            status: StatusCode::NO_CONTENT,
            body: Bytes::new(),
        });
        assert!(empty.headers().get(CONTENT_TYPE).is_none());
    }

    #[test]
    fn a_body_problem_names_a_member_and_never_a_value() {
        #[derive(Debug, serde::Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Asked {
            #[expect(dead_code, reason = "read only to be refused")]
            name: String,
        }
        let problem = |text: &str| {
            let mut reader = serde_json::Deserializer::from_str(text);
            serde_path_to_error::deserialize::<_, crate::open::ObjectOnly<Asked>>(&mut reader)
                .err()
                .map(|e| BodyProblem::of(e.inner(), e.path()))
        };
        assert_eq!(problem("{"), Some(BodyProblem::NotJson));
        assert_eq!(problem(""), Some(BodyProblem::NotJson));
        assert_eq!(problem("[1]"), Some(BodyProblem::NotAnObject));
        assert_eq!(problem("\"secret\""), Some(BodyProblem::NotAnObject));
        assert_eq!(problem("{}"), Some(BodyProblem::Missing("name".to_owned())));
        assert_eq!(
            problem(r#"{"name":"a","other":"secret"}"#),
            Some(BodyProblem::Unknown("other".to_owned()))
        );
        assert_eq!(
            problem(r#"{"name":"a","name":"b"}"#),
            Some(BodyProblem::Twice("name".to_owned()))
        );
        let cut = problem(r#"{"name":"secret-value-7" "#);
        assert_eq!(cut, Some(BodyProblem::NotJson));
        let wrong = problem(r#"{"name":7}"#).expect("refused");
        assert!(
            matches!(&wrong, BodyProblem::WrongType { path, .. } if path == "name"),
            "{wrong:?}"
        );
        assert!(
            wrong
                .words()
                .starts_with("name is not of the type asked for")
        );
        for text in [
            r#"{"name":"secret-value-7","x":1}"#,
            r#"{"name":["secret-value-7"]}"#,
        ] {
            let words = problem(text).map(|p| p.words()).unwrap_or_default();
            assert!(!words.contains("secret"), "{words}");
        }
    }
}
