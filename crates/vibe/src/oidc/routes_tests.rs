//! The real `routes()` of the sign-in address, and the route of an
//! Application's `/_vm/session`, with a host that knows whether OIDC is
//! connected and nothing else: what is answered before a handler reaches
//! the provider or the database (`oidc()` is never reached here, so a test
//! that reaches it fails). What needs them is pinned by the black-box files
//! (`oidc_sign_in`, `oidc_sign_out`, `oidc_origin`, `oidc_cookies`,
//! `oidc_under_way`, `tool_sign_in`, `tool_browser_sign_in`).

use std::sync::Arc;

use axum::body::Body;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use tower::ServiceExt;

use super::Oidc;
use super::routes::{SignInHost, routes, session_routes};
use crate::origin::{Public, Reached};

struct Fake {
    connected: bool,
}

impl SignInHost for Fake {
    fn oidc(&self) -> &Oidc {
        unreachable!("a test that reaches the provider or the database needs them")
    }

    fn is_connected(&self) -> bool {
        self.connected
    }

    fn auth_origin(&self, port: Option<u16>) -> String {
        Public::local().origin("auth.example.test", port)
    }

    fn app_origin(&self, application: &str, port: Option<u16>) -> String {
        Public::local().origin(&format!("{application}.example.test"), port)
    }

    fn domain(&self) -> &str {
        "example.test"
    }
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
    let request = request.body(Body::empty()).expect("a request");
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

const PATHS: [(&str, &[Method]); 5] = [
    ("/sign-in", &[Method::GET, Method::HEAD]),
    ("/callback", &[Method::GET, Method::HEAD]),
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
