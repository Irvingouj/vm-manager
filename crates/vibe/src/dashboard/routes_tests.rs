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

use super::admin::{
    AfterParams, InstallationParams, LogParams, ResourceParams, RevokeParams, WhoParams,
};
use super::groups::{GroupParams, MemberParams};
use super::pages::Viewer;
use super::routes::{PageHost, Standing, routes};
use super::{ListParams, NoticeParams};
use crate::origin::{Public, Reached};
use crate::page_input::{FormError, PageForm};
use crate::registry::Switch;
use crate::sign_in::{SignIn, SignedIn, StandInSignIn, not_signed_in_refusal};
use crate::user::User;

type Answer = hyper::Response<http_body_util::Full<bytes::Bytes>>;

pub(crate) struct Fake;

impl PageHost for Fake {
    fn sign_in(&self) -> &dyn SignIn {
        &StandInSignIn
    }

    async fn signed_in(
        &self,
        parts: &Parts,
        stated: SignedIn,
        _: Option<u16>,
    ) -> Result<User, Box<Answer>> {
        // What the program's own sign-in would answer is told by a header here
        // (the split between a page and a `401` is `asks_for_a_page`'s, and
        // pinned in crate::oidc).
        match parts
            .headers
            .get("x-fake-sign-in")
            .and_then(|v| v.to_str().ok())
        {
            Some("unavailable") => return Err(Box::new(crate::ingress::unavailable())),
            Some("redirect") => {
                return Err(Box::new(crate::oidc::pages::redirect(
                    "https://auth.example.test/sign-in",
                    Vec::new(),
                )));
            }
            _ => {}
        }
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
        let admin = if user.id == "root" {
            crate::administrators::Admission::Approved(crate::administrators::Approval::scripted(
                &user,
            ))
        } else {
            crate::administrators::Admission::NotAnAdministrator
        };
        Standing {
            user,
            name: None,
            sign_out: None,
            admin,
        }
    }

    async fn list(
        &self,
        _: &Viewer<'_>,
        query: Result<ListParams, FormError>,
        _: Option<u16>,
    ) -> Answer {
        said_by("list", &format!("{query:?}"))
    }

    async fn application(
        &self,
        _: &Viewer<'_>,
        name: &str,
        query: Result<NoticeParams, FormError>,
        _: Option<u16>,
    ) -> Answer {
        said_by("application", &format!("{name} {query:?}"))
    }

    async fn sharing(&self, _: &Viewer<'_>, name: &str, form: PageForm) -> Answer {
        said_by(
            "sharing",
            &format!("{name} {:?}", form.read::<Probe>().await),
        )
    }

    async fn every_application(
        &self,
        _: &Viewer<'_>,
        query: Result<AfterParams, FormError>,
    ) -> Answer {
        said_by("every_application", &format!("{query:?}"))
    }

    async fn operation_log(
        &self,
        _: &Viewer<'_>,
        query: Result<LogParams, FormError>,
        raw: &str,
    ) -> Answer {
        said_by("operation_log", &format!("{query:?} {raw}"))
    }

    async fn resources(&self, _: &Viewer<'_>, query: Result<AfterParams, FormError>) -> Answer {
        said_by("resources", &format!("{query:?}"))
    }

    async fn resource(
        &self,
        _: &Viewer<'_>,
        name: &str,
        query: Result<ResourceParams, FormError>,
    ) -> Answer {
        said_by("resource", &format!("{name} {query:?}"))
    }

    async fn outbound(&self, _: &Viewer<'_>) -> Answer {
        said_by("outbound", "")
    }

    async fn add_administrator(&self, _: &Viewer<'_>, form: PageForm) -> Answer {
        said_by(
            "add_administrator",
            &format!("{:?}", form.fields::<Probe>().await),
        )
    }

    async fn confirm_remove_administrator(
        &self,
        _: &Viewer<'_>,
        query: Result<WhoParams, FormError>,
    ) -> Answer {
        said_by("confirm_remove_administrator", &format!("{query:?}"))
    }

    async fn remove_administrator(&self, _: &Viewer<'_>, form: PageForm) -> Answer {
        said_by(
            "remove_administrator",
            &format!("{:?}", form.fields::<Probe>().await),
        )
    }

    async fn installation(
        &self,
        _: &Viewer<'_>,
        _: Result<InstallationParams, FormError>,
    ) -> Answer {
        said_by("installation", "")
    }

    async fn confirm_disable(&self, _: &Viewer<'_>, name: &str) -> Answer {
        said_by("confirm_disable", name)
    }

    async fn switch(&self, _: &Viewer<'_>, name: &str, switch: Switch, form: PageForm) -> Answer {
        let disable = switch == Switch::Disable;
        said_by(
            "switch",
            &format!("{name} {disable} {:?}", form.bytes().await.map(|b| b.len())),
        )
    }

    async fn set_grant(&self, _: &Viewer<'_>, name: &str, form: PageForm) -> Answer {
        said_by(
            "set_grant",
            &format!("{name} {:?}", form.fields::<Probe>().await),
        )
    }

    async fn everyone_write(&self, _: &Viewer<'_>, name: &str) -> Answer {
        said_by("everyone_write", name)
    }

    async fn confirm_revoke(
        &self,
        _: &Viewer<'_>,
        name: &str,
        query: Result<RevokeParams, FormError>,
    ) -> Answer {
        said_by("confirm_revoke", &format!("{name} {query:?}"))
    }

    async fn revoke(&self, _: &Viewer<'_>, name: &str, form: PageForm) -> Answer {
        said_by(
            "revoke",
            &format!("{name} {:?}", form.fields::<Probe>().await),
        )
    }

    async fn groups(&self, _: &Viewer<'_>, query: Result<GroupParams, FormError>) -> Answer {
        said_by("groups", &format!("{query:?}"))
    }

    async fn make_group(&self, _: &Viewer<'_>, form: PageForm) -> Answer {
        said_by("make_group", &format!("{:?}", form.fields::<Probe>().await))
    }

    async fn group(
        &self,
        _: &Viewer<'_>,
        name: &str,
        query: Result<GroupParams, FormError>,
    ) -> Answer {
        said_by("group", &format!("{name} {query:?}"))
    }

    async fn describe_group(&self, _: &Viewer<'_>, name: &str, form: PageForm) -> Answer {
        said_by(
            "describe_group",
            &format!("{name} {:?}", form.fields::<Probe>().await),
        )
    }

    async fn add_member(&self, _: &Viewer<'_>, name: &str, form: PageForm) -> Answer {
        said_by(
            "add_member",
            &format!("{name} {:?}", form.fields::<Probe>().await),
        )
    }

    async fn confirm_remove_member(
        &self,
        _: &Viewer<'_>,
        name: &str,
        query: Result<MemberParams, FormError>,
    ) -> Answer {
        said_by("confirm_remove_member", &format!("{name} {query:?}"))
    }

    async fn remove_member(&self, _: &Viewer<'_>, name: &str, form: PageForm) -> Answer {
        said_by(
            "remove_member",
            &format!("{name} {:?}", form.fields::<Probe>().await),
        )
    }

    async fn confirm_remove_group(&self, _: &Viewer<'_>, name: &str) -> Answer {
        said_by("confirm_remove_group", name)
    }

    async fn remove_group(&self, _: &Viewer<'_>, name: &str, form: PageForm) -> Answer {
        said_by(
            "remove_group",
            &format!("{name} {:?}", form.fields::<Probe>().await),
        )
    }
}

/// What a form's reader is asked for in these tests.
#[derive(Debug, serde::Deserialize)]
#[expect(dead_code, reason = "read through Debug, in what a page says")]
struct Probe {
    a: Option<String>,
}

/// What a page says in these tests: which page it is, and what its route
/// handed it.
fn said_by(page: &str, what: &str) -> Answer {
    hyper::Response::new(http_body_util::Full::new(bytes::Bytes::from(format!(
        "{page} {what}"
    ))))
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

/// The twin of a route with an empty name (`/applications/`) reaches the
/// route's own handler, which says the `404` page: it must be the page the
/// fallback says for a path that matches nothing, byte for byte.
#[tokio::test]
async fn the_twin_of_a_route_with_an_empty_name_answers_as_the_fallback_does() {
    for (path, user) in [
        ("/applications/", Some(ADA)),
        ("/applications/", Some(ROOT)),
        ("/admin/resources/", Some(ROOT)),
        ("/applications/", None),
        ("/admin/resources/", None),
    ] {
        for method in [Method::GET, Method::HEAD] {
            let headers: Vec<(&str, &str)> = user.into_iter().collect();
            let twin = send(method.clone(), path, &headers, Vec::new()).await;
            let nowhere = send(method.clone(), "/nowhere", &headers, Vec::new()).await;
            let said = format!("{method} {path} {user:?}");
            assert_eq!(twin.status, nowhere.status, "{said}");
            assert_eq!(twin.headers, nowhere.headers, "{said}");
            assert_eq!(twin.text, nowhere.text, "{said}");
            if user.is_some() {
                assert_eq!(twin.status, StatusCode::NOT_FOUND, "{said}");
            }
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

/// What the page of a route is handed, for a request that reaches it
/// as the administrator `root`.
async fn handed(method: Method, uri: &str, headers: &[(&str, &str)], body: Vec<u8>) -> String {
    let mut all = vec![ROOT];
    all.extend_from_slice(headers);
    let said = send(method, uri, &all, body).await;
    assert_eq!(said.status, StatusCode::OK, "{uri}: {}", said.text);
    said.text
}

#[tokio::test]
async fn each_route_hands_its_page_what_it_read_and_a_wrong_query_as_an_error_it_names() {
    let get = Method::GET;
    // A parameter given twice, and a broken escape, on each page that reads a
    // query: the page is handed the refusal, naming the field, not a value.
    for (uri, page, twice) in [
        ("/?page=1&page=2", "list", "Twice(\"page\")"),
        (
            "/applications/notes?changed=a&changed=b",
            "application notes",
            "Twice(\"changed\")",
        ),
        (
            "/admin/applications?after=a&after=b",
            "every_application",
            "Twice(\"after\")",
        ),
        (
            "/admin/operation-log?user=a&user=b",
            "operation_log",
            "Twice(\"user\")",
        ),
        (
            "/admin/resources?after=a&after=b",
            "resources",
            "Twice(\"after\")",
        ),
        (
            "/admin/resources/devops?changed=a&changed=b",
            "resource devops",
            "Twice(\"changed\")",
        ),
        (
            "/admin/resources/devops/revoke?group=a&group=b",
            "confirm_revoke devops",
            "Twice(\"group\")",
        ),
    ] {
        let text = handed(get.clone(), uri, &[], vec![]).await;
        assert!(
            text.starts_with(page) && text.contains(twice),
            "{uri}: {text}"
        );
        let broken = uri
            .split_once('?')
            .map(|(path, _)| format!("{path}?x=%zz"))
            .unwrap_or_default();
        let text = handed(get.clone(), &broken, &[], vec![]).await;
        assert!(
            text.starts_with(page) && text.contains("Err(BrokenEscape)"),
            "{broken}: {text}"
        );
        // A query that is fine, and an unknown field, are read.
        let fine = uri
            .split_once('?')
            .map(|(path, _)| format!("{path}?other=1"))
            .unwrap_or_default();
        let text = handed(get.clone(), &fine, &[], vec![]).await;
        assert!(text.contains("Ok("), "{fine}: {text}");
    }
    // The query as it was written goes to the Operation log's page whole.
    let text = handed(
        get,
        "/admin/operation-log?user=a&user=b&host=h",
        &[],
        vec![],
    )
    .await;
    assert!(text.ends_with("user=a&user=b&host=h"), "{text}");
}

#[tokio::test]
async fn a_name_is_the_segment_as_sent_and_never_decoded() {
    let text = handed(Method::GET, "/applications/n%61tes", &[], vec![]).await;
    assert!(text.starts_with("application n%61tes"), "{text}");
}

#[tokio::test]
async fn a_form_is_read_when_its_page_asks_bounded_and_as_a_form() {
    let form = ("content-type", "application/x-www-form-urlencoded");
    let big = vec![b'a'; 4097];
    // The sharing form is a form: a body that says nothing of it is not one.
    let text = handed(
        Method::POST,
        "/applications/notes/sharing",
        &[],
        b"a=1".to_vec(),
    )
    .await;
    assert!(text.contains("Err(NotAForm)"), "{text}");
    let text = handed(
        Method::POST,
        "/applications/notes/sharing",
        &[form],
        b"a=1".to_vec(),
    )
    .await;
    assert!(text.contains("Ok(Probe { a: Some(\"1\") })"), "{text}");
    let text = handed(
        Method::POST,
        "/applications/notes/sharing",
        &[form],
        b"a=1&a=2".to_vec(),
    )
    .await;
    assert!(text.contains("Twice"), "{text}");
    // Over 4 KiB is too large, whatever it is declared.
    for (uri, page) in [
        ("/applications/notes/sharing", "sharing"),
        ("/admin/applications/notes/disable", "switch"),
        ("/admin/applications/notes/enable", "switch"),
        ("/admin/resources/devops/grants", "set_grant"),
        ("/admin/resources/devops/revoke", "revoke"),
    ] {
        let text = handed(Method::POST, uri, &[form], big.clone()).await;
        assert!(text.starts_with(page), "{uri}: {text}");
        if page == "switch" {
            // The switch reads the bytes whole, to the bound.
            assert!(text.contains("Err(TooLarge)"), "{uri}: {text}");
        } else {
            assert!(text.contains("TooLarge"), "{uri}: {text}");
        }
        // 4 KiB itself is taken.
        let text = handed(Method::POST, uri, &[form], vec![b'a'; 4096]).await;
        assert!(!text.contains("TooLarge"), "{uri}: {text}");
    }
    // The administrators' forms never looked at what the request declared.
    let text = handed(
        Method::POST,
        "/admin/resources/devops/grants",
        &[],
        b"a=1".to_vec(),
    )
    .await;
    assert!(text.contains("Ok(Probe"), "{text}");
}

#[tokio::test]
async fn what_the_sign_in_answers_is_the_answer_before_the_origin_or_the_page_is_looked_at() {
    for (how, status) in [
        ("redirect", StatusCode::FOUND),
        ("unavailable", StatusCode::SERVICE_UNAVAILABLE),
    ] {
        for (method, uri) in [
            (Method::GET, "/"),
            (Method::POST, "/applications/notes/sharing"),
            (Method::PUT, "/nowhere"),
            (Method::GET, "/admin/zzz"),
        ] {
            let said = send(
                method.clone(),
                uri,
                &[ADA, ("x-fake-sign-in", how), ("origin", "http://evil.test")],
                vec![],
            )
            .await;
            assert_eq!(said.status, status, "{how} {method} {uri}");
            assert!(said.headers.get(header::ALLOW).is_none());
        }
    }
    let said = send(
        Method::GET,
        "/",
        &[ADA, ("x-fake-sign-in", "unavailable")],
        vec![],
    )
    .await;
    assert!(said.headers.contains_key(header::RETRY_AFTER));
}

#[tokio::test]
async fn which_paths_are_the_administrators_is_the_path_as_sent() {
    // Under `/admin` as written (an empty segment, dots, a trailing slash):
    // the administrators' page, whatever follows.
    for uri in [
        "/admin//x",
        "/admin/../",
        "/admin/..",
        "/admin/%2e%2e/x",
        "/admin/",
    ] {
        let said = send(Method::GET, uri, &[ADA], vec![]).await;
        assert_eq!(said.status, StatusCode::FORBIDDEN, "{uri}");
        assert!(said.text.contains("not-an-administrator"), "{uri}");
    }
    // Not under it as written (another case, an escaped letter): an
    // ordinary path, which this Dashboard has no page of.
    for uri in [
        "/Admin",
        "/%61dmin",
        "/%61dmin/applications",
        "/ADMIN/applications",
        "/adminx",
    ] {
        let said = send(Method::GET, uri, &[ADA], vec![]).await;
        assert_eq!(said.status, StatusCode::NOT_FOUND, "{uri}");
    }
}

#[tokio::test]
async fn another_origin_is_refused_by_each_post_route_and_by_get_and_head_on_their_own() {
    let evil = ("origin", "http://evil.test");
    for (uri, _) in PATHS {
        // A POST, whether the route takes it or not.
        let said = send(Method::POST, uri, &[ROOT, evil], vec![]).await;
        assert_eq!(said.status, StatusCode::FORBIDDEN, "POST {uri}");
        assert!(
            said.text
                .starts_with("Refused: this request comes from another origin")
        );
    }
    // `GET` and `HEAD` carry the origin only when the browser sends one:
    // `Sec-Fetch-Site` says it is another's, unless it is a navigation.
    for method in [Method::GET, Method::HEAD] {
        for (uri, _) in PATHS {
            let said = send(
                method.clone(),
                uri,
                &[ROOT, ("sec-fetch-site", "cross-site")],
                vec![],
            )
            .await;
            assert_eq!(said.status, StatusCode::FORBIDDEN, "{method} {uri}");
            let said = send(
                method.clone(),
                uri,
                &[
                    ROOT,
                    ("sec-fetch-site", "cross-site"),
                    ("sec-fetch-mode", "navigate"),
                    ("sec-fetch-dest", "document"),
                ],
                vec![],
            )
            .await;
            assert_ne!(said.status, StatusCode::FORBIDDEN, "{method} {uri}");
            let said = send(
                method.clone(),
                uri,
                &[ROOT, ("sec-fetch-site", "same-origin")],
                vec![],
            )
            .await;
            assert_ne!(said.status, StatusCode::FORBIDDEN, "{method} {uri}");
        }
    }
}
