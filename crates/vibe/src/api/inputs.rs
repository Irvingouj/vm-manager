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

use axum::extract::{FromRequestParts, MatchedPath};
use axum::http::request::Parts;
use serde::de::DeserializeOwned;
use serde::de::value::MapDeserializer;

use super::error::ApiError;

/// The query, read as `T`: split on `&` and `=`, each key and each value
/// percent-decoded strictly by [`crate::percent`] (`+` is a space, as a form
/// writes one), then read by serde's own map reader. A broken escape, in any
/// key or value, is refused. A parameter given twice that `T` names is
/// refused (serde's `duplicate field`); one `T` does not name is ignored,
/// with whatever it holds. A pair without `=` has the empty value, and an
/// empty key names nothing. A value arrives as text: a number is a
/// [`PlainNumber`], or a type of its own with a `Deserialize` that reads text.
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the routes that take a query move in the next batches"
    )
)]
pub(crate) struct ApiQuery<T>(pub(crate) T);

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "read by ApiQuery, which no route takes yet")
)]
fn pairs_of(query: &str) -> Option<Vec<(String, String)>> {
    query
        .split('&')
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            Some((
                crate::percent::decode(key, true)?,
                crate::percent::decode(value, true)?,
            ))
        })
        .collect()
}

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for ApiQuery<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        let query = parts.uri.query().unwrap_or("");
        let pairs = pairs_of(query).ok_or(ApiError::BadQuery(
            "a key or a value of the query has a broken escape",
        ))?;
        let reader = MapDeserializer::<_, serde::de::value::Error>::new(
            pairs.into_iter().map(|(key, value)| (key, Text(value))),
        );
        T::deserialize(reader).map(Self).map_err(|_| {
            ApiError::BadQuery(
                "a parameter of the query is given twice or is not written as the path takes it",
            )
        })
    }
}

/// A value of the query: text, which is also what an optional member holds
/// when the parameter is there (serde's own string reader refuses `Option`).
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "read by ApiQuery, which no route takes yet")
)]
struct Text(String);

impl<'de, E: serde::de::Error> serde::de::IntoDeserializer<'de, E> for Text {
    type Deserializer = TextReader<E>;

    fn into_deserializer(self) -> TextReader<E> {
        TextReader(self.0, std::marker::PhantomData)
    }
}

/// What a visitor makes (serde's own type, nothing of JSON).
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "read by ApiQuery, which no route takes yet")
)]
type Read<'de, V> = <V as serde::de::Visitor<'de>>::Value;

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "read by ApiQuery, which no route takes yet")
)]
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the routes that take a number move in the next batches"
    )
)]
pub(crate) struct PlainNumber(pub(crate) i64);

impl<'de> serde::Deserialize<'de> for PlainNumber {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        super::query::plain_number(&text)
            .map(Self)
            .ok_or_else(|| serde::de::Error::custom("not a plain number"))
    }
}

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the routes that take a segment of the path move in the next batches"
    )
)]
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

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the routes that take a segment of the path move in the next batches"
    )
)]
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

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the routes that take a segment of the path move in the next batches"
    )
)]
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

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the routes that take a segment of the path move in the next batches"
    )
)]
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

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the routes that take a segment of the path move in the next batches"
    )
)]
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

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the routes that take a segment of the path move in the next batches"
    )
)]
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

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the routes that take a segment of the path move in the next batches"
    )
)]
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

#[cfg_attr(
    not(test),
    expect(
        dead_code,
        reason = "the routes that take a segment of the path move in the next batches"
    )
)]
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
        struct Limit {
            limit: PlainNumber,
        }
        let read = |text: &str| {
            let pairs = vec![("limit".to_owned(), Text(text.to_owned()))];
            let reader = MapDeserializer::<_, serde::de::value::Error>::new(pairs.into_iter());
            Limit::deserialize(reader).map(|l| l.limit.0).ok()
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
}
