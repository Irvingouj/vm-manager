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

/// Each route whose refusal of a method is the plain one (no lookup comes
/// first), with the methods it takes as `Allow` lists them, asked by a
/// Platform administrator so that the administrators' paths answer too.
/// The routes with a lookup before `405` (an Application, a Resource, its
/// Grants, `disable` and `enable`) need the platform's parts for that, and
/// are held by black-box tests (`blackbox/tests/api_*.rs`, `resources_*.rs`);
/// what is answered before the lookup is tested below.
const PLAIN: [(&str, &str); 13] = [
    ("/v1/applications", "GET, POST"),
    ("/v1/admin/applications", "GET"),
    ("/v1/admin/resources", "GET"),
    ("/v1/admin/resources/orders", "GET"),
    ("/v1/admin/grants", "GET"),
    ("/v1/operation-log", "GET"),
    ("/v1/resources", "GET, POST"),
    ("/v1/resources/orders/grants/devs", "DELETE"),
    ("/v1/resources/orders/connection", "PUT"),
    ("/v1/resources/orders/location", "PUT"),
    ("/v1/outbound-hosts", "GET"),
    ("/v1/outbound-hosts/api.example.com", "PUT, DELETE"),
    ("/v1/admin/resources/a", "GET"),
];

#[tokio::test]
async fn every_plain_route_refuses_other_methods_with_the_exact_allow_head_and_options_among_them()
{
    for (path, allow) in PLAIN {
        for method in [Method::HEAD, Method::OPTIONS, Method::PATCH, Method::TRACE] {
            let said = send(method.clone(), path, &[ROOT], Vec::new()).await;
            assert_eq!(
                said.status,
                StatusCode::METHOD_NOT_ALLOWED,
                "{method} {path}"
            );
            assert_eq!(said.headers[header::ALLOW], allow, "{method} {path}");
            if method == Method::HEAD {
                assert!(said.text.is_empty(), "{path}");
            } else {
                assert_eq!(reason(&said), "method-not-allowed", "{method} {path}");
            }
        }
    }
}

/// The administrators' paths, whatever the method.
const FOR_ADMINISTRATORS: [&str; 15] = [
    "/v1/admin/applications",
    "/v1/admin/resources",
    "/v1/admin/resources/orders",
    "/v1/admin/grants",
    "/v1/operation-log",
    "/v1/resources/orders/grants",
    "/v1/resources/orders/grants/devs",
    "/v1/resources/orders/connection",
    "/v1/resources/orders/location",
    "/v1/outbound-hosts/api.example.com",
    "/v1/applications/a/disable",
    "/v1/applications/a/enable",
    "/v1/oidc",
    "/v1/resources",
    "/v1/admin/resources/a",
];

#[tokio::test]
async fn an_administrators_path_refuses_who_is_not_one_whatever_the_method_and_before_the_body() {
    for path in FOR_ADMINISTRATORS {
        for method in [
            Method::GET,
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::PATCH,
            Method::HEAD,
            Method::OPTIONS,
        ] {
            // `GET /v1/resources` is for anyone signed in.
            if path == "/v1/resources" && method == Method::GET {
                continue;
            }
            let said = send(method.clone(), path, &[ADA], b"not json".to_vec()).await;
            assert_eq!(said.status, StatusCode::FORBIDDEN, "{method} {path}");
            // A `HEAD` answer has no body.
            if method != Method::HEAD {
                assert_eq!(reason(&said), "not-an-administrator", "{method} {path}");
            }
        }
    }
    // `PATCH` and `DELETE` of one Resource are the administrators' too; the
    // other methods of it are told to anyone after the Resource is found.
    for method in [Method::PATCH, Method::DELETE] {
        let said = send(method.clone(), "/v1/resources/orders", &[ADA], Vec::new()).await;
        assert_eq!(
            (said.status, reason(&said)),
            (StatusCode::FORBIDDEN, "not-an-administrator"),
            "{method}"
        );
    }
}

#[tokio::test]
async fn nobody_signed_in_is_told_so_before_anything_of_the_path_on_every_route() {
    for path in FOR_ADMINISTRATORS.into_iter().chain([
        "/v1/applications",
        "/v1/applications/a",
        "/v1/resources/orders/structure",
    ]) {
        let said = send(Method::GET, path, &[], Vec::new()).await;
        assert_eq!(said.status, StatusCode::UNAUTHORIZED, "{path}");
    }
}

#[tokio::test]
async fn a_body_past_its_bound_is_413_first_and_the_bound_is_16_mib_or_64_kib_by_the_path() {
    // 64 KiB on the paths of "Resources and Grants in full", whoever sends.
    let past_small = vec![b' '; 64 * 1024 + 1];
    for (method, path) in [
        (Method::POST, "/v1/resources"),
        (Method::PATCH, "/v1/resources/orders"),
        (Method::POST, "/v1/resources/orders/grants"),
        (Method::PUT, "/v1/resources/orders/connection"),
        (Method::PUT, "/v1/resources/orders/location"),
        (Method::GET, "/v1/admin/resources"),
    ] {
        for who in [ADA, ROOT] {
            let said = send(method.clone(), path, &[who], past_small.clone()).await;
            assert_eq!(
                (said.status, reason(&said)),
                (StatusCode::PAYLOAD_TOO_LARGE, "too-large"),
                "{method} {path}"
            );
            assert!(said.text.contains("64 KiB"), "{path}: {}", said.text);
        }
    }
    // 16 MiB on a bundle's path, for a User; 64 KiB is no bound there.
    let said = send(Method::POST, "/v1/applications", &[ADA], past_small).await;
    assert_eq!(
        (said.status, reason(&said)),
        (StatusCode::BAD_REQUEST, "malformed")
    );
    let past_bundle = vec![b' '; 16 * 1024 * 1024 + 1];
    for path in ["/v1/applications", "/v1/applications/a/versions"] {
        let said = send(Method::POST, path, &[ADA], past_bundle.clone()).await;
        assert_eq!(
            (said.status, reason(&said)),
            (StatusCode::PAYLOAD_TOO_LARGE, "too-large"),
            "{path}"
        );
        assert!(said.text.contains("16 MiB"), "{path}: {}", said.text);
    }
}

#[tokio::test]
async fn a_path_the_api_does_not_have_is_404_after_who_is_calling_and_the_bound() {
    for path in [
        "/v1/nothing",
        "/v1/",
        "/v1",
        "/v2/applications",
        "/v1/applications/",
        "/v1/applications/a/b",
        "/v1/applications/a/versions/1/x",
        "/v1/resources/orders/other",
    ] {
        let said = send(Method::GET, path, &[ADA], Vec::new()).await;
        assert_eq!(
            (said.status, reason(&said)),
            (StatusCode::NOT_FOUND, "not-found"),
            "{path}"
        );
        assert!(said.text.contains("/v1/me"), "{path}: it lists the paths");
        let said = send(Method::GET, path, &[], Vec::new()).await;
        assert_eq!(said.status, StatusCode::UNAUTHORIZED, "{path}");
    }
    let said = send(
        Method::POST,
        "/v1/nothing",
        &[ADA],
        vec![b' '; 16 * 1024 * 1024 + 1],
    )
    .await;
    assert_eq!(said.status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn a_name_no_one_can_have_is_not_found_before_the_method_is_told() {
    for method in [Method::GET, Method::PATCH, Method::PUT, Method::HEAD] {
        let said = send(
            method.clone(),
            "/v1/applications/Bad_Name",
            &[ADA],
            Vec::new(),
        )
        .await;
        assert_eq!(said.status, StatusCode::NOT_FOUND, "{method}");
        if method != Method::HEAD {
            assert_eq!(reason(&said), "not-found", "{method}");
        }
    }
    // A Resource's own paths for anyone: GET and the methods it does not take.
    for method in [Method::GET, Method::PUT, Method::POST, Method::HEAD] {
        let said = send(method.clone(), "/v1/resources/BAD", &[ADA], Vec::new()).await;
        assert_eq!(said.status, StatusCode::NOT_FOUND, "{method}");
    }
    let said = send(Method::DELETE, "/v1/resources/BAD", &[ROOT], Vec::new()).await;
    assert_eq!(said.status, StatusCode::NOT_FOUND);
    let said = send(Method::GET, "/v1/admin/resources/BAD", &[ROOT], Vec::new()).await;
    assert_eq!(said.status, StatusCode::NOT_FOUND);
    let said = send(
        Method::GET,
        "/v1/resources/BAD/structure",
        &[ADA],
        Vec::new(),
    )
    .await;
    assert_eq!(said.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_entry_of_the_outbound_list_is_decoded_once_and_a_broken_one_is_400() {
    for uri in [
        "/v1/outbound-hosts/%zz",
        "/v1/outbound-hosts/a%2Fb",
        "/v1/outbound-hosts/%FF",
    ] {
        for method in [Method::PUT, Method::DELETE] {
            let said = send(method, uri, &[ROOT], Vec::new()).await;
            assert_eq!(
                (said.status, reason(&said)),
                (StatusCode::BAD_REQUEST, "malformed"),
                "{uri}"
            );
        }
    }
}

#[tokio::test]
async fn a_body_of_a_route_that_reads_it_first_is_strict() {
    for body in [
        &br#"{"name":"a","other":1}"#[..],
        br#"{"name":"a","name":"b"}"#,
        br#"["a"]"#,
        br#""a""#,
        b"null",
        b"",
        br#"{"name":"a"} {"name":"b"}"#,
    ] {
        let said = send(Method::POST, "/v1/applications", &[ADA], body.to_vec()).await;
        assert_eq!(
            (said.status, reason(&said)),
            (StatusCode::BAD_REQUEST, "malformed"),
            "{}",
            String::from_utf8_lossy(body)
        );
    }
    // A registration holds a password: nothing of it is in the answer.
    let said = send(
        Method::POST,
        "/v1/resources",
        &[ROOT],
        br#"{"name":"d","kind":"postgres","description":"d","owner":"o","contact":"c","connection":{"host":"h","port":5432,"database":"d","read":{"role":"r","password":"secret-password","x":1}}}"#.to_vec(),
    )
    .await;
    assert_eq!(
        (said.status, reason(&said)),
        (StatusCode::BAD_REQUEST, "malformed")
    );
    assert!(said.text.contains("connection.read.x"), "{}", said.text);
    assert!(!said.text.contains("secret-password"), "{}", said.text);
}

/// Every body the API reads is an object, each member once, no member the
/// type does not have: for each type, one that is valid in its first member
/// and what else it is refused for.
fn strict<T: serde::de::DeserializeOwned + extract::Sends>(member: &str) {
    use super::error::BodyProblem;
    let name = member
        .split('"')
        .nth(1)
        .expect("a member is written as \"name\":value")
        .to_owned();
    let problem = |body: String| match extract::ApiJson::<T>::read(body.as_bytes()) {
        Err(super::error::ApiError::Malformed { problem, .. }) => Some(problem),
        Err(_) | Ok(_) => None,
    };
    assert_eq!(
        problem(format!("{{{member},\"zzz\":1}}")),
        Some(BodyProblem::Unknown("zzz".to_owned())),
        "{name}: a member it does not have"
    );
    assert_eq!(
        problem(format!("{{{member},{member}}}")),
        Some(BodyProblem::Twice(name.clone())),
        "{name}: a member twice"
    );
    for body in [
        format!("[{{{member}}}]"),
        "\"a\"".to_owned(),
        "null".to_owned(),
    ] {
        assert_eq!(problem(body), Some(BodyProblem::NotAnObject), "{name}");
    }
    assert_eq!(problem(String::new()), Some(BodyProblem::NotJson), "{name}");
}

#[test]
fn every_body_type_is_refused_for_an_unknown_member_a_repeated_one_and_a_non_object() {
    strict::<forms::CreateIn>(r#""name":"a""#);
    strict::<forms::VersionIn>(r#""bundle":"x""#);
    strict::<forms::ChangeIn<false>>(r#""add":[]"#);
    strict::<forms::ChangeIn<true>>(r#""remove":[]"#);
    strict::<forms::GoBackIn>(r#""from":3"#);
    strict::<forms::RegisterIn>(r#""name":"d""#);
    strict::<forms::PatchIn>(r#""owner":"o""#);
    strict::<forms::LoginsIn>(r#""host":"h""#);
    strict::<forms::LocationIn>(r#""backend":"directory""#);
    strict::<forms::GrantIn>(r#""group":"g""#);
    assert!(extract::ApiJson::<extract::NoMembers>::read(br#"{"a":1}"#).is_err());
    assert!(extract::ApiJson::<extract::NoMembers>::read(b"{}").is_ok());
    assert!(extract::ApiJson::<extract::NoMembers>::read(b"[]").is_err());
}
