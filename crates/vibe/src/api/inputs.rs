//! The inputs of the paths the next batches move (ADR 0030): the query and
//! the path's segments, as extractors written once. No route takes them
//! yet, so the program does not build them in until one does; the tests drive
//! them through a router (`oneshot`, no socket).
//!
//! [`ApiQuery`] reads a query as a map of text for serde. [`Named`] and
//! [`RawSegment`] read a segment of the path from the path as it was sent:
//! axum's `Path` decodes `%61` to `a` and takes a broken escape as text, and
//! a name is never written with an escape (what is not a name stays `404`),
//! while the segments that may hold one (a Group, an outbound entry) are
//! decoded by [`crate::percent`], strictly and once, so that `%2541` is `%41`
//! and never `A`.

#![cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the routes that take a query or a segment of the path move in the next batches"
    )
)]

use axum::extract::{FromRequestParts, MatchedPath};
use axum::http::request::Parts;
use serde::de::DeserializeOwned;

use super::error::ApiError;

/// The query as the JSON object serde reads it as: each parameter a member
/// whose value is the text decoded (`+` is a space, as a form writes one), or,
/// for a value with a broken escape, an object, which no type takes as text
/// (so a parameter `T` names is refused, and one it does not is ignored with
/// whatever it holds). A parameter written without `=` has the empty value.
/// A parameter given twice is a member given twice, which a derived type
/// refuses.
fn as_object(query: &str) -> Result<String, serde_json::Error> {
    let mut object = String::from("{");
    for (at, pair) in query.split('&').enumerate() {
        if at > 0 {
            object.push(',');
        }
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        object.push_str(&serde_json::to_string(key)?);
        object.push(':');
        match crate::percent::decode(value, true) {
            Some(text) => object.push_str(&serde_json::to_string(&text)?),
            None => object.push_str(BROKEN),
        }
    }
    object.push('}');
    Ok(object)
}

/// What a value with a broken escape is read as.
const BROKEN: &str = "{\"broken escape\":0}";

/// The query, read as `T`: each parameter `T` names at most once, its value
/// percent-decoded strictly (`+` is a space, as a form writes one) and
/// refused when an escape is broken. A parameter `T` does not name is
/// ignored, with whatever it holds. A value is text: a number is a type of
/// its own with a `try_from = "String"`, so that `01` and `+1` are refused
/// by the type that knows.
pub(crate) struct ApiQuery<T>(pub(crate) T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for ApiQuery<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        let refused = || {
            ApiError::BadQuery(
                "a parameter of the query is given twice, has a broken escape, or is not written as the path takes it",
            )
        };
        let object = as_object(parts.uri.query().unwrap_or("")).map_err(|_| refused())?;
        serde_json::from_str(&object)
            .map(Self)
            .map_err(|_| refused())
    }
}

/// A segment of the path as it was sent: the part of the path where the
/// route's pattern has `{capture}`, nothing decoded.
fn segment<'p>(parts: &'p Parts, capture: &str) -> Option<&'p str> {
    let pattern = parts.extensions.get::<MatchedPath>()?.as_str();
    let at = pattern.split('/').position(|written| {
        written
            .strip_prefix('{')
            .and_then(|rest| rest.strip_suffix('}'))
            == Some(capture)
    })?;
    parts.uri.path().split('/').nth(at)
}

/// A name in the path: read as sent (`%61` is not `a`), and only a name can
/// be one.
pub(crate) trait PathName: Sized {
    /// The capture's name in the route's pattern.
    const CAPTURE: &'static str;

    /// The name, when `text` can be one.
    fn read(text: &str) -> Option<Self>;

    /// The refusal when it cannot (`404`).
    fn missing() -> ApiError;
}

/// A [`PathName`] as an extractor.
pub(crate) struct Named<N>(pub(crate) N);

impl<S: Send + Sync, N: PathName> FromRequestParts<S> for Named<N> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        segment(parts, N::CAPTURE)
            .and_then(N::read)
            .map(Self)
            .ok_or_else(N::missing)
    }
}

/// An Application's name, `{name}`.
pub(crate) struct AppName(pub(crate) String);

impl PathName for AppName {
    const CAPTURE: &'static str = "name";

    fn read(text: &str) -> Option<Self> {
        crate::registry::check_name(text)
            .is_ok()
            .then(|| Self(text.to_owned()))
    }

    fn missing() -> ApiError {
        ApiError::NoApplication
    }
}

/// A Resource's name, `{name}`.
pub(crate) struct ResourceName(pub(crate) String);

impl PathName for ResourceName {
    const CAPTURE: &'static str = "name";

    fn read(text: &str) -> Option<Self> {
        crate::resources::is_resource_name(text).then(|| Self(text.to_owned()))
    }

    fn missing() -> ApiError {
        ApiError::NoResource
    }
}

/// A segment that may hold a `%` escape (a Group, an outbound entry),
/// decoded strictly, once, from the path as sent.
pub(crate) trait Escaped: Sized {
    /// The capture's name in the route's pattern.
    const CAPTURE: &'static str;

    /// What is said of a segment that cannot be one (`400`).
    const WORDS: &'static str;

    /// The value, when the decoded text can be one.
    fn read(decoded: String) -> Option<Self>;
}

/// An [`Escaped`] segment as an extractor.
pub(crate) struct RawSegment<E>(pub(crate) E);

impl<S: Send + Sync, E: Escaped> FromRequestParts<S> for RawSegment<E> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        let refused = ApiError::BadSegment(E::WORDS);
        let written = segment(parts, E::CAPTURE).ok_or(ApiError::Internal)?;
        let decoded = crate::percent::decode(written, false).ok_or(refused)?;
        E::read(decoded)
            .map(Self)
            .ok_or(ApiError::BadSegment(E::WORDS))
    }
}

/// A Group's name, `{group}`.
pub(crate) struct Group(pub(crate) String);

impl Escaped for Group {
    const CAPTURE: &'static str = "group";
    const WORDS: &'static str =
        "the Group in the path is not a Group, or is not written as a path segment";

    fn read(decoded: String) -> Option<Self> {
        crate::resources::is_group(&decoded).then_some(Self(decoded))
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use axum::routing::get;
    use http_body_util::BodyExt;
    use serde::Deserialize;
    use tower::ServiceExt;

    use super::*;

    #[derive(Deserialize)]
    struct Params {
        limit: Option<String>,
        after: Option<String>,
    }

    async fn query(ApiQuery(params): ApiQuery<Params>) -> String {
        format!("{:?}|{:?}", params.limit, params.after)
    }

    async fn application(Named(name): Named<AppName>) -> String {
        name.0
    }

    async fn resource(Named(name): Named<ResourceName>) -> String {
        name.0
    }

    async fn group(RawSegment(group): RawSegment<Group>) -> String {
        group.0
    }

    async fn ask(uri: &str) -> (StatusCode, String) {
        let router = Router::new()
            .route("/q", get(query))
            .route("/apps/{name}/versions", get(application))
            .route("/resources/{name}", get(resource))
            .route("/resources/{name}/grants/{group}", get(group));
        let request = Request::builder()
            .uri(uri)
            .body(Body::empty())
            .expect("a request");
        let response = router.oneshot(request).await.expect("infallible");
        let status = response.status();
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("a body")
            .to_bytes();
        (status, String::from_utf8_lossy(&bytes).into_owned())
    }

    #[tokio::test]
    async fn a_query_is_read_by_name_with_the_forms_plus_and_strict_escapes() {
        let (status, body) = ask("/q?limit=5&after=a+b%21").await;
        assert_eq!(
            (status, body.as_str()),
            (StatusCode::OK, "Some(\"5\")|Some(\"a b!\")")
        );
        let (_, body) = ask("/q").await;
        assert_eq!(body, "None|None");
        // A parameter written without `=` has the empty value.
        let (_, body) = ask("/q?limit").await;
        assert_eq!(body, "Some(\"\")|None");
        // `%2B` is a plus; a `+` is a space.
        let (_, body) = ask("/q?after=%2B+").await;
        assert_eq!(body, "None|Some(\"+ \")");
    }

    #[tokio::test]
    async fn a_parameter_given_twice_or_with_a_broken_escape_is_malformed() {
        for uri in [
            "/q?limit=1&limit=2",
            "/q?limit=%zz",
            "/q?after=%",
            "/q?after=%ff",
            "/q?limit=1&after=%4",
        ] {
            let (status, body) = ask(uri).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
            assert!(body.contains(r#""reason":"malformed""#), "{uri}: {body}");
        }
    }

    #[tokio::test]
    async fn a_parameter_the_path_does_not_take_is_ignored_whatever_it_holds() {
        for uri in [
            "/q?other=%zz&limit=1",
            "/q?x=1&x=2&limit=1",
            "/q?&&limit=1&",
        ] {
            let (status, body) = ask(uri).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            assert_eq!(body, "Some(\"1\")|None", "{uri}");
        }
    }

    #[tokio::test]
    async fn a_name_in_the_path_is_read_as_sent_and_only_a_name_can_be_one() {
        let (status, body) = ask("/apps/notes/versions").await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "notes"));
        // `%61` is not `a`: what is not a name is `404`, with the envelope.
        for uri in [
            "/apps/%6eotes/versions",
            "/apps/Notes/versions",
            "/apps/-a/versions",
            "/apps/xn--a/versions",
        ] {
            let (status, body) = ask(uri).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{uri}");
            assert!(body.contains(r#""reason":"not-found""#), "{uri}: {body}");
            assert!(body.contains("no such Application"), "{uri}: {body}");
        }
        let (status, body) = ask("/resources/devops_1").await;
        assert_eq!((status, body.as_str()), (StatusCode::OK, "devops_1"));
        let (status, body) = ask("/resources/dev%6fps").await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(body.contains("no such Resource"), "{body}");
    }

    #[tokio::test]
    async fn a_segment_that_may_hold_an_escape_is_decoded_once_and_strictly() {
        let (_, body) = ask("/resources/devops/grants/eng%20team").await;
        assert_eq!(body, "eng team");
        // One decoding: `%2541` is `%41`, never `A`.
        let (_, body) = ask("/resources/devops/grants/%2541").await;
        assert_eq!(body, "%41");
        // An escaped slash stays inside the segment.
        let (_, body) = ask("/resources/devops/grants/a%2Fb").await;
        assert_eq!(body, "a/b");
        for uri in [
            "/resources/devops/grants/%zz",
            "/resources/devops/grants/%ff",
            "/resources/devops/grants/%0a",
        ] {
            let (status, body) = ask(uri).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
            assert!(body.contains(r#""reason":"malformed""#), "{uri}: {body}");
        }
    }
}
