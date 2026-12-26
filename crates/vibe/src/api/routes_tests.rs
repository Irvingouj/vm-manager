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
use crate::sign_in::{SignIn, StandInSignIn};
use crate::tool_credentials::{Presented, presented};

struct Callers4;

impl Callers for Callers4 {
    fn sign_in(&self) -> &dyn SignIn {
        &StandInSignIn
    }

    fn identify(
        &self,
        headers: &HeaderMap,
        stated: crate::sign_in::Stated,
    ) -> impl Future<Output = Result<Caller, Unidentified>> + Send {
        let presented = presented(headers);
        async move {
            match presented {
                Presented::Absent => Caller::stated(stated),
                Presented::Present(None) => Err(Unidentified::NotSignedIn),
                Presented::Setup(digest) => Ok(Caller::Setup(digest)),
                Presented::Present(Some(digest)) => Ok(Caller::scripted_tool(digest)),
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
const PLAIN: [(&str, &str); 19] = [
    ("/v1/applications", "GET, POST"),
    ("/v1/administrators", "GET, POST"),
    ("/v1/admin/applications", "GET"),
    ("/v1/admin/drift", "GET"),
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
    ("/v1/directory-groups", "GET"),
    ("/v1/limits", "GET"),
    ("/v1/limits/request-time", "PUT, DELETE"),
    ("/v1/retention", "GET, PUT, DELETE"),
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

/// Who may, as the contract says it of a method of a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Who {
    /// Anyone, signed in or not.
    Anyone,
    /// Any signed-in User.
    User,
    /// A Platform administrator.
    Admin,
    /// A Platform administrator, or the setup credential.
    SetupOrAdmin,
}

/// A path of the API, the methods it takes with who may of each, and who
/// may of every other method (which is told `405`, or the lookup's `404`,
/// only to who may). **Written from `blackbox/CONTRACT.md`** ("The platform's
/// API", "Contributors and sharing", "What Platform administrators see and
/// stop: Who may", "Resources and Grants in full: Who may", "Outbound calls:
/// The list", "Connecting OIDC"), never from `routes()`.
struct Policy {
    /// A path of it, as a request writes it.
    uri: &'static str,
    /// The pattern `routes()` registers it at.
    pattern: &'static str,
    taken: &'static [(&'static str, Who)],
    others: Who,
}

const POLICY: [Policy; 57] = {
    use Who::{Admin, Anyone, SetupOrAdmin, User};
    [
        Policy {
            uri: "/v1/me",
            pattern: "/v1/me",
            taken: &[("GET", User)],
            others: User,
        },
        Policy {
            uri: "/v1/installation",
            pattern: "/v1/installation",
            taken: &[("GET", Anyone)],
            others: Anyone,
        },
        Policy {
            uri: "/v1/tool-sign-ins",
            pattern: "/v1/tool-sign-ins",
            taken: &[("POST", Anyone)],
            others: Anyone,
        },
        Policy {
            uri: "/v1/tool-credentials",
            pattern: "/v1/tool-credentials",
            taken: &[("POST", User)],
            others: User,
        },
        Policy {
            uri: "/v1/tool-credentials/current",
            pattern: "/v1/tool-credentials/current",
            taken: &[("DELETE", User)],
            others: User,
        },
        Policy {
            uri: "/v1/oidc",
            pattern: "/v1/oidc",
            taken: &[("GET", Admin), ("PUT", SetupOrAdmin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/applications",
            pattern: "/v1/applications",
            taken: &[("GET", User), ("POST", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a",
            pattern: "/v1/applications/{name}",
            taken: &[("GET", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/drift",
            pattern: "/v1/applications/{name}/drift",
            taken: &[("GET", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/versions",
            pattern: "/v1/applications/{name}/versions",
            taken: &[("GET", User), ("POST", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/versions/1",
            pattern: "/v1/applications/{name}/versions/{number}",
            taken: &[("GET", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/versions/1/static",
            pattern: "/v1/applications/{name}/versions/{number}/static",
            taken: &[("GET", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/static/missing",
            pattern: "/v1/applications/{name}/static/missing",
            taken: &[("POST", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/static/files/00",
            pattern: "/v1/applications/{name}/static/files/{sha256}",
            taken: &[("PUT", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/static/1/missing",
            pattern: "/v1/applications/{name}/static/{application_id}/missing",
            taken: &[("POST", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/static/1/files/00",
            pattern: "/v1/applications/{name}/static/{application_id}/files/{sha256}",
            taken: &[("PUT", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/delete",
            pattern: "/v1/applications/{name}/delete",
            taken: &[("POST", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/go-back",
            pattern: "/v1/applications/{name}/go-back",
            taken: &[("POST", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/git/1/info/refs",
            pattern: "/v1/applications/{name}/git/{application_id}/info/refs",
            taken: &[("GET", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/git/1/git-upload-pack",
            pattern: "/v1/applications/{name}/git/{application_id}/git-upload-pack",
            taken: &[("POST", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/git/1/git-receive-pack",
            pattern: "/v1/applications/{name}/git/{application_id}/git-receive-pack",
            taken: &[("POST", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/source",
            pattern: "/v1/applications/{name}/source",
            taken: &[("GET", User), ("POST", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/pushes",
            pattern: "/v1/applications/{name}/pushes",
            taken: &[("GET", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/logs",
            pattern: "/v1/applications/{name}/logs",
            taken: &[("GET", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/contributors",
            pattern: "/v1/applications/{name}/contributors",
            taken: &[("POST", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/sharing",
            pattern: "/v1/applications/{name}/sharing",
            taken: &[("POST", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/secrets",
            pattern: "/v1/applications/{name}/secrets",
            taken: &[("GET", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/secrets/speech",
            pattern: "/v1/applications/{name}/secrets/{binding}",
            taken: &[("PUT", Admin), ("DELETE", Admin)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/jobs",
            pattern: "/v1/applications/{name}/jobs",
            taken: &[("GET", User), ("POST", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/jobs/123",
            pattern: "/v1/applications/{name}/jobs/{id}",
            taken: &[("POST", User)],
            others: User,
        },
        Policy {
            uri: "/v1/applications/a/disable",
            pattern: "/v1/applications/{name}/disable",
            taken: &[("POST", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/applications/a/enable",
            pattern: "/v1/applications/{name}/enable",
            taken: &[("POST", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/applications/a/history-keys/rotate",
            pattern: "/v1/applications/{name}/history-keys/rotate",
            taken: &[("POST", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/admin/applications/a/restore",
            pattern: "/v1/admin/applications/{name}/restore",
            taken: &[("POST", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/admin/applications",
            pattern: "/v1/admin/applications",
            taken: &[("GET", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/admin/drift",
            pattern: "/v1/admin/drift",
            taken: &[("GET", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/admin/resources",
            pattern: "/v1/admin/resources",
            taken: &[("GET", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/admin/resources/orders",
            pattern: "/v1/admin/resources/{name}",
            taken: &[("GET", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/admin/grants",
            pattern: "/v1/admin/grants",
            taken: &[("GET", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/operation-log",
            pattern: "/v1/operation-log",
            taken: &[("GET", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/administrators",
            pattern: "/v1/administrators",
            taken: &[("GET", Admin), ("POST", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/groups",
            pattern: "/v1/groups",
            taken: &[("GET", User), ("POST", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/groups/crew",
            pattern: "/v1/groups/{name}",
            taken: &[("GET", Admin), ("POST", Admin), ("DELETE", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/groups/crew/members",
            pattern: "/v1/groups/{name}/members",
            taken: &[("POST", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/directory-groups",
            pattern: "/v1/directory-groups",
            taken: &[("GET", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/resources",
            pattern: "/v1/resources",
            taken: &[("GET", User), ("POST", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/resources/orders",
            pattern: "/v1/resources/{name}",
            taken: &[("GET", User), ("PATCH", Admin), ("DELETE", Admin)],
            others: User,
        },
        Policy {
            uri: "/v1/resources/orders/grants",
            pattern: "/v1/resources/{name}/grants",
            taken: &[("GET", Admin), ("POST", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/resources/orders/grants/devs",
            pattern: "/v1/resources/{name}/grants/{group}",
            taken: &[("DELETE", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/resources/orders/structure",
            pattern: "/v1/resources/{name}/structure",
            taken: &[("GET", User)],
            others: User,
        },
        Policy {
            uri: "/v1/resources/orders/connection",
            pattern: "/v1/resources/{name}/connection",
            taken: &[("PUT", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/resources/orders/location",
            pattern: "/v1/resources/{name}/location",
            taken: &[("PUT", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/outbound-hosts",
            pattern: "/v1/outbound-hosts",
            taken: &[("GET", User)],
            others: User,
        },
        Policy {
            uri: "/v1/outbound-hosts/api.example.com",
            pattern: "/v1/outbound-hosts/{entry}",
            taken: &[("PUT", Admin), ("DELETE", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/limits",
            pattern: "/v1/limits",
            taken: &[("GET", User)],
            others: User,
        },
        Policy {
            uri: "/v1/limits/request-time",
            pattern: "/v1/limits/{name}",
            taken: &[("PUT", Admin), ("DELETE", Admin)],
            others: Admin,
        },
        Policy {
            uri: "/v1/retention",
            pattern: "/v1/retention",
            taken: &[("GET", User), ("PUT", Admin), ("DELETE", Admin)],
            others: User,
        },
    ]
};

/// What a request came to: an answer of the gate or of an extractor, or the
/// handler itself, which here reaches the Platform's parts and so panics
/// (`api()` is `unreachable!`): who may was let through.
enum Came {
    Said(Said),
    Reached,
}

async fn came(method: &Method, uri: &str, headers: &[(&str, &str)], body: &[u8]) -> Came {
    let method = method.clone();
    let uri = uri.to_owned();
    let headers: Vec<(String, String)> = headers
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    let body = body.to_vec();
    #[expect(
        clippy::disallowed_methods,
        reason = "test: the handle is awaited below, and a panic of the route is read from it as `Came::Reached`"
    )]
    let task = tokio::spawn(async move {
        let headers: Vec<(&str, &str)> = headers
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect();
        send(method, &uri, &headers, body).await
    });
    match task.await {
        Ok(said) => Came::Said(said),
        Err(error) if error.is_panic() => Came::Reached,
        Err(error) => panic!("the request's task ended: {error}"),
    }
}

fn refused_not_signed_in(came: &Came) -> bool {
    matches!(came, Came::Said(said) if said.status == StatusCode::UNAUTHORIZED)
}

fn refused_not_an_administrator(came: &Came) -> bool {
    matches!(came, Came::Said(said) if said.status == StatusCode::FORBIDDEN
        && (said.text.is_empty() || reason(said) == "not-an-administrator"))
}

#[tokio::test]
async fn who_may_is_what_the_contract_says_for_every_method_of_every_route() {
    let methods = [
        Method::GET,
        Method::POST,
        Method::PUT,
        Method::PATCH,
        Method::DELETE,
        Method::HEAD,
        Method::OPTIONS,
        Method::TRACE,
    ];
    for row in &POLICY {
        for method in &methods {
            let level = row
                .taken
                .iter()
                .find(|(taken, _)| *taken == method.as_str())
                .map_or(row.others, |(_, level)| *level);
            let at = format!("{method} {} ({level:?})", row.uri);
            // Nobody signed in: told so, but where anyone may.
            let nobody = came(method, row.uri, &[], b"not json").await;
            assert_eq!(
                refused_not_signed_in(&nobody),
                level != Who::Anyone,
                "{at}: nobody"
            );
            // A User who is not an administrator: refused where it is for
            // administrators (the setup credential aside), else let through.
            let ada = came(method, row.uri, &[ADA], b"not json").await;
            assert!(!refused_not_signed_in(&ada), "{at}: ada is signed in");
            assert_eq!(
                refused_not_an_administrator(&ada),
                matches!(level, Who::Admin | Who::SetupOrAdmin),
                "{at}: ada"
            );
            // An administrator is let through everywhere.
            let root = came(method, row.uri, &[ROOT], b"not json").await;
            assert!(
                !refused_not_signed_in(&root) && !refused_not_an_administrator(&root),
                "{at}: root"
            );
            // The setup credential signs nobody in but for the one method.
            let setup = came(method, row.uri, &[SETUP], b"not json").await;
            assert_eq!(
                refused_not_signed_in(&setup),
                !matches!(level, Who::Anyone | Who::SetupOrAdmin),
                "{at}: the setup credential"
            );
        }
    }
}

#[test]
fn the_routes_registered_are_exactly_the_patterns_of_api_path_each_once() {
    // What the tool requests is built of `ApiPath`, whose patterns are
    // `ApiPattern`: the server registers all of them, and no other.
    let mut registered: Vec<&str> = registered_paths(Arc::new(Callers4));
    registered.sort_unstable();
    let mut patterns: Vec<&str> = crate::api_path::ApiPattern::ALL
        .iter()
        .map(|pattern| pattern.word())
        .collect();
    patterns.sort_unstable();
    assert_eq!(registered, patterns);
}

#[test]
fn the_policy_table_and_the_routes_registered_are_the_same_set_of_paths() {
    // The paths `routes()` registers come from the code (`Table::register`
    // records each); a route that is not in the table, or a row whose path
    // is not registered, fails here, and so does a row whose `uri` is not
    // a path of its `pattern`.
    let mut registered: Vec<&str> = registered_paths(Arc::new(Callers4));
    registered.sort_unstable();
    let mut written: Vec<&str> = POLICY.iter().map(|row| row.pattern).collect();
    written.sort_unstable();
    assert_eq!(
        registered, written,
        "left: what routes() registers; right: the table of who may"
    );
    for row in &POLICY {
        let uri: Vec<&str> = row.uri.split('/').collect();
        let pattern: Vec<&str> = row.pattern.split('/').collect();
        assert!(
            uri.len() == pattern.len()
                && uri
                    .iter()
                    .zip(&pattern)
                    .all(|(u, p)| u == p || (p.starts_with('{') && !u.is_empty())),
            "{} is not a path of {}",
            row.uri,
            row.pattern
        );
    }
}

#[tokio::test]
async fn nobody_signed_in_is_told_so_before_anything_of_the_path_on_every_route() {
    for row in POLICY.iter().filter(|row| row.others != Who::Anyone) {
        let said = send(Method::GET, row.uri, &[], Vec::new()).await;
        assert_eq!(said.status, StatusCode::UNAUTHORIZED, "{}", row.uri);
    }
}

/// An empty segment where the path has a name or a Group: `404` for the
/// name nobody has, as before (`/v1/applications//disable` was the
/// `disable` of an Application called ""), and who may first. Each form,
/// with the status an administrator and one who is not were given.
#[tokio::test]
async fn an_empty_segment_is_answered_as_the_name_nobody_has_after_who_may() {
    // (method, uri, the administrator's answer, whether the others are
    // refused first.)
    let forms: [(Method, &str, StatusCode, &str, bool); 12] = [
        (
            Method::GET,
            "/v1/admin/resources/",
            StatusCode::NOT_FOUND,
            "not-found",
            true,
        ),
        (
            Method::POST,
            "/v1/applications//disable",
            StatusCode::NOT_FOUND,
            "not-found",
            true,
        ),
        (
            Method::POST,
            "/v1/applications//enable",
            StatusCode::NOT_FOUND,
            "not-found",
            true,
        ),
        (
            Method::GET,
            "/v1/resources//grants",
            StatusCode::NOT_FOUND,
            "not-found",
            true,
        ),
        (
            Method::POST,
            "/v1/resources//grants",
            StatusCode::NOT_FOUND,
            "not-found",
            true,
        ),
        (
            Method::PUT,
            "/v1/outbound-hosts/",
            StatusCode::BAD_REQUEST,
            "malformed",
            true,
        ),
        (
            Method::DELETE,
            "/v1/outbound-hosts/",
            StatusCode::BAD_REQUEST,
            "malformed",
            true,
        ),
        (
            Method::PUT,
            "/v1/resources//connection",
            StatusCode::NOT_FOUND,
            "not-found",
            true,
        ),
        (
            Method::PUT,
            "/v1/resources//location",
            StatusCode::NOT_FOUND,
            "not-found",
            true,
        ),
        // For anyone signed in, as the paths with a name are.
        (
            Method::GET,
            "/v1/applications/",
            StatusCode::NOT_FOUND,
            "not-found",
            false,
        ),
        (
            Method::GET,
            "/v1/applications//logs",
            StatusCode::NOT_FOUND,
            "not-found",
            false,
        ),
        (
            Method::GET,
            "/v1/resources//structure",
            StatusCode::NOT_FOUND,
            "not-found",
            false,
        ),
    ];
    for (method, uri, status, why, administrators) in forms {
        let root = send(method.clone(), uri, &[ROOT], Vec::new()).await;
        assert_eq!(
            (root.status, reason(&root)),
            (status, why),
            "{method} {uri}: root"
        );
        let ada = send(method.clone(), uri, &[ADA], Vec::new()).await;
        if administrators {
            assert_eq!(
                (ada.status, reason(&ada)),
                (StatusCode::FORBIDDEN, "not-an-administrator"),
                "{method} {uri}: ada"
            );
        } else {
            assert_eq!(
                (ada.status, reason(&ada)),
                (status, why),
                "{method} {uri}: ada"
            );
        }
        let nobody = send(method.clone(), uri, &[], Vec::new()).await;
        assert_eq!(
            nobody.status,
            StatusCode::UNAUTHORIZED,
            "{method} {uri}: nobody"
        );
    }
    // A method the outbound entry does not take, asked by an administrator
    // with an empty entry: the method is told, as with an entry.
    let said = send(Method::GET, "/v1/outbound-hosts/", &[ROOT], Vec::new()).await;
    assert_eq!(said.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(said.headers[header::ALLOW], "PUT, DELETE");
    // `/v1/resources/` is the Resource called "": a User is told `404`.
    let said = send(Method::GET, "/v1/resources/", &[ADA], Vec::new()).await;
    assert_eq!(
        (said.status, reason(&said)),
        (StatusCode::NOT_FOUND, "not-found")
    );
}

#[tokio::test]
async fn the_structure_of_a_resource_takes_a_body_as_big_as_any_not_64_kib() {
    // `GET /v1/resources/<name>/structure` is not one of "Resources and
    // Grants in full": its body is bounded at 16 MiB for a User, so a body
    // past 64 KiB goes on to the handler (here: the Platform's parts).
    let past_small = vec![b' '; 64 * 1024 + 1];
    let said = came(
        &Method::GET,
        "/v1/resources/orders/structure",
        &[ADA],
        &past_small,
    )
    .await;
    assert!(
        !matches!(&said, Came::Said(said) if said.status == StatusCode::PAYLOAD_TOO_LARGE),
        "a body past 64 KiB is for the handler, not `too-large`"
    );
    let past_bundle = vec![b' '; 16 * 1024 * 1024 + 1];
    let said = send(
        Method::GET,
        "/v1/resources/orders/structure",
        &[ADA],
        past_bundle,
    )
    .await;
    assert_eq!(
        (said.status, reason(&said)),
        (StatusCode::PAYLOAD_TOO_LARGE, "too-large")
    );
    assert!(said.text.contains("16 MiB"), "{}", said.text);
}

#[test]
fn a_list_is_bounded_while_it_is_read_a_16_mib_array_of_empty_entries_is_refused_unbuilt() {
    use super::error::{ApiError, BodyProblem};
    // 16 MiB of `{},`: about 5.5 million elements. The array is refused at
    // the 101st, as it is read: no list of the rest is ever made.
    let mut body = String::with_capacity(16 * 1024 * 1024 + 16);
    body.push_str(r#"{"add":["#);
    while body.len() < 16 * 1024 * 1024 {
        body.push_str("{},");
    }
    body.push_str("{}]}");
    for list in ["add", "remove"] {
        let body = body.replacen("\"add\"", &format!("\"{list}\""), 1);
        for result in [
            extract::ApiJson::<forms::ChangeIn<forms::OfSharing>>::parse(body.as_bytes())
                .map(|_| ()),
            extract::ApiJson::<forms::ChangeIn<forms::OfContributors>>::parse(body.as_bytes())
                .map(|_| ()),
        ] {
            match result {
                Err(ApiError::Malformed {
                    problem: BodyProblem::TooMany { path, most },
                    ..
                }) => assert_eq!((path.as_str(), most), (list, 100)),
                other => panic!("{list}: {:?}", other.err().map(|e| e.reason())),
            }
        }
    }
    // 100 is taken (the entries' own problems are for the change).
    let hundred = format!(r#"{{"add":[{}]}}"#, vec![r#"{"user":"u"}"#; 100].join(","));
    assert!(
        extract::ApiJson::<forms::ChangeIn<forms::OfSharing>>::parse(hundred.as_bytes()).is_ok()
    );
}

#[test]
fn a_null_is_refused_where_it_always_was_a_member_that_is_there_is_never_null() {
    use super::error::ApiError;
    let registration = |tail: &str| {
        extract::ApiJson::<forms::RegisterIn>::parse(
            format!(r#"{{"name":"d","kind":"postgres","description":"d","owner":"o","contact":"c"{tail}}}"#)
                .as_bytes(),
        )
        .map(|_| ())
    };
    for tail in [
        r#","connection":null"#,
        r#","location":null"#,
        r#","description":null"#,
    ] {
        assert!(
            matches!(registration(tail), Err(ApiError::Malformed { .. })),
            "{tail}"
        );
    }
    // Absent is another thing: the kind says what is missing, later.
    assert!(registration("").is_ok());
}

#[tokio::test]
async fn a_body_past_its_bound_is_413_first_and_the_bound_is_16_mib_or_64_kib_by_the_path() {
    // 64 KiB on these paths, whoever sends.
    let past_small = vec![b' '; 64 * 1024 + 1];
    for (method, path) in [
        (Method::POST, "/v1/resources"),
        (Method::PATCH, "/v1/resources/orders"),
        (Method::POST, "/v1/resources/orders/grants"),
        (Method::PUT, "/v1/resources/orders/connection"),
        (Method::PUT, "/v1/resources/orders/location"),
        (Method::GET, "/v1/admin/resources"),
        (Method::GET, "/v1/applications/a/git/1/info/refs"),
        (Method::GET, "/v1/applications/a/pushes"),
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
        // The sentence lists the paths by hand (a text a person reads, with
        // `<name>` for a capture): every pattern of the table is in it.
        for pattern in crate::api_path::ApiPattern::ALL {
            let written = pattern.word().replace('{', "<").replace('}', ">");
            assert!(
                said.text.contains(&written),
                "{path}: it lists {written}: {}",
                said.text
            );
        }
        assert!(
            said.headers.get(header::ALLOW).is_none(),
            "{path}: a 404 has no `allow`"
        );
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
    let problem = |body: String| match extract::ApiJson::<T>::parse(body.as_bytes()) {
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
    strict::<forms::ChangeIn<forms::OfContributors>>(r#""add":[]"#);
    strict::<forms::ChangeIn<forms::OfSharing>>(r#""remove":[]"#);
    strict::<forms::GoBackIn>(r#""from":3"#);
    strict::<forms::RegisterIn>(r#""name":"d""#);
    strict::<forms::PatchIn>(r#""owner":"o""#);
    strict::<forms::LoginsIn>(r#""host":"h""#);
    strict::<forms::LocationIn>(r#""backend":"directory""#);
    strict::<forms::GrantIn>(r#""group":"g""#);
    strict::<forms::RetentionIn>(r#""days":30"#);
    assert!(extract::ApiJson::<extract::NoMembers>::parse(br#"{"a":1}"#).is_err());
    assert!(extract::ApiJson::<extract::NoMembers>::parse(b"{}").is_ok());
    assert!(extract::ApiJson::<extract::NoMembers>::parse(b"[]").is_err());
}
