//! The real `routes()` of the sign-in address, and the route of an
//! Application's `/_vm/session`, with a host that knows whether OIDC is
//! connected and nothing else: what is answered before a handler reaches
//! the provider or the database (a step here says what its route handed it).
//! What needs them is pinned by the black-box files
//! (`oidc_sign_in`, `oidc_sign_out`, `oidc_origin`, `oidc_cookies`,
//! `oidc_under_way`, `tool_sign_in`, `tool_browser_sign_in`).

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use tower::ServiceExt;

use super::routes::{SignInHost, routes, session_routes};
use super::tool::ToolParams;
use super::{CallbackParams, SessionParams, SignInParams};
use crate::origin::{Public, Reached};
use crate::page_input::{FormError, PageForm};
use crate::registry::ApplicationName;
use axum::http::request::Parts;

struct Fake {
    connected: bool,
}

impl SignInHost for Fake {
    fn is_connected(&self) -> bool {
        self.connected
    }

    fn auth_origin(&self, port: Option<u16>) -> String {
        Public::local().origin("auth.example.test", port)
    }

    fn app_origin(&self, application: &ApplicationName, port: Option<u16>) -> String {
        Public::local().origin(&format!("{application}.example.test"), port)
    }

    fn domain(&self) -> &str {
        "example.test"
    }

    async fn sign_in(&self, _: &Parts, _: Option<u16>, params: SignInParams) -> Option<Answer> {
        Some(said_by("sign_in", &format!("{params:?}")))
    }

    async fn callback(&self, _: &Parts, _: Option<u16>, params: CallbackParams) -> Option<Answer> {
        Some(said_by("callback", &format!("{params:?}")))
    }

    async fn callback_result(&self, _: &Parts, view: &str) -> Answer {
        said_by("callback_result", view)
    }

    async fn tool_begin(
        &self,
        _: &Parts,
        _: Option<u16>,
        query: Result<ToolParams, FormError>,
    ) -> Option<Answer> {
        Some(said_by("tool_begin", &format!("{query:?}")))
    }

    async fn tool_answer(&self, _: &Parts, form: PageForm) -> Answer {
        said_by("tool_answer", &format!("{:?}", form.read::<Probe>().await))
    }

    async fn me(&self, _: &Parts) -> Answer {
        said_by("me", "")
    }

    async fn sign_out(&self, _: &Parts) -> Answer {
        said_by("sign_out", "")
    }

    async fn session(
        &self,
        _: &Parts,
        application: &ApplicationName,
        _: Option<u16>,
        params: SessionParams,
    ) -> Answer {
        said_by("session", &format!("{application} {params:?}"))
    }
}

type Answer = hyper::Response<http_body_util::Full<bytes::Bytes>>;

#[derive(Debug, serde::Deserialize)]
#[expect(dead_code, reason = "read through Debug, in what a step says")]
struct Probe {
    a: Option<String>,
}

/// What a step says in these tests: which step it is, and what its route
/// handed it.
fn said_by(step: &str, what: &str) -> Answer {
    hyper::Response::new(http_body_util::Full::new(bytes::Bytes::from(format!(
        "{step} {what}"
    ))))
}

struct Said {
    status: StatusCode,
    headers: HeaderMap,
    text: String,
}

async fn send(
    router: axum::Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    name: &str,
) -> Said {
    send_body(router, method, uri, headers, name, Vec::new()).await
}

async fn send_body(
    router: axum::Router,
    method: Method,
    uri: &str,
    headers: &[(&str, &str)],
    name: &str,
    body: Vec<u8>,
) -> Said {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .extension(Reached {
            host: format!("{name}.example.test"),
            name: Some(name.to_owned()),
            port: None,
        });
    for (header, value) in headers {
        request = request.header(*header, *value);
    }
    let request = request.body(Body::from(body)).expect("a request");
    let response = router.oneshot(request).await.expect("infallible");
    let (parts, body) = response.into_parts();
    let bytes = body.collect().await.expect("a body").to_bytes();
    Said {
        status: parts.status,
        headers: parts.headers,
        text: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

fn auth(connected: bool) -> axum::Router {
    routes(Arc::new(Fake { connected }))
}

const PATHS: [(&str, &[Method]); 6] = [
    ("/sign-in", &[Method::GET, Method::HEAD]),
    ("/callback", &[Method::GET, Method::HEAD]),
    ("/sign-in/result", &[Method::GET, Method::HEAD]),
    ("/tool", &[Method::GET, Method::HEAD, Method::POST]),
    ("/me", &[Method::GET, Method::HEAD]),
    ("/sign-out", &[Method::GET, Method::HEAD, Method::POST]),
];

const METHODS: [Method; 8] = [
    Method::GET,
    Method::HEAD,
    Method::POST,
    Method::PUT,
    Method::PATCH,
    Method::DELETE,
    Method::OPTIONS,
    Method::TRACE,
];

#[tokio::test]
async fn any_method_a_path_does_not_take_is_the_405_page_with_no_allow() {
    for (path, takes) in PATHS {
        for method in METHODS {
            if takes.contains(&method) {
                continue;
            }
            let said = send(auth(true), method.clone(), path, &[], "auth").await;
            assert_eq!(
                said.status,
                StatusCode::METHOD_NOT_ALLOWED,
                "{method} {path}"
            );
            assert!(said.headers.get(header::ALLOW).is_none(), "{method} {path}");
            assert!(said.text.contains("Method not allowed"), "{method} {path}");
        }
    }
}

#[tokio::test]
async fn any_other_path_is_the_404_page_whatever_the_method() {
    for path in [
        "/",
        "/nowhere",
        "/sign-in/",
        "/sign%2Din",
        "/me/x",
        "/_vm/session",
    ] {
        for method in METHODS {
            let said = send(auth(true), method.clone(), path, &[], "auth").await;
            assert_eq!(said.status, StatusCode::NOT_FOUND, "{method} {path}");
            // A `HEAD` answer has no body.
            if method != Method::HEAD {
                assert!(said.text.contains("No such page"), "{method} {path}");
            }
        }
    }
}

#[tokio::test]
async fn another_origin_is_refused_in_plain_text_before_connected_or_the_path_or_method() {
    for connected in [true, false] {
        for (path, method) in [
            ("/sign-out", Method::POST),
            ("/tool", Method::POST),
            ("/sign-in/result", Method::GET),
            ("/nowhere", Method::POST),
            ("/me", Method::PUT),
        ] {
            let said = send(
                auth(connected),
                method.clone(),
                path,
                &[("origin", "http://evil.test")],
                "auth",
            )
            .await;
            assert_eq!(said.status, StatusCode::FORBIDDEN, "{method} {path}");
            assert_eq!(
                said.text, "Refused: this request comes from another origin.\n",
                "{method} {path}"
            );
            assert_eq!(
                said.headers[header::CONTENT_TYPE],
                "text/plain; charset=utf-8"
            );
        }
    }
}

#[tokio::test]
async fn with_no_connection_every_path_and_method_is_the_404_page() {
    for path in [
        "/sign-in",
        "/callback",
        "/sign-in/result",
        "/tool",
        "/me",
        "/sign-out",
        "/nowhere",
    ] {
        for method in METHODS {
            let said = send(auth(false), method.clone(), path, &[], "auth").await;
            assert_eq!(said.status, StatusCode::NOT_FOUND, "{method} {path}");
        }
    }
}

#[tokio::test]
async fn an_applications_session_step_takes_only_a_get_and_says_so_with_the_way_on() {
    let router = || session_routes(Arc::new(Fake { connected: true }));
    for method in [
        Method::POST,
        Method::PUT,
        Method::PATCH,
        Method::DELETE,
        Method::OPTIONS,
        Method::TRACE,
    ] {
        let said = send(router(), method.clone(), "/_vm/session", &[], "notes").await;
        assert_eq!(said.status, StatusCode::BAD_REQUEST, "{method}");
        assert!(
            said.text.contains("This address takes only a GET."),
            "{method}"
        );
        // The way on is the Application's own address.
        assert!(said.text.contains("http://notes.example.test/"), "{method}");
        assert!(said.headers.get(header::ALLOW).is_none(), "{method}");
    }
}

#[tokio::test]
async fn malformed_callbacks_redirect_to_a_generic_result() {
    for uri in ["/callback?code=a&code=b", "/callback?state=%zz"] {
        for method in [Method::GET, Method::HEAD] {
            let said = send(auth(true), method, uri, &[], "auth").await;
            assert_eq!(said.status, StatusCode::FOUND, "{uri}");
            assert!(said.text.is_empty());
            assert!(matches!(
                said.headers[header::LOCATION].to_str(),
                Ok("/sign-in/result" | "http://auth.example.test/sign-in/result")
            ));
            assert_eq!(said.headers[header::REFERRER_POLICY], "no-referrer");
            assert_eq!(said.headers[header::CACHE_CONTROL], "no-store");
            assert!(said.headers.get(header::ALLOW).is_none());
        }
    }
}

#[tokio::test]
async fn the_result_route_passes_the_view_to_the_host() {
    let uri = "/sign-in/result?view=example";
    let get = send(auth(true), Method::GET, uri, &[], "auth").await;
    assert_eq!(get.status, StatusCode::OK);
    assert_eq!(get.text, "callback_result example");
    let head = send(auth(true), Method::HEAD, uri, &[], "auth").await;
    assert_eq!(head.status, StatusCode::OK);
    assert!(head.text.is_empty());
}

#[tokio::test]
async fn a_query_given_twice_or_with_a_broken_escape_is_the_400_page_of_a_failed_sign_in() {
    for (uri, name) in [
        ("/sign-in?state=a&state=b", "auth"),
        ("/sign-in?application=notes&x=%zz", "auth"),
        ("/_vm/session?code=a&code=b", "notes"),
        ("/_vm/session?next=%", "notes"),
    ] {
        let router = if name == "auth" {
            auth(true)
        } else {
            session_routes(Arc::new(Fake { connected: true }))
        };
        let said = send(router, Method::GET, uri, &[], name).await;
        assert_eq!(said.status, StatusCode::BAD_REQUEST, "{uri}");
        assert!(
            said.text
                .contains("a parameter is given twice, or has a % that is not an escape"),
            "{uri}: {}",
            said.text
        );
        assert!(said.headers.get(header::ALLOW).is_none(), "{uri}");
    }
    // An Application's own address is the way on, for a session step.
    let router = session_routes(Arc::new(Fake { connected: true }));
    let said = send(
        router,
        Method::GET,
        "/_vm/session?code=a&code=b",
        &[],
        "notes",
    )
    .await;
    assert!(said.text.contains("http://notes.example.test/"));
}

#[tokio::test]
async fn a_query_that_is_read_reaches_its_step_with_over_long_values_marked() {
    let said = send(
        auth(true),
        Method::GET,
        "/sign-in?application=notes&state=s&other=1",
        &[],
        "auth",
    )
    .await;
    assert_eq!(said.status, StatusCode::OK);
    assert!(
        said.text.contains("Short(\"notes\")") && said.text.contains("next: None"),
        "{}",
        said.text
    );
    let long = "a".repeat(4097);
    let said = send(
        auth(true),
        Method::GET,
        &format!("/callback?iss={long}&code=c"),
        &[],
        "auth",
    )
    .await;
    assert!(said.text.contains("iss: Some(TooLong)"), "{}", said.text);
    // The tool's page says its own words for a query it cannot read: the route
    // hands the refusal on.
    let said = send(auth(true), Method::GET, "/tool?port=1&port=2", &[], "auth").await;
    assert!(
        said.text.starts_with("tool_begin Err(Twice"),
        "{}",
        said.text
    );
    let said = send(auth(true), Method::GET, "/tool?port=%zz", &[], "auth").await;
    assert!(
        said.text.starts_with("tool_begin Err(BrokenEscape"),
        "{}",
        said.text
    );
}

#[tokio::test]
async fn the_tool_form_is_read_as_a_form_within_4_kib() {
    let form = ("content-type", "application/x-www-form-urlencoded");
    let post = |headers: Vec<(&'static str, &'static str)>, body: Vec<u8>| async move {
        send_body(auth(true), Method::POST, "/tool", &headers, "auth", body)
            .await
            .text
    };
    assert!(
        post(vec![], b"a=1".to_vec())
            .await
            .contains("Err(NotAForm)")
    );
    assert!(post(vec![form], b"a=1".to_vec()).await.contains("Ok(Probe"));
    assert!(
        post(vec![form], b"a=1&a=2".to_vec())
            .await
            .contains("Twice")
    );
    assert!(
        post(vec![form], vec![b'a'; 4097])
            .await
            .contains("TooLarge")
    );
    assert!(
        !post(vec![form], vec![b'a'; 4096])
            .await
            .contains("TooLarge")
    );
}

#[tokio::test]
async fn a_cross_origin_post_is_refused_by_each_post_route() {
    for path in ["/tool", "/sign-out", "/sign-in", "/callback", "/me"] {
        let said = send(
            auth(true),
            Method::POST,
            path,
            &[("origin", "http://evil.test")],
            "auth",
        )
        .await;
        assert_eq!(said.status, StatusCode::FORBIDDEN, "{path}");
    }
    for method in [Method::GET, Method::HEAD] {
        let said = send(
            auth(true),
            method.clone(),
            "/me",
            &[("sec-fetch-site", "cross-site")],
            "auth",
        )
        .await;
        assert_eq!(said.status, StatusCode::FORBIDDEN, "{method}");
    }
}
