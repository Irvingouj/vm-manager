//! Who is this request's User.
//!
//! Ingress asks a [`SignIn`] for the User of every request before it looks
//! the Application up. Real sessions (OIDC, a cookie per Application's
//! subdomain) are a later ticket and fill the same seam; the Request runner
//! never sees how a User was established.
//!
//! - [`NoSignIn`]: nobody is signed in. Used until real sessions exist,
//!   unless the stand-in is switched on.
//! - [`StandInSignIn`]: development only. The caller states the User and
//!   their Groups in two headers.
//! - [`LocalSignIn`]: the local run's (`vibe request`, `vibe dev`): the test
//!   User the local run chose is put in the request's extensions, where
//!   nothing that comes over the wire can put anything.
//!
//! Whatever the caller uses to state the User never reaches Application
//! code: Ingress removes every header under [`RESERVED_HEADER_PREFIX`],
//! whichever sign-in is in use ([`remove_reserved_headers`]).

use bytes::Bytes;
use http_body_util::Full;
use hyper::header::HeaderValue;
use hyper::http::request::Parts;
use hyper::{HeaderMap, Response, StatusCode};

use crate::user::{ProviderGroup, User, UserId};

/// Every request header whose name starts with this belongs to the
/// platform, and is removed before the request reaches Application code.
pub const RESERVED_HEADER_PREFIX: &str = "x-vm-";

/// The stand-in sign-in's header for the User's id.
pub const STAND_IN_USER_HEADER: &str = "x-vm-stand-in-user";

/// The stand-in sign-in's header for the User's Groups, comma-separated.
pub const STAND_IN_GROUPS_HEADER: &str = "x-vm-stand-in-groups";

words! {
    /// How people sign in to the installation: the `sign_in` member of
    /// `GET /v1/installation`, written by the API, shown by the Dashboard's
    /// installation page and read by the tool's `sign-in`.
    SignInWay {
        /// OIDC is connected.
        Oidc => "oidc",
        /// The development stand-in, OIDC not connected.
        StandIn => "stand-in",
        /// Neither: nobody can sign in.
        Nobody => "none",
    }
}

/// The `400` a request is answered, in plain text, when its sign-in is
/// malformed. Built here, once.
pub fn malformed_refusal() -> Response<Full<Bytes>> {
    crate::theme::own(
        StatusCode::BAD_REQUEST,
        "Bad request: the sign-in is malformed.\n",
    )
}

/// The `401` a request is answered, in plain text, when nobody is signed in,
/// however the sign-in failed. Built here, once.
pub fn not_signed_in_refusal() -> Response<Full<Bytes>> {
    crate::theme::own(StatusCode::UNAUTHORIZED, "Not signed in.\n")
}

/// The longest stand-in header value accepted, in bytes.
pub const MAX_STAND_IN_VALUE_BYTES: usize = 256;

/// What a sign-in method says about a request.
#[derive(Debug, PartialEq, Eq)]
pub enum SignedIn {
    User(User),
    /// No User: the request is refused before any Application code runs.
    NotSignedIn,
    /// The caller tried to sign in, but what it sent makes no sense. The
    /// reason is for the log; it never echoes what was sent.
    Malformed(&'static str),
}

impl SignedIn {
    /// The User the stand-in's (or the local run's) headers name, or nobody:
    /// a malformed one signs nobody in. What the API's and the Dashboard's
    /// gates take as the stand-in's answer when no other credential decides.
    pub fn into_user(self) -> Option<User> {
        match self {
            Self::User(user) => Some(user),
            Self::NotSignedIn | Self::Malformed(_) => None,
        }
    }
}

/// Only the configured stand-in can attest to an identity given in headers.
pub(crate) struct StandIn(User);

impl StandIn {
    pub(crate) fn user(&self) -> &User {
        &self.0
    }

    pub(crate) fn into_user(self) -> User {
        self.0
    }
}

pub(crate) enum Stated {
    StandIn(StandIn),
    Other(SignedIn),
}

impl Stated {
    pub(crate) fn into_signed_in(self) -> SignedIn {
        match self {
            Self::StandIn(stated) => SignedIn::User(stated.into_user()),
            Self::Other(other) => other,
        }
    }
}

/// What `sign_in` says of `request`, or the `400` that a malformed sign-in is
/// answered whatever the address and the path: the one place the stand-in's
/// headers are refused, for the API's gate and the pages' layer alike.
///
/// The `Err` is boxed because the answer is a whole `Response`, far larger
/// than the `SignedIn` of the `Ok` (clippy's `result_large_err`); it is read
/// once, to be sent.
pub fn stated(
    sign_in: &dyn SignIn,
    request: &Parts,
) -> Result<SignedIn, Box<Response<Full<Bytes>>>> {
    attest(sign_in, request).map(Stated::into_signed_in)
}

pub(crate) fn attest(
    sign_in: &dyn SignIn,
    request: &Parts,
) -> Result<Stated, Box<Response<Full<Bytes>>>> {
    match sign_in.user_of(request) {
        SignedIn::Malformed(_) => Err(Box::new(malformed_refusal())),
        SignedIn::User(user) if sign_in.is_stand_in() => Ok(Stated::StandIn(StandIn(user))),
        stated => Ok(Stated::Other(stated)),
    }
}

/// A way of establishing the User of a request.
///
/// A caller can choose the platform's sign-in method.
///
/// ```
/// use vibe::sign_in::{LocalSignIn, NoSignIn, SignIn, StandInSignIn};
///
/// fn choose(_: &dyn SignIn) {}
/// choose(&LocalSignIn);
/// choose(&StandInSignIn);
/// choose(&NoSignIn);
/// ```
///
/// A caller cannot treat a local test identity as a verified stand-in.
///
/// ```compile_fail,E0277
/// use vibe::sign_in::{LocalSignIn, SignIn, SignedIn};
///
/// struct Unverified;
///
/// impl SignIn for Unverified {
///     fn user_of(&self, parts: &hyper::http::request::Parts) -> SignedIn {
///         LocalSignIn.user_of(parts)
///     }
///
///     fn is_stand_in(&self) -> bool {
///         true
///     }
/// }
/// ```
pub trait SignIn: Send + Sync + sealed::Mode {
    fn user_of(&self, request: &Parts) -> SignedIn;

    /// Whether this is the development-only stand-in.
    fn is_stand_in(&self) -> bool;
}

mod sealed {
    pub trait Mode {}
    impl Mode for super::StandInSignIn {}
    impl Mode for super::LocalSignIn {}
    impl Mode for super::NoSignIn {}
}

/// Nobody is signed in.
pub struct NoSignIn;

impl SignIn for NoSignIn {
    fn user_of(&self, _request: &Parts) -> SignedIn {
        SignedIn::NotSignedIn
    }

    fn is_stand_in(&self) -> bool {
        false
    }
}

/// The test User the local run chose for a request, put in the request's
/// extensions by the local run itself (`vibe request`, `vibe dev`).
#[derive(Clone, Debug)]
pub struct ChosenTestUser(pub User);

/// The local run's: a request is signed in as the [`ChosenTestUser`] its
/// extensions hold, and is not signed in without one. Nothing of the
/// request's headers counts: an extension is never made from the wire.
pub struct LocalSignIn;

impl SignIn for LocalSignIn {
    fn user_of(&self, request: &Parts) -> SignedIn {
        match request.extensions.get::<ChosenTestUser>() {
            // Copied: each request owns its User; once per request.
            Some(chosen) => SignedIn::User(chosen.0.clone()),
            None => SignedIn::NotSignedIn,
        }
    }

    fn is_stand_in(&self) -> bool {
        false
    }
}

/// Development only: the caller states who the User is.
///
/// - [`STAND_IN_USER_HEADER`]: the User's id, exactly once, handed over
///   unchanged.
/// - [`STAND_IN_GROUPS_HEADER`]: their Groups, comma-separated, at most
///   once; entries trimmed, empty ones dropped, repeats kept once, in the
///   order first stated.
///
/// Each value is UTF-8, at most [`MAX_STAND_IN_VALUE_BYTES`] long, with no
/// control character.
pub struct StandInSignIn;

impl SignIn for StandInSignIn {
    fn user_of(&self, request: &Parts) -> SignedIn {
        let headers = &request.headers;
        let id = match one_value(headers, STAND_IN_USER_HEADER) {
            Ok(Some(id)) => id,
            Ok(None) => return SignedIn::NotSignedIn,
            Err(problem) => return SignedIn::Malformed(problem.words()),
        };
        if id.is_empty() {
            return SignedIn::Malformed("the stand-in User is empty");
        }
        let groups = match one_value(headers, STAND_IN_GROUPS_HEADER) {
            Ok(groups) => groups.unwrap_or_default(),
            Err(problem) => return SignedIn::Malformed(problem.words()),
        };
        let mut kept: Vec<String> = Vec::new();
        for group in groups.split(',').map(str::trim) {
            if !group.is_empty() && !kept.iter().any(|g| g == group) {
                kept.push(group.to_owned());
            }
        }
        match UserId::new(id) {
            Ok(id) => SignedIn::User(User::new(id, ProviderGroup::all(kept))),
            Err(_) => SignedIn::Malformed("the stand-in User is not a user id"),
        }
    }

    fn is_stand_in(&self) -> bool {
        true
    }
}

/// Why a stand-in header's value is refused. The words are what a refused
/// request is answered with.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.words())]
enum HeaderProblem {
    MoreThanOnce,
    TooLong,
    NotUtf8,
    Control,
}

impl HeaderProblem {
    fn words(self) -> &'static str {
        match self {
            Self::MoreThanOnce => "a stand-in header is given more than once",
            Self::TooLong => "a stand-in header is too long",
            Self::NotUtf8 => "a stand-in header is not UTF-8",
            Self::Control => "a stand-in header holds a control character",
        }
    }
}

/// The one value of a header, checked; `None` when absent.
fn one_value<'h>(headers: &'h HeaderMap, name: &str) -> Result<Option<&'h str>, HeaderProblem> {
    let mut values = headers.get_all(name).iter();
    let Some(value) = values.next() else {
        return Ok(None);
    };
    if values.next().is_some() {
        return Err(HeaderProblem::MoreThanOnce);
    }
    checked(value).map(Some)
}

fn checked(value: &HeaderValue) -> Result<&str, HeaderProblem> {
    if value.len() > MAX_STAND_IN_VALUE_BYTES {
        return Err(HeaderProblem::TooLong);
    }
    let text = std::str::from_utf8(value.as_bytes()).map_err(|_| HeaderProblem::NotUtf8)?;
    if text.chars().any(char::is_control) {
        return Err(HeaderProblem::Control);
    }
    Ok(text)
}

/// Removes every platform header ([`RESERVED_HEADER_PREFIX`]); header
/// names are already in lower case.
pub fn remove_reserved_headers(headers: &mut HeaderMap) {
    // The names are copied because the map cannot be changed while its
    // keys are borrowed; only the reserved ones, usually one or two.
    let reserved: Vec<_> = headers
        .keys()
        .filter(|name| name.as_str().starts_with(RESERVED_HEADER_PREFIX))
        .cloned()
        .collect();
    for name in &reserved {
        headers.remove(name);
    }
}

#[cfg(test)]
mod tests {
    use hyper::HeaderMap;
    use hyper::header::HeaderValue;

    use super::{MAX_STAND_IN_VALUE_BYTES, STAND_IN_USER_HEADER, one_value};

    /// The words are those of the HEAD `&'static str` errors.
    #[test]
    fn a_refused_header_says_what_it_said() {
        let mut headers = HeaderMap::new();
        headers.append(STAND_IN_USER_HEADER, HeaderValue::from_static("a"));
        headers.append(STAND_IN_USER_HEADER, HeaderValue::from_static("b"));
        let words = |headers: &HeaderMap| {
            one_value(headers, STAND_IN_USER_HEADER)
                .err()
                .map(|e| e.to_string())
        };
        assert_eq!(
            words(&headers).as_deref(),
            Some("a stand-in header is given more than once")
        );
        let mut headers = HeaderMap::new();
        headers.insert(
            STAND_IN_USER_HEADER,
            HeaderValue::from_str(&"a".repeat(MAX_STAND_IN_VALUE_BYTES + 1))
                .unwrap_or_else(|_| HeaderValue::from_static("")),
        );
        assert_eq!(
            words(&headers).as_deref(),
            Some("a stand-in header is too long")
        );
        headers.insert(
            STAND_IN_USER_HEADER,
            HeaderValue::from_bytes(&[0xff]).unwrap_or_else(|_| HeaderValue::from_static("")),
        );
        assert_eq!(
            words(&headers).as_deref(),
            Some("a stand-in header is not UTF-8")
        );
        // U+0085 is a control character whose bytes a header value holds.
        headers.insert(
            STAND_IN_USER_HEADER,
            HeaderValue::from_bytes("a\u{85}".as_bytes())
                .unwrap_or_else(|_| HeaderValue::from_static("")),
        );
        assert_eq!(
            words(&headers).as_deref(),
            Some("a stand-in header holds a control character")
        );
    }
}
