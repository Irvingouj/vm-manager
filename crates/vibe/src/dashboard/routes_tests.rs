//! The real `routes()` of the Dashboard with a host that knows who is signed
//! in and nothing else: what is answered before a handler reaches the
//! platform's parts (`ingress()` is never reached here, so a test that
//! reaches it fails). What needs the database is pinned by the black-box
//! files (`dashboard_pages`, `dashboard_sharing`, `dashboard_admin_*`,
//! `browser_sharing`, `browser_admin`).

use std::sync::Arc;

use axum::body::Body;
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use http_body_util::BodyExt;
use tower::ServiceExt;

use super::routes::{PageHost, Standing, routes};
use crate::ingress::Ingress;
use crate::origin::{Public, Reached};
use crate::sign_in::{SignIn, SignedIn, StandInSignIn, not_signed_in_refusal};
use crate::user::User;

type Answer = hyper::Response<http_body_util::Full<bytes::Bytes>>;

struct Fake;

impl PageHost for Fake {
    fn ingress(&self) -> &Ingress {
        unreachable!("a test that reaches the platform's parts needs the database")
    }

    fn sign_in(&self) -> &dyn SignIn {
        &StandInSignIn
    }

    async fn signed_in(
        &self,
        _: &Parts,
        stated: SignedIn,
        _: Option<u16>,
    ) -> Result<User, Box<Answer>> {
        match stated {
            SignedIn::User(user) => Ok(user),
            SignedIn::NotSignedIn | SignedIn::Malformed(_) => {
                Err(Box::new(not_signed_in_refusal()))
            }
        }
    }

    fn own_origin(&self, host: &str, port: Option<u16>) -> String {
        Public::local().origin(host, port)
    }

    async fn standing(&self, user: User, _: Option<u16>) -> Standing {
        let admin = user.id == "root";
        Standing {
            user,
            name: None,
            sign_out: None,
            admin,
        }
    }
}

struct Said {
    status: StatusCode,
    headers: HeaderMap,
    text: String,
}

async fn send(method: Method, uri: &str, headers: &[(&str, &str)], body: Vec<u8>) -> Said {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .extension(Reached {
            host: "dashboard.example.test".to_owned(),
            name: Some("dashboard".to_owned()),
            port: None,
        });
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let request = request.body(Body::from(body)).expect("a request");
    let response = routes(Arc::new(Fake))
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

/// Each path of the Dashboard, with the methods it takes as `Allow` lists
/// them.
const PATHS: [(&str, &str); 14] = [
    ("/", "GET, HEAD"),
    ("/applications/notes", "GET, HEAD"),
    ("/applications/notes/sharing", "POST"),
    ("/admin", "GET, HEAD"),
    ("/admin/applications", "GET, HEAD"),
    ("/admin/operation-log", "GET, HEAD"),
    ("/admin/resources", "GET, HEAD"),
    ("/admin/resources/devops", "GET, HEAD"),
    ("/admin/outbound", "GET, HEAD"),
    ("/admin/installation", "GET, HEAD"),
    ("/admin/applications/notes/disable", "GET, HEAD, POST"),
    ("/admin/applications/notes/enable", "POST"),
    ("/admin/resources/devops/grants", "POST"),
    ("/admin/resources/devops/revoke", "GET, HEAD, POST"),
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

fn takes(allow: &str, method: &Method) -> bool {
    allow.split(", ").any(|m| m == method.as_str())
}

#[tokio::test]
async fn any_method_a_path_does_not_take_is_the_405_page_with_exactly_its_allow() {
    for (path, allow) in PATHS {
        for method in METHODS {
            if takes(allow, &method) {
                continue;
            }
            let said = send(method.clone(), path, &[ROOT], Vec::new()).await;
            assert_eq!(
                said.status,
                StatusCode::METHOD_NOT_ALLOWED,
                "{method} {path}"
            );
            assert_eq!(said.headers[header::ALLOW], allow, "{method} {path}");
            assert_eq!(
                said.headers[header::CONTENT_TYPE],
                "text/html; charset=utf-8",
                "{method} {path}"
            );
            // A `HEAD` answer has no body.
            if method != Method::HEAD {
                assert!(said.text.contains("Method not allowed"), "{method} {path}");
                assert!(
                    said.text.contains(r#"data-vm-user="root""#),
                    "{method} {path}"
                );
            }
        }
    }
}

#[tokio::test]
async fn any_other_path_is_the_404_page_whatever_the_method() {
    for path in [
        "/nowhere",
        "/applications",
        "/applications/",
        "/applications//sharing",
        "/applications/notes/other",
        "/applications/notes/sharing/",
        "/admin/",
        "/admin/zzz",
        "/admin/resources/",
        "/admin/applications/notes",
        "/admin/applications/notes/disable/x",
        "/%61pplications/notes",
    ] {
        for method in METHODS {
            let said = send(method.clone(), path, &[ROOT], Vec::new()).await;
            assert_eq!(said.status, StatusCode::NOT_FOUND, "{method} {path}");
            assert!(said.headers.get(header::ALLOW).is_none(), "{method} {path}");
        }
    }
}

#[tokio::test]
async fn nobody_signed_in_is_told_first_whatever_the_path_the_method_or_the_origin() {
    for path in ["/", "/nowhere", "/admin/zzz", "/applications/notes/sharing"] {
        for method in METHODS {
            let said = send(
                method.clone(),
                path,
                &[("origin", "http://evil.test")],
                Vec::new(),
            )
            .await;
            assert_eq!(said.status, StatusCode::UNAUTHORIZED, "{method} {path}");
            if method != Method::HEAD {
                assert_eq!(said.text, "Not signed in.\n", "{method} {path}");
            }
        }
    }
}

#[tokio::test]
async fn a_request_from_another_origin_is_refused_in_plain_text_before_the_page_decides() {
    let own = "http://dashboard.example.test";
    for (path, method) in [
        ("/applications/notes/sharing", Method::POST),
        ("/nowhere", Method::POST),
        ("/", Method::PUT),
        // Before the administrators' check too.
        ("/admin/applications/notes/disable", Method::POST),
        ("/admin/zzz", Method::POST),
    ] {
        let said = send(
            method.clone(),
            path,
            &[ADA, ("origin", "http://evil.test")],
            vec![],
        )
        .await;
        assert_eq!(said.status, StatusCode::FORBIDDEN, "{method} {path}");
        assert!(
            said.text
                .starts_with("Refused: this request comes from another origin"),
            "{method} {path}: {}",
            said.text
        );
        assert_eq!(
            said.headers[header::CONTENT_TYPE],
            "text/plain; charset=utf-8"
        );
    }
    // Its own origin is taken: the page decides (`405` here).
    let said = send(
        Method::PUT,
        "/applications/notes/sharing",
        &[ADA, ("origin", own)],
        vec![],
    )
    .await;
    assert_eq!(said.status, StatusCode::METHOD_NOT_ALLOWED);
}

#[tokio::test]
async fn under_admin_anyone_but_an_administrator_is_refused_the_same_page_before_anything_else() {
    let big = vec![b'a'; 1024 * 1024];
    let mut pages = Vec::new();
    for (method, path, body) in [
        (Method::GET, "/admin", vec![]),
        (Method::GET, "/admin/applications", vec![]),
        (Method::GET, "/admin/applications?after=%zz&after=b", vec![]),
        (
            Method::POST,
            "/admin/applications/notes/enable",
            big.clone(),
        ),
        (Method::POST, "/admin/resources/devops/grants", big),
        (Method::PUT, "/admin/zzz", vec![]),
        (Method::DELETE, "/admin/", vec![]),
        (Method::OPTIONS, "/admin/resources/devops/revoke", vec![]),
        (Method::POST, "/admin/resources//grants", vec![]),
        (Method::HEAD, "/admin/outbound", vec![]),
    ] {
        let said = send(method.clone(), path, &[ADA], body).await;
        assert_eq!(said.status, StatusCode::FORBIDDEN, "{method} {path}");
        assert!(
            said.text
                .contains(r#"data-vm-error="not-an-administrator""#)
                || method == Method::HEAD,
            "{method} {path}"
        );
        assert!(said.headers.get(header::ALLOW).is_none(), "{method} {path}");
        if method != Method::HEAD {
            pages.push(said.text);
        }
    }
    // The same bytes for every path, method and body.
    assert!(pages.windows(2).all(|pair| pair[0] == pair[1]));
    // A path outside `/admin` is not the administrators' page.
    let said = send(Method::PUT, "/applications/notes/sharing", &[ADA], vec![]).await;
    assert_eq!(said.status, StatusCode::METHOD_NOT_ALLOWED);
    let said = send(Method::GET, "/adminx", &[ADA], vec![]).await;
    assert_eq!(said.status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn an_administrator_is_sent_on_from_admin_to_the_applications_for_get_and_head() {
    for method in [Method::GET, Method::HEAD] {
        let said = send(method.clone(), "/admin", &[ROOT], vec![]).await;
        assert_eq!(said.status, StatusCode::SEE_OTHER, "{method}");
        assert_eq!(said.headers[header::LOCATION], "/admin/applications");
    }
}
