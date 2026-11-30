//! The real `routes()` with a host that knows who is calling and nothing
//! else: what is answered before a handler reaches the Platform's parts
//! (`api()` is never reached here, so a test that reaches it fails). What
//! needs the database is pinned by the black-box files named beside each.

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use tower::ServiceExt;

use super::*;
use crate::sign_in::{SignIn, SignedIn, StandInSignIn};
use crate::tool_credentials::{Presented, presented};

struct Callers4;

impl Callers for Callers4 {
    fn sign_in(&self) -> &dyn SignIn {
        &StandInSignIn
    }

    fn identify(
        &self,
        headers: &HeaderMap,
        stated: SignedIn,
    ) -> impl Future<Output = Result<Caller, Unidentified>> + Send {
        let presented = presented(headers);
        async move {
            match presented {
                Presented::Absent => match stated {
                    SignedIn::User(user) => Ok(Caller::User(user, SignedInWith::Otherwise)),
                    SignedIn::NotSignedIn | SignedIn::Malformed(_) => {
                        Err(Unidentified::NotSignedIn)
                    }
                },
                Presented::Present(None) => Err(Unidentified::NotSignedIn),
                Presented::Setup(digest) => Ok(Caller::Setup(digest)),
                Presented::Present(Some(digest)) => Ok(Caller::User(
                    User {
                        id: "tool".to_owned(),
                        groups: Vec::new(),
                    },
                    SignedInWith::ToolCredential(digest),
                )),
            }
        }
    }

    fn is_administrator(&self, user: &User) -> bool {
        user.id == "root"
    }
}

impl ApiHost for Callers4 {
    fn api(&self) -> &Api {
        unreachable!("a test that reaches the Platform's parts needs the database")
    }
}

struct Said {
    status: StatusCode,
    headers: HeaderMap,
    text: String,
}

async fn send(method: Method, uri: &str, headers: &[(&str, &str)], body: Vec<u8>) -> Said {
    let mut request = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = request.body(Body::from(body)).expect("a request");
    let response = routes(Arc::new(Callers4))
        .oneshot(request)
        .await
        .expect("infallible");
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.expect("a body").to_bytes();
    Said {
        status: parts.status,
        headers: parts.headers,
        text: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

const ADA: (&str, &str) = ("x-vm-stand-in-user", "ada");
const ROOT: (&str, &str) = ("x-vm-stand-in-user", "root");
const TOOL: (&str, &str) = ("authorization", "Bearer vmtc_abc");
const SETUP: (&str, &str) = ("authorization", "Bearer vmsc_abc");

fn reason(said: &Said) -> &str {
    said.text
        .split(r#""reason":""#)
        .nth(1)
        .and_then(|rest| rest.split('"').next())
        .unwrap_or_default()
}

/// Each moved path, with the methods it takes as `Allow` lists them.
const MOVED: [(&str, &str); 6] = [
    ("/v1/me", "GET"),
    ("/v1/installation", "GET"),
    ("/v1/tool-sign-ins", "POST"),
    ("/v1/tool-credentials", "POST"),
    ("/v1/tool-credentials/current", "DELETE"),
    ("/v1/oidc", "GET, PUT"),
];

#[tokio::test]
async fn any_other_method_of_a_moved_path_is_405_with_allow_and_head_and_options_are_never_taken() {
    for (path, allow) in MOVED {
        for method in [Method::HEAD, Method::OPTIONS, Method::PATCH, Method::TRACE] {
            let said = send(method.clone(), path, &[ROOT], Vec::new()).await;
            assert_eq!(
                said.status,
                StatusCode::METHOD_NOT_ALLOWED,
                "{method} {path}"
            );
            assert_eq!(said.headers[header::ALLOW], allow, "{method} {path}");
            // A HEAD answer has no body.
            if method == Method::HEAD {
                assert!(said.text.is_empty(), "{path}");
            } else {
                assert_eq!(reason(&said), "method-not-allowed", "{method} {path}");
            }
        }
    }
}

#[tokio::test]
async fn a_wrong_method_is_refused_after_who_is_calling_where_the_path_asks_for_a_user() {
    for (path, _) in MOVED {
        if path == "/v1/installation" || path == "/v1/tool-sign-ins" {
            continue;
        }
        let said = send(Method::PATCH, path, &[], Vec::new()).await;
        assert_eq!(said.status, StatusCode::UNAUTHORIZED, "{path}");
        assert_eq!(said.text, "Not signed in.\n", "{path}");
    }
    // Open to anyone: nobody signed in is still told the method.
    for path in ["/v1/installation", "/v1/tool-sign-ins"] {
        let said = send(Method::PATCH, path, &[], Vec::new()).await;
        assert_eq!(said.status, StatusCode::METHOD_NOT_ALLOWED, "{path}");
    }
}

#[tokio::test]
async fn a_setup_credential_signs_nobody_in_but_for_the_one_route_it_connects() {
    for (path, _) in MOVED {
        if path == "/v1/installation" || path == "/v1/tool-sign-ins" {
            continue;
        }
        for method in [Method::GET, Method::POST, Method::DELETE] {
            let said = send(method.clone(), path, &[SETUP], Vec::new()).await;
            assert_eq!(said.status, StatusCode::UNAUTHORIZED, "{method} {path}");
            assert_eq!(reason(&said), "not-signed-in", "{method} {path}");
            assert!(said.text.contains("setup credential"), "{method} {path}");
        }
    }
    // On `PUT /v1/oidc` only, it is a caller; here a wrong method is told.
    let said = send(Method::PATCH, "/v1/oidc", &[SETUP], Vec::new()).await;
    assert_eq!(said.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn a_tool_credential_cannot_make_another_before_its_body_is_read() {
    // 405 first, then who, then the refusal of the credential, then the body.
    let said = send(Method::GET, "/v1/tool-credentials", &[ADA], Vec::new()).await;
    assert_eq!(said.status, StatusCode::METHOD_NOT_ALLOWED);
    let said = send(
        Method::POST,
        "/v1/tool-credentials",
        &[TOOL],
        b"not json".to_vec(),
    )
    .await;
    assert_eq!(
        (said.status, reason(&said)),
        (StatusCode::FORBIDDEN, "not-with-a-tool-credential")
    );
    let said = send(
        Method::POST,
        "/v1/tool-credentials",
        &[ADA],
        b"not json".to_vec(),
    )
    .await;
    assert_eq!(
        (said.status, reason(&said)),
        (StatusCode::BAD_REQUEST, "malformed")
    );
    // A member is refused too: the body has none.
    let said = send(
        Method::POST,
        "/v1/tool-credentials",
        &[ADA],
        br#"{"a":1}"#.to_vec(),
    )
    .await;
    assert_eq!(said.status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn without_a_tool_credential_there_is_none_to_end() {
    let said = send(
        Method::DELETE,
        "/v1/tool-credentials/current",
        &[ADA],
        Vec::new(),
    )
    .await;
    assert_eq!(
        (said.status, reason(&said)),
        (StatusCode::NOT_FOUND, "not-found")
    );
}

#[tokio::test]
async fn the_connection_of_oidc_is_for_administrators_and_a_big_body_is_told_before_who_may() {
    let small = br#"{}"#.to_vec();
    let said = send(Method::GET, "/v1/oidc", &[ADA], Vec::new()).await;
    assert_eq!(
        (said.status, reason(&said)),
        (StatusCode::FORBIDDEN, "not-an-administrator")
    );
    let said = send(Method::PUT, "/v1/oidc", &[ADA], small).await;
    assert_eq!(
        (said.status, reason(&said)),
        (StatusCode::FORBIDDEN, "not-an-administrator")
    );
    // The body's bound comes before the refusal of who may.
    let big = vec![b' '; 16 * 1024 * 1024 + 1];
    let said = send(Method::PUT, "/v1/oidc", &[ADA], big).await;
    assert_eq!(
        (said.status, reason(&said)),
        (StatusCode::PAYLOAD_TOO_LARGE, "too-large")
    );
}

#[tokio::test]
async fn a_body_of_nobody_signed_in_is_bounded_small_on_the_open_routes() {
    let big = vec![b' '; 64 * 1024 + 1];
    let said = send(Method::POST, "/v1/tool-sign-ins", &[], big).await;
    assert_eq!(
        (said.status, reason(&said)),
        (StatusCode::PAYLOAD_TOO_LARGE, "too-large")
    );
}

#[tokio::test]
async fn a_refusal_at_the_gate_carries_the_json_content_type_but_the_plain_401_is_text() {
    let said = send(Method::PATCH, "/v1/me", &[ROOT], Vec::new()).await;
    assert_eq!(said.headers[header::CONTENT_TYPE], "application/json");
    let said = send(Method::GET, "/v1/me", &[], Vec::new()).await;
    assert_eq!(
        said.headers[header::CONTENT_TYPE],
        "text/plain; charset=utf-8"
    );
}
