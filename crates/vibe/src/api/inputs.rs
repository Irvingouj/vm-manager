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

use axum::extract::{FromRequestParts, MatchedPath};
use axum::http::request::Parts;
use serde::de::DeserializeOwned;
use serde::de::value::MapDeserializer;

use super::error::ApiError;
use super::extract::Emptied;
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

fn pairs_of(query: &str) -> Option<Vec<(String, String)>> {
    query
        .split('&')
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            Some((
                crate::percent::decode_with(key, crate::percent::Plus::Space)?,
                crate::percent::decode_with(value, crate::percent::Plus::Space)?,
            ))
        })
        .collect()
}

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for ApiQuery<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        let query = parts.uri.query().unwrap_or("");
        let pairs = pairs_of(query).ok_or_else(|| {
            ApiError::BadQuery("a key or a value of the query has a broken escape".to_owned())
        })?;
        let reader = MapDeserializer::<_, serde::de::value::Error>::new(
            pairs.into_iter().map(|(key, value)| (key, Text(value))),
        );
        T::deserialize(reader).map(Self).map_err(|_| {
            ApiError::BadQuery(
                "a parameter of the query is given twice, is missing or is not written as the path takes it".to_owned(),
            )
        })
    }
}

/// A value of the query: text, which is also what an optional member holds
/// when the parameter is there (serde's own string reader refuses `Option`).
struct Text(String);

impl<'de, E: serde::de::Error> serde::de::IntoDeserializer<'de, E> for Text {
    type Deserializer = TextReader<E>;

    fn into_deserializer(self) -> TextReader<E> {
        TextReader(self.0, std::marker::PhantomData)
    }
}

/// What a visitor makes (serde's own type, nothing of JSON).
type Read<'de, V> = <V as serde::de::Visitor<'de>>::Value;

struct TextReader<E>(String, std::marker::PhantomData<E>);

impl<'de, E: serde::de::Error> serde::Deserializer<'de> for TextReader<E> {
    type Error = E;

    fn deserialize_any<V: serde::de::Visitor<'de>>(self, visitor: V) -> Result<Read<'de, V>, E> {
        visitor.visit_string(self.0)
    }

    fn deserialize_option<V: serde::de::Visitor<'de>>(self, visitor: V) -> Result<Read<'de, V>, E> {
        visitor.visit_some(self)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf unit unit_struct newtype_struct seq tuple tuple_struct
        map struct enum identifier ignored_any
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Limit<const MAX: i64>(pub(crate) i64);

impl<'de, const MAX: i64> serde::Deserialize<'de> for Limit<MAX> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        plain_number(&text)
            .filter(|n| (1..=MAX).contains(n))
            .map(Self)
            .ok_or_else(|| serde::de::Error::custom("not a plain number in its bounds"))
    }
}

/// A segment of the path as it was sent: the part of the path where the
/// route's pattern has `{capture}`, nothing decoded.
///
/// On a route that stands for the path with a segment empty ([`Emptied`]),
/// that segment is the empty one, and the positions are those of the pattern
/// it stands for.
fn segment<'p>(parts: &'p Parts, capture: &str) -> Option<&'p str> {
    let twin = parts.extensions.get::<Emptied>();
    if let Some(twin) = twin
        && twin.captures.iter().any(|empty| empty == capture)
    {
        return Some("");
    }
    let pattern = match twin {
        Some(twin) => twin.pattern.as_ref(),
        None => parts.extensions.get::<MatchedPath>()?.as_str(),
    };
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

/// An [`Escaped`] segment as an extractor.
pub(crate) struct RawSegment<E>(pub(crate) E);

impl<S: Send + Sync, E: Escaped> FromRequestParts<S> for RawSegment<E> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        let written = segment(parts, E::CAPTURE).ok_or(ApiError::Internal)?;
        let decoded = crate::percent::decode_with(written, crate::percent::Plus::Kept)
            .ok_or_else(|| ApiError::BadSegment(E::BROKEN.to_owned()))?;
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
            let pairs = vec![("limit".to_owned(), Text(text.to_owned()))];
            let reader = MapDeserializer::<_, serde::de::value::Error>::new(pairs.into_iter());
            Asked::deserialize(reader).map(|l| l.limit.0).ok()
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
