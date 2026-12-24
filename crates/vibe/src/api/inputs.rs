//! The inputs of the API's paths, as extractors written once (ADR 0030):
//! the query and the path's segments. The tests drive them through a router
//! (`oneshot`, no socket).
//!
//! [`ApiQuery`] reads a query as a map of text for serde. [`Named`] and
//! [`RawSegment`] read a segment of the path from the path as it was sent:
//! axum's `Path` decodes `%61` to `a` and takes a broken escape as text, and
//! a name is never written with an escape (what is not a name stays `404`),
//! while the segments that may hold one (a Group, an outbound entry) are
//! decoded by [`crate::percent`], strictly and once, so that `%2541` is `%41`
//! and never `A`.

use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use serde::de::DeserializeOwned;

use super::error::ApiError;
use crate::page_input::FormError;
use crate::query::Unread;
use crate::route_table::segment;
use crate::version_number::VersionNumber;

/// The query, read as `T`: split on `&` and `=`, each key and each value
/// percent-decoded strictly by [`crate::percent`], then read by serde's own
/// map reader. **One rule on every route:** `+` is a space, as a form writes
/// one (the readers of the Application's logs and Versions before read it as
/// a `+`; every other reader of a query read it as a space). A broken
/// escape, in any key or value, a parameter `T` does not name included, is
/// refused. A parameter given twice that `T` names is refused (serde's
/// `duplicate field`); a well-written one `T` does not name is ignored,
/// with whatever it holds. A pair without `=` has the empty value, and an
/// empty key names nothing. A value arrives as text: a number is a
/// [`Limit`], or a type of its own with a `Deserialize` that reads text.
pub(crate) struct ApiQuery<T>(pub(crate) T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for ApiQuery<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        // What serde says of a field may hold the value, so its text is not
        // kept: the message names the parameter (its NAME, never a value).
        crate::query::read::<T, FormError>(parts.uri.query().unwrap_or(""))
            .map(Self)
            .map_err(|problem| ApiError::BadQuery(query_words(&problem)))
    }
}

/// What the API says of a query that is not read as the path's type.
fn query_words(problem: &Unread<FormError>) -> String {
    match problem {
        Unread::BrokenEscape(_) => "a key or a value of the query has a broken escape".to_owned(),
        Unread::Fields {
            error: FormError::Twice(name),
            ..
        } => format!("?{name} is given twice"),
        Unread::Fields {
            error: FormError::Missing(name),
            ..
        } => format!("?{name} is missing"),
        Unread::Fields {
            parameter: Some(name),
            ..
        } => format!("?{name} is not written as the path takes it"),
        Unread::Fields { .. } => {
            "a parameter of the query is given twice, is missing or is not written as the path takes it".to_owned()
        }
    }
}

/// A whole number written plainly in a query: digits, no sign, no leading
/// zero, above 0, at most 18 digits (`01`, `+1` and `-1` are refused).
pub(crate) fn plain_number(text: &str) -> Option<i64> {
    let canonical = !text.is_empty()
        && !text.starts_with('0')
        && text.len() <= 18
        && text.bytes().all(|b| b.is_ascii_digit());
    canonical.then(|| text.parse().ok()).flatten()
}

/// A whole number written plainly (see [`plain_number`]) from 1 to `MAX`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct Limit<const MAX: i64>(pub(crate) i64);

/// A text that is no plain number in the bounds of a [`Limit`].
#[derive(Debug, thiserror::Error)]
#[error("not a plain number in its bounds")]
pub(crate) struct NotALimit;

impl<const MAX: i64> TryFrom<String> for Limit<MAX> {
    type Error = NotALimit;

    fn try_from(text: String) -> Result<Self, NotALimit> {
        plain_number(&text)
            .filter(|n| (1..=MAX).contains(n))
            .map(Self)
            .ok_or(NotALimit)
    }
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
pub(crate) struct AppName(pub(crate) crate::registry::ApplicationName);

impl PathName for AppName {
    const CAPTURE: &'static str = "name";

    fn read(text: &str) -> Option<Self> {
        crate::registry::ApplicationName::new(text).ok().map(Self)
    }

    fn missing() -> ApiError {
        ApiError::NoApplication
    }
}

/// A Secret's name, in a namespace separate from Resources.
pub(crate) struct BindingPath(pub(crate) crate::resource_name::SecretName);

impl PathName for BindingPath {
    const CAPTURE: &'static str = "binding";

    fn read(text: &str) -> Option<Self> {
        crate::resource_name::SecretName::new(text).ok().map(Self)
    }

    fn missing() -> ApiError {
        ApiError::BadSegment("a Secret name is 1 to 63 lower-case letters, digits and underscores, starting with a letter".into())
    }
}

/// A Resource's name, `{name}`.
pub(crate) struct ResourcePath(pub(crate) crate::resources::ResourceName);

impl PathName for ResourcePath {
    const CAPTURE: &'static str = "name";

    fn read(text: &str) -> Option<Self> {
        crate::resources::ResourceName::new(text).ok().map(Self)
    }

    fn missing() -> ApiError {
        ApiError::NoResource
    }
}

/// A Version's number in a path, `{number}`: digits, no sign, no leading
/// zero, above 0.
pub(crate) struct VersionPath(pub(crate) VersionNumber);

impl PathName for VersionPath {
    const CAPTURE: &'static str = "number";

    fn read(text: &str) -> Option<Self> {
        let canonical =
            !text.is_empty() && !text.starts_with('0') && text.bytes().all(|b| b.is_ascii_digit());
        canonical
            .then(|| text.parse().ok())
            .flatten()
            .and_then(|number| VersionNumber::new(number).ok())
            .map(Self)
    }

    fn missing() -> ApiError {
        ApiError::NoVersion
    }
}

/// An Application's immutable id in a path, `{application_id}`: canonical
/// positive decimal bigint (`1`, never `01`, `+1`, `0` or out of range).
pub(crate) struct GitId(pub(crate) i64);

impl PathName for GitId {
    const CAPTURE: &'static str = "application_id";

    fn read(text: &str) -> Option<Self> {
        let id = text.parse::<i64>().ok()?;
        (id > 0 && id.to_string() == text).then_some(Self(id))
    }

    fn missing() -> ApiError {
        ApiError::NoApplication
    }
}

/// A static file's SHA-256 in a path, `{sha256}`: 64 lower-case hex digits.
pub(crate) struct DigestPath(pub(crate) crate::static_site::Digest);

impl PathName for DigestPath {
    const CAPTURE: &'static str = "sha256";

    fn read(text: &str) -> Option<Self> {
        crate::static_site::Digest::new(text).ok().map(Self)
    }

    fn missing() -> ApiError {
        ApiError::BadSegment("the SHA-256 in the path is not 64 lower-case hex digits".to_owned())
    }
}

/// A segment that may hold a `%` escape (a Group, an outbound entry),
/// decoded strictly, once, from the path as sent.
pub(crate) trait Escaped: Sized {
    /// The capture's name in the route's pattern.
    const CAPTURE: &'static str;

    /// What is said of a segment that is not percent-encoded as it must be
    /// (`400`).
    const BROKEN: &'static str;

    /// The value, when the decoded text can be one; else what is said of it
    /// (`400`).
    fn read(decoded: String) -> Result<Self, WhatIsWrong>;
}

/// What is wrong with a segment that is percent-encoded as it must be, in
/// the words of the answer.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct WhatIsWrong(pub(crate) String);

/// A segment as sent, percent-decoded strictly, once (`+` kept): the one
/// reading of an escaped segment, the API's and the Dashboard's.
pub(crate) fn decoded(written: &str) -> Option<String> {
    crate::percent::decode_with(written, crate::percent::Plus::Kept)
}

/// A Group's name in a path as sent: none when it is not percent-encoded
/// as it must be or cannot be a Group's name.
pub(crate) fn group_segment(written: &str) -> Option<crate::resource_name::Group> {
    decoded(written).and_then(|text| crate::resource_name::Group::from_owned(text).ok())
}

/// An [`Escaped`] segment as an extractor.
pub(crate) struct RawSegment<E>(pub(crate) E);

impl<S: Send + Sync, E: Escaped> FromRequestParts<S> for RawSegment<E> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        let written = segment(parts, E::CAPTURE).ok_or(ApiError::Internal)?;
        let decoded = decoded(written).ok_or_else(|| ApiError::BadSegment(E::BROKEN.to_owned()))?;
        E::read(decoded)
            .map(Self)
            .map_err(|WhatIsWrong(words)| ApiError::BadSegment(words))
    }
}

/// A Group's name, `{group}`.
pub(crate) struct GroupPath(pub(crate) crate::resources::Group);

impl Escaped for GroupPath {
    const CAPTURE: &'static str = "group";
    const BROKEN: &'static str = "the Group in the path is not percent-encoded UTF-8: send it percent-encoded as one path segment";

    fn read(decoded: String) -> Result<Self, WhatIsWrong> {
        match crate::resources::Group::from_owned(decoded) {
            Ok(group) => Ok(Self(group)),
            Err(_) => Err(WhatIsWrong("the Group in the path is not 1 to 256 bytes of UTF-8 without a control character: send the Group percent-encoded as one path segment".to_owned()))
        }
    }
}

/// An entry of the outbound list, `{entry}`.
pub(crate) struct Host(pub(crate) crate::outbound::Entry);

impl Escaped for Host {
    const CAPTURE: &'static str = "entry";
    const BROKEN: &'static str = "the entry is not percent-encoded as a path segment: encode it, such as api.example.com%3A8443";

    fn read(decoded: String) -> Result<Self, WhatIsWrong> {
        crate::outbound::Entry::parse(&decoded)
            .map(Self)
            .map_err(|problem| WhatIsWrong(crate::outbound::problem_words(problem)))
    }
}

#[cfg(test)]
mod tests {
    use super::{Escaped, GroupPath};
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
        name.0.into_string()
    }

    async fn resource(Named(name): Named<ResourcePath>) -> String {
        name.0.into_string()
    }

    async fn group(RawSegment(group): RawSegment<GroupPath>) -> String {
        group.0.into_string()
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
    async fn a_parameter_the_path_does_not_take_is_ignored_when_it_is_well_written() {
        for uri in ["/q?other=1&limit=1", "/q?x=1&x=2&limit=1", "/q?&&limit=1&"] {
            let (status, body) = ask(uri).await;
            assert_eq!(status, StatusCode::OK, "{uri}");
            assert_eq!(body, "Some(\"1\")|None", "{uri}");
        }
    }

    #[tokio::test]
    async fn a_broken_escape_is_refused_in_any_key_or_value_even_one_nobody_reads() {
        // Before the strict reader, an unknown parameter's escape was not read.
        for uri in ["/q?other=%zz&limit=1", "/q?%zz=1", "/q?%=1&limit=1"] {
            let (status, _) = ask(uri).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}");
        }
        // An escaped key is decoded: `%6cimit` is `limit`.
        let (_, body) = ask("/q?%6cimit=7").await;
        assert_eq!(body, "Some(\"7\")|None");
    }

    #[test]
    fn a_plain_number_is_digits_without_sign_or_leading_zero() {
        #[derive(Deserialize)]
        struct Asked {
            limit: Limit<1000>,
        }
        let read = |text: &str| {
            let pairs = vec![crate::query::Field {
                name: "limit".to_owned(),
                value: text.to_owned(),
            }];
            crate::query::deserialize::<Asked, serde::de::value::Error>(pairs)
                .map(|l| l.limit.0)
                .ok()
        };
        assert_eq!(read("5"), Some(5));
        for refused in [
            "",
            "0",
            "01",
            "+1",
            "-1",
            "1.5",
            "1e3",
            "1234567890123456789",
            "1001",
        ] {
            assert_eq!(read(refused), None, "{refused}");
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

    /// The words a client reads name the Group, not the type that holds it.
    #[test]
    fn a_refusal_of_a_group_in_the_path_says_the_group() {
        assert!(GroupPath::BROKEN.starts_with("the Group in the path is not percent-encoded"));
        let refused = GroupPath::read(String::new()).err().map(|wrong| wrong.0);
        let said = refused.expect("an empty group is refused");
        assert!(
            said.starts_with("the Group in the path is not 1 to 256 bytes"),
            "{said}"
        );
        assert!(said.contains("send the Group percent-encoded"), "{said}");
        assert!(!said.contains("GroupPath"), "{said}");
    }
}
