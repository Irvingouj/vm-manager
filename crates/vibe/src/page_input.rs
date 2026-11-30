//! What the pages of the platform's own (the sign-in address's and the
//! Dashboard's) take in, read once (ADR 0030): a query, and a form's body.
//!
//! [`PageQuery`] reads the query as a map of text for serde; [`PageForm`]
//! holds a request's body until the route asks for it, because the order of
//! what a page refuses is the contract's (a Resource that is not there is
//! `404` before a body that is too large is `400`), and reads it bounded
//! ([`MAX_FORM_BYTES`](crate::body::MAX_FORM_BYTES)) and within
//! [`FORM_READ_TIMEOUT`], as a form (one `Content-Type`, `application/x-www-form-urlencoded`),
//! then as serde reads a map.
//!
//! **Strict, as the API's `ApiQuery` is.** Every key and every value is
//! percent-decoded by [`crate::percent`] (`+` is a space, as a form writes
//! one): a broken escape, or bytes that are not UTF-8, in any key or value
//! of the query or the form, is refused. A field the type names given twice
//! is refused, naming the field ([`FormError::Twice`]); one the type does not
//! name is ignored with whatever it holds. A pair with no `=` has the empty
//! value, and an empty key names nothing. A value arrives as text, which is
//! what an `Option<String>` member holds when the field is there.
//!
//! These are not `axum::extract::Query` and `Form`: they read a `%` that is
//! not two hex digits as text and non-UTF-8 lossily, where the contract
//! refuses them (`crate::percent` says the same), and `Form` answers `415`
//! and `422` where each page says its own words.

use std::convert::Infallible;
use std::marker::PhantomData;
use std::time::Duration;

use axum::body::Body;
use axum::extract::{FromRequest, FromRequestParts, MatchedPath, Request};
use axum::http::HeaderMap;
use axum::http::StatusCode;
use axum::http::header::CONTENT_TYPE;
use axum::http::request::Parts;
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use serde::de::value::MapDeserializer;
use serde::de::{DeserializeOwned, Visitor};

use crate::body::{self, MAX_FORM_BYTES, ReadFailure};
use crate::origin::Reached;

/// The longest a browser may take to send the body of a form.
pub const FORM_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Why a query or a form is not read as the page's type.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FormError {
    /// A key or a value has a `%` that is not followed by two hex digits,
    /// or does not decode to UTF-8.
    #[error("a key or a value has a broken escape")]
    BrokenEscape,
    /// A field the page's type names is given twice.
    #[error("the field {0} is given twice")]
    Twice(&'static str),
    /// A field the page's type needs is not there.
    #[error("the field {0} is missing")]
    Missing(&'static str),
    /// A value is not of the type asked for. What serde said of it is not
    /// kept: it may hold the value.
    #[error("a field is not written as the page takes it")]
    Wrong,
}

impl serde::de::Error for FormError {
    fn custom<T: std::fmt::Display>(_: T) -> Self {
        Self::Wrong
    }

    fn duplicate_field(field: &'static str) -> Self {
        Self::Twice(field)
    }

    fn missing_field(field: &'static str) -> Self {
        Self::Missing(field)
    }
}

/// What axum needs of a rejection (`FromRequestParts::Rejection` is
/// `IntoResponse`), and nothing a person should read: every route of the
/// pages takes a [`PageQuery`] or a [`Name`] as a `Result` and says its own
/// words, which `structure_http` holds, so a route that took one bare is a
/// defect and answers `500`, not the `400` of a page nobody wrote.
impl IntoResponse for FormError {
    fn into_response(self) -> Response {
        (StatusCode::INTERNAL_SERVER_ERROR, "Unavailable.\n").into_response()
    }
}

/// The pairs of `text`, split on `&` and `=` and decoded strictly.
fn pairs_of(text: &str) -> Result<Vec<(String, String)>, FormError> {
    text.split('&')
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let key = crate::percent::decode_with(key, crate::percent::Plus::Space)
                .ok_or(FormError::BrokenEscape)?;
            let value = crate::percent::decode_with(value, crate::percent::Plus::Space)
                .ok_or(FormError::BrokenEscape)?;
            Ok((key, value))
        })
        .collect()
}

/// `text` read as `T`: see the module's text.
pub fn read_pairs<T: DeserializeOwned>(text: &str) -> Result<T, FormError> {
    let reader = MapDeserializer::<_, FormError>::new(
        pairs_of(text)?
            .into_iter()
            .map(|(key, value)| (key, Text(value))),
    );
    T::deserialize(reader)
}

/// `text` read as `T` when it is refused for a field given twice: the page
/// that shows what was typed beside the refusal reads it again with every
/// field given twice left out, so the other fields keep their values. Gives
/// what was read and the fields left out, in the order they were found; a
/// query refused for another reason (a broken escape) is the same refusal.
pub fn read_pairs_leaving_repeats<T: DeserializeOwned>(
    text: &str,
) -> Result<(T, Vec<&'static str>), FormError> {
    let mut left = Vec::new();
    let mut pairs = pairs_of(text)?;
    loop {
        let reader = MapDeserializer::<_, FormError>::new(
            pairs
                .iter()
                // Copied once more only for a query that was refused.
                .map(|(key, value)| (key.as_str(), Text(value.clone()))),
        );
        match T::deserialize(reader) {
            Ok(read) => return Ok((read, left)),
            Err(FormError::Twice(name)) if !left.contains(&name) => {
                left.push(name);
                pairs.retain(|(key, _)| key != name);
            }
            Err(other) => return Err(other),
        }
    }
}

/// A value: text, which is also what an optional member holds when the field
/// is there (serde's own string reader refuses `Option`).
struct Text(String);

impl<'de, E: serde::de::Error> serde::de::IntoDeserializer<'de, E> for Text {
    type Deserializer = TextReader<E>;

    fn into_deserializer(self) -> TextReader<E> {
        TextReader(self.0, PhantomData)
    }
}

/// What a visitor makes (serde's own type, nothing of JSON).
type Read<'de, V> = <V as Visitor<'de>>::Value;

struct TextReader<E>(String, PhantomData<E>);

impl<'de, E: serde::de::Error> serde::Deserializer<'de> for TextReader<E> {
    type Error = E;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<Read<'de, V>, E> {
        visitor.visit_string(self.0)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<Read<'de, V>, E> {
        visitor.visit_some(self)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf unit unit_struct newtype_struct seq tuple tuple_struct
        map struct enum identifier ignored_any
    }
}

/// The query of a request, read as `T` (the module's text). A request with
/// no query is read as an empty one.
pub struct PageQuery<T>(pub T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for PageQuery<T> {
    type Rejection = FormError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, FormError> {
        read_pairs(parts.uri.query().unwrap_or("")).map(Self)
    }
}

/// Where the request arrived, as the service that routes it (crate::hosts)
/// read it from the `Host` and left it in the request's extensions: the
/// host's name without its port, an address under the domain's name when it
/// is one, and the port written.
pub struct At {
    pub host: String,
    pub name: Option<String>,
    pub port: Option<u16>,
}

impl<S: Send + Sync> FromRequestParts<S> for At {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        Ok(match parts.extensions.get::<Reached>() {
            // Copied: the host and the name, once a request.
            Some(reached) => Self {
                host: reached.host.clone(),
                name: reached.name.clone(),
                port: reached.port,
            },
            None => Self {
                host: String::new(),
                name: None,
                port: None,
            },
        })
    }
}

/// The segment of the path where the route's pattern has `{name}`, as it was
/// sent: axum's `Path` would decode `%61` to `a`, and a name is never written
/// with an escape (what is not a name is the page's own `404`, the page
/// deciding). The route's pattern is `MatchedPath`.
pub struct Name(pub String);

impl<S: Send + Sync> FromRequestParts<S> for Name {
    type Rejection = FormError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, FormError> {
        let pattern = parts
            .extensions
            .get::<MatchedPath>()
            .ok_or(FormError::Wrong)?
            .as_str();
        let at = pattern
            .split('/')
            .position(|written| written == "{name}")
            .ok_or(FormError::Wrong)?;
        parts
            .uri
            .path()
            .split('/')
            .nth(at)
            // A name that is nothing is none (`/applications//sharing`).
            .filter(|segment| !segment.is_empty())
            // Copied: the name, once a request.
            .map(|segment| Self(segment.to_owned()))
            .ok_or(FormError::Wrong)
    }
}

/// Whether the route matched has a `{name}` in its pattern and the path
/// has nothing there (`/applications//sharing`): axum takes an empty segment
/// in the middle of a path for a name, where the pages say there is no such
/// page. A route with no `{name}` is never so.
pub struct EmptyName(pub bool);

impl<S: Send + Sync> FromRequestParts<S> for EmptyName {
    type Rejection = Infallible;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, Infallible> {
        let at = parts.extensions.get::<MatchedPath>().and_then(|matched| {
            matched
                .as_str()
                .split('/')
                .position(|written| written == "{name}")
        });
        Ok(Self(at.is_some_and(|at| {
            parts.uri.path().split('/').nth(at) == Some("")
        })))
    }
}

/// Who asked, once the gate of a surface knows: for the `request` record,
/// which the service that routes writes after the answer is made (also when
/// the request was refused later).
#[derive(Debug, Default)]
pub struct Visited {
    user: std::sync::OnceLock<String>,
}

impl Visited {
    /// The id of the User who asked, once known.
    pub fn user(&self) -> Option<&str> {
        self.user.get().map(String::as_str)
    }

    /// Notes the User. A second is never found for one request, and the
    /// first stays if one were.
    pub fn know_user(&self, id: &str) {
        // Once a request, for its record: a copy of the id.
        self.user.get_or_init(|| id.to_owned());
    }
}

/// Why a form's body is not read.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum FormProblem {
    /// The body did not arrive within [`FORM_READ_TIMEOUT`].
    #[error("the form did not arrive in time")]
    TimedOut,
    /// The body is over [`MAX_FORM_BYTES`].
    #[error("the form is larger than the bound")]
    TooLarge,
    /// The body could not be read to its end.
    #[error("the form could not be read")]
    Unreadable,
    /// The request does not say its body is a form.
    #[error("the body is not declared a form")]
    NotAForm,
    /// A form, but not as the page's type reads one.
    #[error(transparent)]
    Fields(#[from] FormError),
}

/// A request's body that a page reads as a form when its route asks, and not
/// before ([`PageForm::bytes`], [`PageForm::read`]): a route that never asks
/// leaves the body unread.
pub struct PageForm {
    body: Body,
    declared: bool,
}

impl PageForm {
    /// The body's bytes, at most [`MAX_FORM_BYTES`], whole within
    /// [`FORM_READ_TIMEOUT`], whatever the request says they are.
    pub async fn bytes(self) -> Result<Bytes, FormProblem> {
        body::read(self.body, MAX_FORM_BYTES, FORM_READ_TIMEOUT)
            .await
            .map_err(|failure| match failure {
                ReadFailure::TooLarge => FormProblem::TooLarge,
                ReadFailure::TimedOut => FormProblem::TimedOut,
                ReadFailure::Unreadable => FormProblem::Unreadable,
            })
    }

    /// The body read as `T`: its bytes ([`PageForm::bytes`]), then whether it
    /// was declared a form, then the fields as the module's text says.
    pub async fn read<T: DeserializeOwned>(self) -> Result<T, FormProblem> {
        let declared = self.declared;
        let bytes = self.bytes().await?;
        if !declared {
            return Err(FormProblem::NotAForm);
        }
        fields_of(&bytes)
    }

    /// [`PageForm::read`] without asking what the request declared the body:
    /// for the forms of the pages of Platform administrators, which have
    /// never looked at it.
    pub async fn fields<T: DeserializeOwned>(self) -> Result<T, FormProblem> {
        fields_of(&self.bytes().await?)
    }
}

impl<S: Send + Sync> FromRequest<S> for PageForm {
    type Rejection = Infallible;

    async fn from_request(request: Request, _: &S) -> Result<Self, Infallible> {
        let (parts, body) = request.into_parts();
        Ok(Self {
            body,
            declared: is_form(&parts.headers),
        })
    }
}

/// `bytes` read as the fields of `T`. A page that must read each of its
/// fields on its own (one given twice is not the others' loss) reads the same
/// bytes once a field.
pub fn fields_of<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, FormProblem> {
    let text = std::str::from_utf8(bytes).map_err(|_| FormError::BrokenEscape)?;
    Ok(read_pairs(text)?)
}

/// Whether the body is declared `application/x-www-form-urlencoded`: exactly
/// one `Content-Type`, whose media type is that, parameters allowed.
fn is_form(headers: &HeaderMap) -> bool {
    let mut types = headers.get_all(CONTENT_TYPE).iter();
    let (Some(one), None) = (types.next(), types.next()) else {
        return false;
    };
    one.to_str().is_ok_and(|t| {
        t.split(';').next().is_some_and(|m| {
            m.trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        })
    })
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::http::Request as HttpRequest;
    use axum::routing::{get, post};
    use http_body_util::BodyExt;
    use serde::Deserialize;
    use tower::ServiceExt;

    use super::*;

    #[derive(Deserialize)]
    struct Params {
        a: Option<String>,
        b: Option<String>,
    }

    async fn query(found: Result<PageQuery<Params>, FormError>) -> String {
        match found {
            Ok(PageQuery(p)) => format!("{:?}|{:?}", p.a, p.b),
            Err(error) => format!("refused: {error}"),
        }
    }

    async fn form(form: PageForm) -> String {
        match form.read::<Params>().await {
            Ok(p) => format!("{:?}|{:?}", p.a, p.b),
            Err(error) => format!("refused: {error:?}"),
        }
    }

    async fn ask(request: HttpRequest<Body>) -> String {
        let router = Router::new()
            .route("/q", get(query))
            .route("/f", post(form));
        let response = router.oneshot(request).await.expect("infallible");
        let bytes = response
            .into_body()
            .collect()
            .await
            .expect("a body")
            .to_bytes();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    async fn get_query(uri: &str) -> String {
        ask(HttpRequest::get(uri).body(Body::empty()).expect("request")).await
    }

    async fn post_form(types: &[&str], body: &str) -> String {
        let mut request = HttpRequest::post("/f");
        for t in types {
            request = request.header(CONTENT_TYPE, *t);
        }
        ask(request.body(Body::from(body.to_owned())).expect("request")).await
    }

    #[tokio::test]
    async fn a_query_is_read_with_plus_as_space_and_strict_escapes() {
        assert_eq!(
            get_query("/q?a=x+y%21&b").await,
            "Some(\"x y!\")|Some(\"\")"
        );
        assert_eq!(get_query("/q").await, "None|None");
        assert_eq!(
            get_query("/q?other=1&other=2&a=1").await,
            "Some(\"1\")|None"
        );
        for uri in ["/q?a=%zz", "/q?other=%", "/q?%=1", "/q?a=%ff"] {
            assert!(get_query(uri).await.starts_with("refused"), "{uri}");
        }
        assert_eq!(
            get_query("/q?a=1&a=2").await,
            "refused: the field a is given twice"
        );
    }

    #[tokio::test]
    async fn a_form_is_read_only_when_declared_one_by_exactly_one_content_type() {
        let ok = "application/x-www-form-urlencoded";
        assert_eq!(post_form(&[ok], "a=1&b=2").await, "Some(\"1\")|Some(\"2\")");
        assert_eq!(
            post_form(&["Application/X-WWW-Form-Urlencoded; charset=utf-8"], "a=1").await,
            "Some(\"1\")|None"
        );
        for types in [
            &[][..],
            &["text/plain"],
            &[ok, ok],
            &["application/x-www-form-urlencodedx"],
        ] {
            assert_eq!(
                post_form(types, "a=1").await,
                "refused: NotAForm",
                "{types:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_form_over_4_kib_is_too_large_and_a_field_twice_is_named() {
        let ok = "application/x-www-form-urlencoded";
        let long = format!("a={}", "x".repeat(MAX_FORM_BYTES));
        assert_eq!(post_form(&[ok], &long).await, "refused: TooLarge");
        assert_eq!(
            post_form(&[ok], "b=1&b=2").await,
            "refused: Fields(Twice(\"b\"))"
        );
        assert_eq!(
            post_form(&[ok], "a=%zz").await,
            "refused: Fields(BrokenEscape)"
        );
    }
}
