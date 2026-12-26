//! What a handler of the axum-routed API is given, written once (ADR 0030).
//!
//! **Who is calling, and the body, before routing decides anything.** The
//! [`gate`] is a layer on a route (with what each of its methods lets in, [`Level`]): in the
//! order the contract gives it, it reads the stand-in's headers (`400` when
//! malformed), finds who is calling ([`Callers::identify`], the readers of
//! `Authorization` and the stand-in staying where they were), refuses a
//! setup credential on any path but the one it is for, and reads the body,
//! bounded and timed (`413`, `408`). Only then does the route's method
//! router run, so a wrong method, a missing right or a body that does not
//! parse is refused after `401` and `413`, as the contract orders them.
//!
//! **What is handed on** is in the request's extensions: [`Identity`] and
//! [`ReadBody`]. The extractors read them: [`Signed`], [`Administrator`],
//! [`Connecting`] (who calls), [`ApiJson`] and [`ApiJsonOrEmpty`] (the
//! body), [`ApiQuery`] (the query), [`Named`] and [`Escaped`] (a segment of
//! the path). Each refuses with an [`ApiError`]. A body is not parsed when
//! it is taken: a handler asks ([`ApiJson::read`]) when the contract's
//! order has come to it.
//!
//! **Why not `axum::Json`, `Query` and `Path`** (ADR 0030, "What stays by
//! hand"): `Json` answers `415` and `422` and its text can repeat a value;
//! `Query` takes a broken `%` escape as text; `Path` decodes. Ours read the
//! same bytes the contract speaks of, and never print a value.

use std::sync::Arc;

use axum::body::Body;
use axum::extract::{FromRequestParts, Request, State};
use axum::handler::Handler;
use axum::http::request::Parts;
use axum::http::{HeaderMap, Method};
use axum::middleware::Next;
use axum::middleware::from_fn_with_state;
use axum::response::{IntoResponse, Response};
use axum::routing::{MethodFilter, MethodRouter};
use bytes::Bytes;
use parking_lot::Mutex;
use serde::de::DeserializeOwned;

use super::error::{ApiError, BodyProblem, Bound, Unavailable};
use super::{ApiHost, BODY_READ_TIMEOUT, MAX_BODY_BYTES, MAX_BODY_BYTES_NOT_SIGNED_IN};
use crate::body::{self, ReadFailure};
use crate::log::RequestFacts;
use crate::open::TracedError;
use crate::route_table::{Head, Taking};
use crate::sign_in::{SignIn, Stated};
use crate::tool_credentials::Digest;
use crate::user::User;

use crate::api_login::{Approval, Caller, Manager, Record, Role, SignedUser, Unidentified};

/// What the gate needs of the program to say who is calling: the sign-in the
/// program uses, the readers of the credentials, and who is a Platform
/// administrator. Implemented by the program's ingress (crate::hosts), and
/// by a scripted one in the tests.
pub(crate) trait Callers: Send + Sync + 'static {
    /// The sign-in in use: the stand-in's headers, or the local run's.
    fn sign_in(&self) -> &dyn SignIn;

    /// Who a request is from: its `Authorization` header decides alone when
    /// there is one, else `stated`.
    fn identify(
        &self,
        headers: &HeaderMap,
        stated: Stated,
    ) -> impl Future<Output = Result<Caller, Unidentified>> + Send;

    /// Whether `user` is a Platform administrator now, known.
    fn is_administrator(&self, user: &User) -> bool;

    /// Only the installation's sign-in policy can grant a write capability.
    #[cfg(not(test))]
    fn role(&self, signed: &Arc<SignedUser>) -> Role;

    /// The scripted host exercises the gate without issuing one.
    #[cfg(test)]
    fn role(&self, signed: &Arc<SignedUser>) -> Role {
        if self.is_administrator(&signed.record().user) {
            Role::Local
        } else {
            Role::NotAnAdministrator
        }
    }
}

/// The id of the request, which its record and the entries of the Operation
/// log it writes carry: set around the routes of the API, read by the one
/// handler that writes an entry.
pub(super) use crate::request_id::RequestId;

impl<S: Send + Sync> FromRequestParts<S> for RequestId {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        parts
            .extensions
            .get::<Self>()
            .cloned()
            .ok_or(ApiError::Internal)
    }
}

/// Who is calling, as the gate leaves it in the request's extensions.
#[derive(Clone)]
pub(crate) enum Identity {
    User(Arc<SignedUser>),
    Setup(Digest),
    /// The route is anyone's: nobody was looked for.
    Anyone,
}

/// The body the gate read, bounded and within its time.
#[derive(Clone)]
pub(crate) struct ReadBody(pub(super) Bytes);

// Smart HTTP passes the gate's already bounded bytes to Git unchanged.
impl<S: Send + Sync> FromRequestParts<S> for ReadBody {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        parts.extensions.remove::<Self>().ok_or(ApiError::Internal)
    }
}

/// The body of a route the gate does not read: taken once by the handler.
#[derive(Clone)]
struct Streamed(Arc<Mutex<Option<Body>>>);

/// The body of a request, taken to be read in pieces ([`BodyBound::Streamed`]).
pub(crate) struct StreamedBody(pub(crate) Body);

impl<S: Send + Sync> FromRequestParts<S> for StreamedBody {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        parts
            .extensions
            .get::<Streamed>()
            .and_then(|streamed| streamed.0.lock().take())
            .map(Self)
            .ok_or(ApiError::Internal)
    }
}

/// Who a method of a route lets in, in the order of strictness: what the
/// contract says of the method, written where the route is registered
/// ([`ApiRoute::get`] and its kin take it) and enforced by the [`gate`], so
/// that no handler is trusted to remember it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Level {
    /// Anyone: no `Authorization` is read, no sign-in asked for. The body
    /// is read as of someone not signed in (64 KiB).
    Anyone,
    /// A signed-in User; the setup credential is refused.
    Users,
    /// A Platform administrator.
    Administrators,
    /// A Platform administrator, or someone with the setup credential.
    SetupOrAdministrators,
}

impl Level {
    /// Whether the method needs a User who is a Platform administrator
    /// (the setup credential aside).
    fn needs_administrator(self) -> bool {
        matches!(self, Self::Administrators | Self::SetupOrAdministrators)
    }

    /// How strict, for the level a method has that the route does not name
    /// (the setup credential is never taken for a method that is not named).
    fn strictness(self) -> u8 {
        match self {
            Self::Anyone => 0,
            Self::Users => 1,
            Self::Administrators | Self::SetupOrAdministrators => 2,
        }
    }
}

/// A [`Level`] as a type, so that the handler registered under it can be
/// checked against it when the program is built ([`Takes`]).
pub(crate) trait Who {
    const LEVEL: Level;
}

/// Anyone may.
pub(crate) struct Anyone;
/// Any signed-in User may.
pub(crate) struct Users;
/// Only a Platform administrator may.
pub(crate) struct Administrators;
/// A Platform administrator, or the setup credential, may.
pub(crate) struct SetupOrAdministrators;

impl Who for Anyone {
    const LEVEL: Level = Level::Anyone;
}
impl Who for Users {
    const LEVEL: Level = Level::Users;
}
impl Who for Administrators {
    const LEVEL: Level = Level::Administrators;
}
impl Who for SetupOrAdministrators {
    const LEVEL: Level = Level::SetupOrAdministrators;
}

/// A handler whose arguments are what [`Who`] `W` is allowed to hand it: one
/// registered for the administrators takes the proof that the gate found
/// one, [`Administrator`], as its first argument, and one for the setup
/// credential takes [`Connecting`]. A handler that does not cannot be
/// registered under that policy (the program does not build), and a handler
/// that takes a proof under a weaker policy is answered `500` by the proof
/// (the gate never wrote it).
pub(crate) trait Takes<W> {}

impl<T> Takes<Anyone> for T {}
impl<T> Takes<Users> for T {}

macro_rules! takes_first {
    ($who:ty, $proof:ty) => {
        impl<M> Takes<$who> for (M, $proof) {}
        impl<M, A> Takes<$who> for (M, $proof, A) {}
        impl<M, A, B> Takes<$who> for (M, $proof, A, B) {}
        impl<M, A, B, C> Takes<$who> for (M, $proof, A, B, C) {}
        impl<M, A, B, C, D> Takes<$who> for (M, $proof, A, B, C, D) {}
        impl<M, A, B, C, D, E> Takes<$who> for (M, $proof, A, B, C, D, E) {}
    };
}
takes_first!(Administrators, Administrator);
takes_first!(SetupOrAdministrators, Connecting);

/// Only an administrator route can receive a proof from the gate.
#[derive(Clone)]
enum Proven {
    Installation(Approval),
    Local(Arc<SignedUser>),
}

/// The state of the gate on one route.
pub(crate) struct Gate<H> {
    host: Arc<H>,
    /// What each method it takes lets in.
    rules: Arc<[(Method, Level)]>,
    /// The methods the route takes ([`crate::route_table::Taking`]), for the
    /// `Allow` of the refusal of any other.
    allowed: Arc<[Method]>,
    /// What every other method lets in: where the refusal of the method
    /// comes after who may.
    others: Level,
    /// How the body is read.
    body: BodyBound,
}

/// How a route's body is read by the gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BodyBound {
    /// Whole, at most 16 MiB when someone is signed in, 64 KiB when not.
    Bundle,
    /// Whole, at most 64 KiB whoever sends it: the requests of "Resources
    /// and Grants in full".
    Small,
    /// Not read by the gate: the handler takes it in pieces ([`Streamed`]),
    /// once it has decided who may (a static file, blackbox/CONTRACT.md,
    /// "Static files: On the platform's API").
    Streamed,
}

impl<H> Clone for Gate<H> {
    fn clone(&self) -> Self {
        Self {
            host: Arc::clone(&self.host),
            rules: Arc::clone(&self.rules),
            allowed: Arc::clone(&self.allowed),
            others: self.others,
            body: self.body,
        }
    }
}

impl<H> Gate<H> {
    fn level_of(&self, method: &Method) -> Level {
        self.rules
            .iter()
            .find(|(taken, _)| taken == method)
            .map_or(self.others, |(_, level)| *level)
    }

    /// Whether the route asks who is calling at all.
    fn reads_identity(&self) -> bool {
        self.others != Level::Anyone || self.rules.iter().any(|(_, l)| *l != Level::Anyone)
    }
}

/// The methods the route takes, as the gate leaves them in the request's
/// extensions.
#[derive(Clone)]
struct Allowed(Arc<[Method]>);

/// A method the route does not take: the refusal, `405` with `Allow`, which
/// a handler of the refusal answers once it has decided what comes before it
/// (the contract orders `404` for an unknown Application first on some
/// paths).
pub(crate) struct WrongMethod(ApiError);

impl WrongMethod {
    /// The refusal.
    pub(crate) fn error(self) -> ApiError {
        self.0
    }
}

impl<S: Send + Sync> FromRequestParts<S> for WrongMethod {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        let allow = parts
            .extensions
            .get::<Allowed>()
            .map(|allowed| Arc::clone(&allowed.0))
            .ok_or(ApiError::Internal)?;
        Ok(Self(ApiError::MethodNotAllowed {
            method: parts.method.clone(),
            allow,
        }))
    }
}

/// The layer of a route: who is calling, then the body, then who may. See
/// the module's text for the order.
pub(crate) async fn gate<H: Callers>(
    State(gate): State<Gate<H>>,
    request: Request,
    next: Next,
) -> Response {
    let (mut parts, body) = request.into_parts();
    let level = gate.level_of(&parts.method);
    let stated = match crate::sign_in::attest(gate.host.sign_in(), &parts) {
        Ok(stated) => stated,
        Err(refusal) => return (*refusal).map(Body::new),
    };
    let identity = if gate.reads_identity() {
        match gate.host.identify(&parts.headers, stated).await {
            Ok(Caller::User(user)) => {
                if let Some(facts) = parts.extensions.get::<Arc<RequestFacts>>() {
                    facts.know_user(user.record().user.id.as_str());
                }
                Identity::User(Arc::new(user))
            }
            Ok(Caller::Setup(digest)) => Identity::Setup(digest),
            Err(refused) => return refused.into_response(),
        }
    } else {
        Identity::Anyone
    };
    // A setup credential is good for one thing only: nothing else is read
    // of a request made with it.
    if matches!(identity, Identity::Setup(_)) && level != Level::SetupOrAdministrators {
        return ApiError::SetupRefused.into_response();
    }
    // Someone not signed in sends a short body, or none.
    let (limit, bound) = match (&identity, gate.body) {
        (Identity::User(_), BodyBound::Bundle | BodyBound::Streamed) => {
            (MAX_BODY_BYTES, Bound::Bundle)
        }
        _ => (MAX_BODY_BYTES_NOT_SIGNED_IN, Bound::Small),
    };
    let bytes = if gate.body == BodyBound::Streamed {
        // Left in the request for the handler, which reads it in pieces.
        parts
            .extensions
            .insert(Streamed(Arc::new(Mutex::new(Some(body)))));
        Bytes::new()
    } else {
        match body::read(body, limit, BODY_READ_TIMEOUT).await {
            Ok(bytes) => bytes,
            Err(ReadFailure::TooLarge | ReadFailure::Unreadable) => {
                return ApiError::TooLarge(bound).into_response();
            }
            Err(ReadFailure::TimedOut) => return ApiError::TimedOut.into_response(),
        }
    };
    // Who may, before anything of the path, the body or the method.
    if level.needs_administrator()
        && let Identity::User(user) = &identity
    {
        let proof = match gate.host.role(user) {
            Role::Approved(approval) => Proven::Installation(approval),
            Role::Local => Proven::Local(Arc::clone(user)),
            Role::NotAnAdministrator => return ApiError::NotAnAdministrator.into_response(),
            Role::NotKnown => {
                return ApiError::Unavailable(Unavailable::AdministratorsUnknown).into_response();
            }
        };
        parts.extensions.insert(proof);
    }
    parts.extensions.insert(identity);
    parts.extensions.insert(ReadBody(bytes));
    parts.extensions.insert(Allowed(Arc::clone(&gate.allowed)));
    next.run(Request::from_parts(parts, Body::empty())).await
}

/// A User signed in. Without one the answer is `401`: a route that takes
/// this has a [`Level`] that lets no one else in, so this is the net.
pub(crate) struct Signed(Arc<SignedUser>);

impl std::ops::Deref for Signed {
    type Target = Record;

    fn deref(&self) -> &Record {
        self.0.record()
    }
}

impl Signed {
    pub(super) fn manager(&self) -> Result<&Manager, ApiError> {
        match &*self.0 {
            SignedUser::Verified(login) => Ok(login),
            SignedUser::Local(_) => Err(ApiError::NotSignedIn),
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Signed {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        match parts.extensions.get::<Identity>() {
            Some(Identity::User(user)) => Ok(Self(Arc::clone(user))),
            _ => Err(ApiError::NotSignedIn),
        }
    }
}

/// A User signed in who is a Platform administrator: the proof that the gate
/// found one, written only when the method's [`Level`] is for them.
pub(crate) struct Administrator(Proven);

impl Administrator {
    pub(super) fn authority(&self) -> Result<&crate::administrators::Approval, ApiError> {
        Ok(self.approval()?.administrator())
    }

    pub(super) fn approval(&self) -> Result<&Approval, ApiError> {
        match &self.0 {
            Proven::Installation(approval) => Ok(approval),
            Proven::Local(_) => Err(ApiError::NotSignedIn),
        }
    }
}

impl std::ops::Deref for Administrator {
    type Target = Record;

    fn deref(&self) -> &Record {
        match &self.0 {
            Proven::Installation(approval) => approval.record(),
            Proven::Local(local) => local.record(),
        }
    }
}

impl<S: Send + Sync> FromRequestParts<S> for Administrator {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        if !matches!(parts.extensions.get::<Identity>(), Some(Identity::User(_))) {
            return Err(ApiError::NotSignedIn);
        }
        parts
            .extensions
            .remove::<Proven>()
            .map(Self)
            .ok_or(ApiError::Internal)
    }
}

/// Who connects OIDC: a Platform administrator, or someone with the setup
/// credential (the only route one reaches).
pub(crate) enum Connecting {
    Setup(Digest),
    Administrator(Administrator),
}

impl<S: Send + Sync> FromRequestParts<S> for Connecting {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, host: &S) -> Result<Self, ApiError> {
        if let Some(Identity::Setup(digest)) = parts.extensions.get::<Identity>() {
            return Ok(Self::Setup(*digest));
        }
        Administrator::from_request_parts(parts, host)
            .await
            .map(Self::Administrator)
    }
}

/// What a body that is read as JSON says of how it should be written, for
/// the answer to one that is not: `{ "issuer": ... }`.
///
/// **Strictness is a property of what implements it.** [`ApiJson`] refuses a
/// member the type does not have only if the type says
/// `#[serde(deny_unknown_fields)]`, and a member given twice only where it
/// is a field of a derived struct (a derive keeps the last of two members of
/// one name of a map). So the type is a struct with that attribute, and has
/// no `BTreeMap` or `HashMap` member (a map is a `UniqueMap`, which refuses a
/// key twice). `blackbox/tests/structure_http.rs` fails on an `impl Sends` for
/// a type that does not.
pub(crate) trait Sends {
    const FORM: &'static str;
}

/// The body of the request, bounded and read, **not parsed**: a handler
/// asks for the `T` with [`ApiJson::read`] when the contract's order has
/// come to it (after who may and what is looked up), so a body that is
/// large or wrong costs nothing to someone who is refused first. There is
/// no way to a `T` that does not go through `read`.
pub(crate) struct ApiJson<T> {
    bytes: Bytes,
    of: std::marker::PhantomData<fn() -> T>,
}

impl<T: DeserializeOwned + Sends> ApiJson<T> {
    /// `bytes` read as a `T`: only an object (never a sequence standing in
    /// for one), each member of the struct once, no member the struct does
    /// not have (what [`Sends`] holds of `T`), whatever the `content-type`
    /// says. A problem is `400` `malformed` and names the member (its path,
    /// as `a.b[2]`) and the place, never a value. The body is JSON whole,
    /// also in a member a nested type ignores (`open::read_traced`).
    pub(crate) fn parse(bytes: &[u8]) -> Result<T, ApiError> {
        let refused = |problem| ApiError::Malformed {
            problem,
            form: T::FORM,
        };
        match crate::open::read_traced::<T>(bytes) {
            Ok(read) => Ok(read),
            Err(TracedError::At(error)) => {
                Err(refused(BodyProblem::of(error.inner(), error.path())))
            }
            // Anything after the object, or a member that is not JSON.
            Err(TracedError::NotJson(_)) => Err(refused(BodyProblem::NotJson)),
        }
    }

    /// The body as a `T`.
    pub(crate) fn read(self) -> Result<T, ApiError> {
        Self::parse(&self.bytes)
    }
}

impl<S: Send + Sync, T: DeserializeOwned + Sends> FromRequestParts<S> for ApiJson<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, _: &S) -> Result<Self, ApiError> {
        let body = parts
            .extensions
            .get::<ReadBody>()
            .ok_or(ApiError::Internal)?;
        Ok(Self {
            bytes: body.0.clone(),
            of: std::marker::PhantomData,
        })
    }
}

/// [`ApiJson`], or nothing when the body is empty or only white space.
pub(crate) struct ApiJsonOrEmpty<T>(ApiJson<T>);

impl<T: DeserializeOwned + Sends> ApiJsonOrEmpty<T> {
    /// The body as a `T`, or `None` when it is empty.
    pub(crate) fn read(self) -> Result<Option<T>, ApiError> {
        if self.0.bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok(None);
        }
        self.0.read().map(Some)
    }
}

impl<S: Send + Sync, T: DeserializeOwned + Sends> FromRequestParts<S> for ApiJsonOrEmpty<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        ApiJson::<T>::from_request_parts(parts, state)
            .await
            .map(Self)
    }
}

/// An object with no member: the body of a request that takes none (an
/// empty body is as good).
#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NoMembers {}

/// A route [`ApiRoute::finish`] made, gated: the only thing [`Routes::register`]
/// takes, so a method router built any other way (`axum::routing::get(h)`)
/// cannot be registered. The field is private to this file.
pub(crate) struct Finished<H>(MethodRouter<Arc<H>>);

impl<H> Finished<H> {
    /// The gated router, for the one place that registers it.
    pub(super) fn router(&self) -> &MethodRouter<Arc<H>> {
        &self.0
    }
}

/// The refusals of the methods a path does not take that come after a lookup
/// (blackbox/CONTRACT.md, "The platform's API"): which lookup is the route's
/// to say, what it does is [`ApiRoute::refusing`]'s, in this file.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Then {
    /// A User who may see the Application: `404` for one that is not there.
    Application,
    /// As [`Then::Application`], and the Version's number is looked at too.
    ApplicationVersion,
    /// A Platform administrator, then `404` for an Application not there.
    ApplicationSwitch,
    /// A Platform administrator, then `404` for an Application or its own
    /// database not there.
    ApplicationHistoryKeys,
    /// `404` for a Resource that is not there.
    Resource,
    /// A Platform administrator, then `404` for a Resource not there.
    ResourceGrants,
}

/// A route of the API, built the one way: for each method it takes, who may
/// ([`Who`]) and the handler, behind the gate that enforces it, and the
/// refusal of every other method, `HEAD` among them, with `Allow`.
/// `routes()` is made of nothing else (`structure_http.rs` holds it), so a
/// route cannot be open, cannot skip the body's bound, and cannot serve `HEAD`
/// through `GET` (axum does when no `HEAD` is given).
///
/// The refusal of a method comes after who is calling and the body, as the
/// contract orders; for a path that is the administrators' (`administrators`)
/// it is the `403` of one who is not that comes first, whatever the method.
pub(crate) struct ApiRoute<H> {
    host: Arc<H>,
    /// The methods the route takes and the refusal of the others: what the
    /// pages' routes are built of too ([`crate::route_table`]).
    taking: Taking<Arc<H>>,
    rules: Vec<(Method, Level)>,
    others: Option<Level>,
    body: BodyBound,
}

impl<H: ApiHost> ApiRoute<H> {
    /// Every method the route does not take is answered, after the lookup
    /// `then` says, with the `405` and its `Allow`.
    pub(crate) fn refusing(self, then: Then) -> Self {
        use super::{applications, resources};
        match then {
            Then::Application => self.on_wrong(applications::standing_then_405::<H>),
            Then::ApplicationVersion => self.on_wrong(applications::version_then_405::<H>),
            Then::ApplicationSwitch => self.on_wrong(applications::switch_then_405::<H>),
            Then::ApplicationHistoryKeys => self.on_wrong(applications::history_keys_then_405::<H>),
            Then::Resource => self.on_wrong(resources::found_then_405::<H>),
            Then::ResourceGrants => self.on_wrong(resources::grants_then_405::<H>),
        }
    }
}

impl<H: Callers> ApiRoute<H> {
    /// A route that takes no method yet.
    pub(crate) fn new(host: &Arc<H>) -> Self {
        Self {
            host: Arc::clone(host),
            // `HEAD` is refused on the API as any other method.
            taking: Taking::new(Head::Refused),
            rules: Vec::new(),
            others: None,
            body: BodyBound::Bundle,
        }
    }

    /// The body is bounded at 64 KiB whoever sends it.
    pub(crate) fn small(mut self) -> Self {
        self.body = BodyBound::Small;
        self
    }

    /// The body is not read by the gate: the handler reads it in pieces
    /// ([`StreamedBody`]), after it has decided who may.
    pub(crate) fn streamed(mut self) -> Self {
        self.body = BodyBound::Streamed;
        self
    }

    /// Every method the route does not take, `HEAD` among them, is answered
    /// by `handler` in place of the plain refusal. Private: the refusals
    /// that come after a lookup are [`Then`], chosen by [`ApiRoute::refusing`],
    /// so no handler that does anything else can stand for the methods a path
    /// does not have.
    fn on_wrong<T: 'static>(mut self, handler: impl Handler<T, Arc<H>>) -> Self {
        self.taking = self.taking.refuse_others(handler);
        self
    }

    /// Every other method is refused `403` first for who is not a Platform
    /// administrator (and the setup credential is refused `401` there).
    pub(crate) fn administrators(mut self) -> Self {
        self.others = Some(Level::Administrators);
        self
    }

    /// A signed-in User may learn that the method is not supported even
    /// when every supported method is an administrator's.
    pub(crate) fn signed_in_others(mut self) -> Self {
        self.others = Some(Level::Users);
        self
    }

    pub(crate) fn get<W: Who, T: Takes<W> + 'static>(
        self,
        who: W,
        handler: impl Handler<T, Arc<H>>,
    ) -> Self {
        self.taking(MethodFilter::GET, Method::GET, who, handler)
    }

    pub(crate) fn post<W: Who, T: Takes<W> + 'static>(
        self,
        who: W,
        handler: impl Handler<T, Arc<H>>,
    ) -> Self {
        self.taking(MethodFilter::POST, Method::POST, who, handler)
    }

    pub(crate) fn put<W: Who, T: Takes<W> + 'static>(
        self,
        who: W,
        handler: impl Handler<T, Arc<H>>,
    ) -> Self {
        self.taking(MethodFilter::PUT, Method::PUT, who, handler)
    }

    pub(crate) fn delete<W: Who, T: Takes<W> + 'static>(
        self,
        who: W,
        handler: impl Handler<T, Arc<H>>,
    ) -> Self {
        self.taking(MethodFilter::DELETE, Method::DELETE, who, handler)
    }

    pub(crate) fn patch<W: Who, T: Takes<W> + 'static>(
        self,
        who: W,
        handler: impl Handler<T, Arc<H>>,
    ) -> Self {
        self.taking(MethodFilter::PATCH, Method::PATCH, who, handler)
    }

    fn taking<W: Who, T: 'static>(
        mut self,
        filter: MethodFilter,
        method: Method,
        _who: W,
        handler: impl Handler<T, Arc<H>>,
    ) -> Self {
        self.taking = self
            .taking
            .take(filter, std::slice::from_ref(&method), handler);
        self.rules.push((method, W::LEVEL));
        self
    }

    /// The level the methods not taken have: the one named, else the least
    /// strict of the methods taken (the setup credential counting as an
    /// administrator: no method that is not taken lets it in).
    fn others(&self) -> Level {
        self.others.unwrap_or_else(|| {
            self.rules
                .iter()
                .map(|(_, level)| match level {
                    Level::SetupOrAdministrators => Level::Administrators,
                    other => *other,
                })
                .min_by_key(|level| level.strictness())
                .unwrap_or(Level::Users)
        })
    }

    /// The route, gated, with every method it does not take refused.
    pub(crate) fn finish(self) -> Finished<H> {
        let others = self.others();
        let taking = if self.taking.refuses_others() {
            self.taking
        } else {
            let refused = move |wrong: WrongMethod| async move { wrong.error() };
            self.taking.refuse_others(refused)
        };
        let state = Gate {
            host: Arc::clone(&self.host),
            others,
            rules: Arc::from(self.rules),
            allowed: Arc::from(taking.methods()),
            body: self.body,
        };
        Finished(
            taking
                .into_router()
                .layer(from_fn_with_state(state, gate::<H>)),
        )
    }

    /// What answers a path the API does not have: after who is calling and
    /// the body, `404`. Not a `MethodRouter`: axum puts an `allow` header on
    /// what one answers, which no `404` has.
    pub(crate) fn unknown_path(
        host: &Arc<H>,
    ) -> impl tower::Service<
        axum::extract::Request,
        Response = Response,
        Error = std::convert::Infallible,
        Future: Send,
    > + Clone
    + use<H> {
        let missing = move || async move { ApiError::NoPath };
        let state = Gate {
            host: Arc::clone(host),
            rules: Arc::from([]),
            allowed: Arc::from([]),
            others: Level::Users,
            body: BodyBound::Bundle,
        };
        Handler::layer(missing, from_fn_with_state(state, gate::<H>)).with_state(Arc::clone(host))
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::body::Body;
    use axum::http::{Request, StatusCode, header};
    use axum::routing::{MethodFilter, on};
    use http_body_util::BodyExt;
    use serde::Deserialize;
    use tower::ServiceExt;

    use super::super::inputs::{AppName, Named};
    use super::*;
    use crate::sign_in::StandInSignIn;
    use crate::tool_credentials::{Presented, SETUP_PREFIX, presented};

    /// The program as the gate needs it: the stand-in sign-in, a tool
    /// credential that signs `tool` in, and `root` as the administrator.
    struct Fake;

    impl Callers for Fake {
        fn sign_in(&self) -> &dyn SignIn {
            &StandInSignIn
        }

        fn identify(
            &self,
            headers: &HeaderMap,
            stated: crate::sign_in::Stated,
        ) -> impl Future<Output = Result<Caller, Unidentified>> + Send {
            let presented = presented(headers);
            async move {
                match presented {
                    Presented::Absent => Caller::stated(stated),
                    Presented::Present(None) => Err(Unidentified::NotSignedIn),
                    Presented::Setup(digest) => Ok(Caller::Setup(digest)),
                    Presented::Present(Some(digest)) => Ok(Caller::scripted_tool(digest)),
                }
            }
        }

        fn is_administrator(&self, user: &User) -> bool {
            user.id == "root"
        }
    }

    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Member {
        name: String,
    }

    impl Sends for Member {
        const FORM: &'static str = r#"{ "name": "<name>" }"#;
    }

    async fn who(signed: Signed) -> String {
        signed.user.id.as_str().to_owned()
    }

    async fn open() -> &'static str {
        "open"
    }

    async fn read_admin(_: Administrator) -> &'static str {
        "read"
    }

    /// Takes the proof of an administrator, wired to a route that proves none.
    async fn weak(_: Administrator) -> &'static str {
        "read"
    }

    async fn put_admin(who: Connecting, body: ApiJson<Member>) -> Result<String, ApiError> {
        let by = match who {
            Connecting::Setup(_) => "setup",
            Connecting::Administrator(_) => "administrator",
        };
        Ok(format!("{by}:{}", body.read()?.name))
    }

    async fn named(body: ApiJson<Member>) -> Result<String, ApiError> {
        Ok(body.read()?.name)
    }

    async fn maybe(body: ApiJsonOrEmpty<NoMembers>) -> Result<&'static str, ApiError> {
        Ok(if body.read()?.is_some() {
            "object"
        } else {
            "empty"
        })
    }

    /// A check that comes before the body is read: the body's problem is
    /// never answered, as it is parsed by `read` only.
    async fn checks_first(_body: ApiJson<Member>) -> Result<String, ApiError> {
        Err(ApiError::StandInSignIn)
    }

    /// Reached without the gate.
    async fn ungated(body: ApiJson<Member>) -> Result<String, ApiError> {
        Ok(body.read()?.name)
    }

    fn router() -> Router {
        let host = Arc::new(Fake);
        let route = || ApiRoute::new(&host);
        Router::new()
            .route("/me", route().get(Users, who).finish().router().clone())
            .route("/open", route().get(Anyone, open).finish().router().clone())
            .route(
                "/admin",
                route()
                    .administrators()
                    .get(Administrators, read_admin)
                    .put(SetupOrAdministrators, put_admin)
                    .finish()
                    .router()
                    .clone(),
            )
            // An administrators' handler under a weaker level: it does not
            // build in `routes()` (`Takes`), and here the proof is the net.
            .route("/weak", route().get(Users, weak).finish().router().clone())
            .route(
                "/named",
                route().post(Users, named).finish().router().clone(),
            )
            .route(
                "/maybe",
                route().post(Users, maybe).finish().router().clone(),
            )
            .route(
                "/checks",
                route().post(Users, checks_first).finish().router().clone(),
            )
            .route("/ungated", on(MethodFilter::POST, ungated))
            .with_state(host)
    }

    struct Answer {
        status: StatusCode,
        headers: HeaderMap,
        text: String,
    }

    async fn send(method: Method, uri: &str, headers: &[(&str, &str)], body: Vec<u8>) -> Answer {
        let mut request = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        let request = request.body(Body::from(body)).expect("a request");
        let response = router().oneshot(request).await.expect("infallible");
        let (parts, body) = response.into_parts();
        let bytes = body.collect().await.expect("a body").to_bytes();
        Answer {
            status: parts.status,
            headers: parts.headers,
            text: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    const ADA: (&str, &str) = ("x-vm-stand-in-user", "ada");
    const ROOT: (&str, &str) = ("x-vm-stand-in-user", "root");

    fn reason(answer: &Answer) -> String {
        answer
            .text
            .split(r#""reason":""#)
            .nth(1)
            .and_then(|rest| rest.split('"').next())
            .unwrap_or_default()
            .to_owned()
    }

    #[tokio::test]
    async fn nobody_signed_in_is_the_plain_401_before_the_body_is_read() {
        let big = vec![0_u8; MAX_BODY_BYTES_NOT_SIGNED_IN + 1];
        for headers in [
            &[][..],
            &[("authorization", "Bearer ")],
            &[("authorization", "Basic abc")],
        ] {
            let answer = send(Method::POST, "/me", headers, big.clone()).await;
            assert_eq!(answer.status, StatusCode::UNAUTHORIZED);
            assert_eq!(answer.text, "Not signed in.\n");
            assert_eq!(
                answer.headers[header::CONTENT_TYPE],
                "text/plain; charset=utf-8"
            );
        }
    }

    #[tokio::test]
    async fn a_signed_in_user_is_who_the_handler_sees_and_a_tool_credential_is_one_too() {
        let answer = send(Method::GET, "/me", &[ADA], Vec::new()).await;
        assert_eq!(
            (answer.status, answer.text.as_str()),
            (StatusCode::OK, "ada")
        );
        let answer = send(
            Method::GET,
            "/me",
            &[ADA, ("authorization", "Bearer vmtc_abc")],
            Vec::new(),
        )
        .await;
        // The `Authorization` header decides alone.
        assert_eq!(
            (answer.status, answer.text.as_str()),
            (StatusCode::OK, "tool")
        );
    }

    #[tokio::test]
    async fn a_malformed_stand_in_is_400_on_every_route_anyones_too() {
        for uri in ["/me", "/open", "/admin"] {
            let answer = send(
                Method::GET,
                uri,
                &[ADA, ("x-vm-stand-in-user", "again")],
                Vec::new(),
            )
            .await;
            assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{uri}");
            assert_eq!(
                answer.text, "Bad request: the sign-in is malformed.\n",
                "{uri}"
            );
        }
    }

    #[tokio::test]
    async fn an_anyones_route_looks_for_nobody() {
        let answer = send(
            Method::GET,
            "/open",
            &[("authorization", "Bearer vmtc_whatever")],
            Vec::new(),
        )
        .await;
        assert_eq!(
            (answer.status, answer.text.as_str()),
            (StatusCode::OK, "open")
        );
    }

    #[tokio::test]
    async fn a_body_past_its_bound_is_413_before_the_method_and_the_right_are_looked_at() {
        // Anyone's, and a signed-in user's on a path that takes none: 64 KiB
        // for anyone, 16 MiB for a User.
        let small = vec![0_u8; MAX_BODY_BYTES_NOT_SIGNED_IN + 1];
        let answer = send(Method::POST, "/open", &[], small).await;
        assert_eq!(answer.status, StatusCode::PAYLOAD_TOO_LARGE);
        assert_eq!(reason(&answer), "too-large");
        assert!(answer.text.contains("64 KiB"), "{}", answer.text);
        let bundle = vec![0_u8; MAX_BODY_BYTES + 1];
        let answer = send(Method::POST, "/admin", &[ADA], bundle).await;
        assert_eq!(
            answer.status,
            StatusCode::PAYLOAD_TOO_LARGE,
            "not 403 nor 405"
        );
        assert!(answer.text.contains("16 MiB"), "{}", answer.text);
        // Exactly the bound is taken.
        let exactly = vec![b' '; MAX_BODY_BYTES_NOT_SIGNED_IN];
        let answer = send(Method::POST, "/open", &[], exactly).await;
        assert_eq!(answer.status, StatusCode::METHOD_NOT_ALLOWED);
    }

    #[tokio::test]
    async fn the_methods_a_route_does_not_take_are_405_with_allow_head_too() {
        for method in [
            Method::POST,
            Method::PUT,
            Method::DELETE,
            Method::PATCH,
            Method::HEAD,
            Method::OPTIONS,
        ] {
            let answer = send(method.clone(), "/me", &[ADA], Vec::new()).await;
            assert_eq!(answer.status, StatusCode::METHOD_NOT_ALLOWED, "{method}");
            assert_eq!(answer.headers[header::ALLOW], "GET", "{method}");
            if method != Method::HEAD {
                assert_eq!(reason(&answer), "method-not-allowed", "{method}");
            }
        }
    }

    #[tokio::test]
    async fn an_administrators_path_refuses_anyone_else_whatever_the_method() {
        for method in [
            Method::GET,
            Method::PUT,
            Method::POST,
            Method::DELETE,
            Method::PATCH,
            Method::HEAD,
        ] {
            let answer = send(method.clone(), "/admin", &[ADA], b"{}".to_vec()).await;
            assert_eq!(answer.status, StatusCode::FORBIDDEN, "{method}");
            if method != Method::HEAD {
                assert_eq!(reason(&answer), "not-an-administrator", "{method}");
            }
        }
        // An administrator is told 405 for the others, and gets the two.
        for method in [Method::POST, Method::DELETE, Method::HEAD] {
            let answer = send(method.clone(), "/admin", &[ROOT], Vec::new()).await;
            assert_eq!(answer.status, StatusCode::METHOD_NOT_ALLOWED, "{method}");
            assert_eq!(answer.headers[header::ALLOW], "GET, PUT", "{method}");
        }
        let answer = send(Method::GET, "/admin", &[ROOT], Vec::new()).await;
        assert_eq!(
            (answer.status, answer.text.as_str()),
            (StatusCode::OK, "read")
        );
        let answer = send(Method::PUT, "/admin", &[ROOT], br#"{"name":"x"}"#.to_vec()).await;
        assert_eq!(answer.text, "administrator:x");
    }

    #[tokio::test]
    async fn a_setup_credential_is_good_for_one_method_of_one_path() {
        let setup = format!("Bearer {SETUP_PREFIX}abc");
        let with = [("authorization", setup.as_str())];
        // Refused before the body is read, on every other path and method.
        let big = vec![0_u8; MAX_BODY_BYTES_NOT_SIGNED_IN + 1];
        for (method, uri) in [
            (Method::GET, "/admin"),
            (Method::POST, "/admin"),
            (Method::GET, "/me"),
            (Method::POST, "/named"),
            (Method::GET, "/nowhere"),
        ] {
            let answer = send(method.clone(), uri, &with, big.clone()).await;
            if uri == "/nowhere" {
                continue;
            }
            assert_eq!(answer.status, StatusCode::UNAUTHORIZED, "{method} {uri}");
            assert_eq!(reason(&answer), "not-signed-in", "{method} {uri}");
            assert!(answer.text.contains("vibe setup"), "{method} {uri}");
        }
        // PUT is taken: no right to be an administrator is asked of it, its
        // body is read as of anyone's (64 KiB), and its problem is the body's.
        let answer = send(Method::PUT, "/admin", &with, br#"{"name":"x"}"#.to_vec()).await;
        assert_eq!(answer.text, "setup:x");
        let answer = send(Method::PUT, "/admin", &with, big).await;
        assert_eq!(answer.status, StatusCode::PAYLOAD_TOO_LARGE);
        let answer = send(Method::PUT, "/admin", &with, b"[]".to_vec()).await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn a_json_body_is_an_object_with_its_members_once_and_no_content_type_is_asked() {
        let ok = send(Method::POST, "/named", &[ADA], br#"{"name":"n"}"#.to_vec()).await;
        assert_eq!((ok.status, ok.text.as_str()), (StatusCode::OK, "n"));
        let typed = send(
            Method::POST,
            "/named",
            &[ADA, ("content-type", "text/plain")],
            br#"{"name":"n"}"#.to_vec(),
        )
        .await;
        assert_eq!(typed.status, StatusCode::OK, "no 415");
        for (body, words) in [
            (&b"[\"n\"]"[..], "it is not a JSON object"),
            (b"\"n\"", "it is not a JSON object"),
            (b"", "it is not JSON"),
            (b"{", "it is not JSON"),
            (b"{\"name\":\"\xff\"}", "it is not JSON"),
            (b"{}", "name is missing"),
            (br#"{"name":"a","name":"b"}"#, "name is given twice"),
            (
                br#"{"name":"a","other":1}"#,
                "other is not a member this takes",
            ),
        ] {
            let answer = send(Method::POST, "/named", &[ADA], body.to_vec()).await;
            assert_eq!(
                answer.status,
                StatusCode::BAD_REQUEST,
                "{}",
                String::from_utf8_lossy(body)
            );
            assert_eq!(reason(&answer), "malformed");
            assert!(answer.text.contains(words), "{words}: {}", answer.text);
            assert!(
                answer.text.contains(r#"send { \"name\": \"<name>\" }"#),
                "{}",
                answer.text
            );
        }
        let wrong = send(Method::POST, "/named", &[ADA], br#"{"name":7}"#.to_vec()).await;
        assert_eq!(wrong.status, StatusCode::BAD_REQUEST);
        assert!(wrong.text.contains("line 1, column"), "{}", wrong.text);
    }

    #[tokio::test]
    async fn no_message_about_a_body_repeats_a_value_of_it() {
        for body in [
            r#"{"name":["secret-value-1"]}"#,
            r#"{"name":{"secret":"secret-value-2"}}"#,
            r#"{"name":"a","secret-value-3":"b"}"#.replace("secret-value-3", "k").as_str(),
            r#""secret-value-4""#,
            r#"{"name":secret-value-5}"#,
            r#"{"name":true,"x":"secret-value-6"}"#,
        ] {
            let answer = send(Method::POST, "/named", &[ADA], body.as_bytes().to_vec()).await;
            assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{body}");
            assert!(!answer.text.contains("secret"), "{body}: {}", answer.text);
        }
    }

    #[tokio::test]
    async fn an_empty_body_is_taken_where_the_path_takes_none_and_an_object_with_a_member_is_not() {
        for (body, expected) in [
            ("", "empty"),
            (" \n\t", "empty"),
            ("{}", "object"),
            (" { } ", "object"),
        ] {
            let answer = send(Method::POST, "/maybe", &[ADA], body.as_bytes().to_vec()).await;
            assert_eq!(answer.text, expected, "{body:?}");
        }
        for body in [r#"{"a":1}"#, "[]", "null", "{"] {
            let answer = send(Method::POST, "/maybe", &[ADA], body.as_bytes().to_vec()).await;
            assert_eq!(answer.status, StatusCode::BAD_REQUEST, "{body}");
        }
    }

    #[tokio::test]
    async fn a_body_is_parsed_only_when_the_handler_reads_it() {
        // The handler refuses before reading: the body's problem is never
        // met, and the handler cannot have the member without `read`.
        let answer = send(Method::POST, "/checks", &[ADA], b"[".to_vec()).await;
        assert_eq!(answer.status, StatusCode::CONFLICT);
        assert_eq!(reason(&answer), "stand-in-sign-in");
        let answer = send(Method::POST, "/named", &[ADA], b"[".to_vec()).await;
        assert_eq!(answer.status, StatusCode::BAD_REQUEST);
    }

    /// A body whose nested type ignores a member it does not name: that
    /// member must still be JSON (a number past a float, bytes that are no
    /// UTF-8, a lone surrogate, nesting past `serde_json`'s limit are refused as
    /// `malformed`, not JSON), and JSON there is taken.
    #[test]
    fn a_member_a_nested_type_ignores_is_held_to_json() {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Outer {
            #[expect(dead_code, reason = "read only to be judged")]
            inner: Inner,
        }
        #[derive(Deserialize)]
        struct Inner {
            #[expect(dead_code, reason = "read only to be judged")]
            name: String,
        }
        impl Sends for Outer {
            const FORM: &'static str = r#"{ "inner": { "name": "<name>" } }"#;
        }
        let with = |inner: &[u8]| {
            let mut body = br#"{"inner":{"name":"a","x":"#.to_vec();
            body.extend_from_slice(inner);
            body.extend_from_slice(b"}}");
            body
        };
        let mut deep = vec![b'['; 200];
        deep.extend(vec![b']'; 200]);
        for inner in [
            b"1e400".to_vec(),
            b"\"\xff\"".to_vec(),
            br#""\ud800""#.to_vec(),
            deep,
        ] {
            let read = ApiJson::<Outer>::parse(&with(&inner));
            assert!(
                matches!(
                    read,
                    Err(ApiError::Malformed {
                        problem: BodyProblem::NotJson,
                        ..
                    })
                ),
                "{}",
                String::from_utf8_lossy(&inner)
            );
        }
        assert!(ApiJson::<Outer>::parse(&with(b"[1e300,{\"y\":null}]")).is_ok());
        // What the type itself refuses keeps its words.
        assert!(matches!(
            ApiJson::<Member>::parse(br#"{"name":"a","x":1e400}"#),
            Err(ApiError::Malformed {
                problem: BodyProblem::Unknown(_),
                ..
            })
        ));
    }

    #[tokio::test]
    async fn a_proof_under_a_weaker_level_is_a_500_never_a_guess() {
        let answer = send(Method::GET, "/weak", &[ROOT], Vec::new()).await;
        assert_eq!(answer.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(reason(&answer), "internal");
    }

    #[tokio::test]
    async fn a_route_without_its_gate_is_a_500_never_a_guess() {
        let answer = send(
            Method::POST,
            "/ungated",
            &[ADA],
            br#"{"name":"n"}"#.to_vec(),
        )
        .await;
        assert_eq!(answer.status, StatusCode::INTERNAL_SERVER_ERROR);
        assert_eq!(reason(&answer), "internal");
    }

    #[tokio::test]
    async fn the_gate_tells_the_record_who_asked_even_when_the_request_is_refused_later() {
        let facts = Arc::new(RequestFacts::default());
        let mut request = Request::builder()
            .method(Method::POST)
            .uri("/admin")
            .header(ADA.0, ADA.1)
            .body(Body::empty())
            .expect("a request");
        request.extensions_mut().insert(Arc::clone(&facts));
        let response = router().oneshot(request).await.expect("infallible");
        assert_eq!(response.status(), StatusCode::FORBIDDEN);
        assert_eq!(facts.user(), Some("ada"));
        // Refused before anyone is known: nobody.
        let facts = Arc::new(RequestFacts::default());
        let mut request = Request::builder()
            .uri("/me")
            .body(Body::empty())
            .expect("a request");
        request.extensions_mut().insert(Arc::clone(&facts));
        let response = router().oneshot(request).await.expect("infallible");
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        assert_eq!(facts.user(), None);
    }

    #[tokio::test]
    async fn under_an_applications_path_the_lookup_can_come_before_the_405() {
        // The refusal of a method is a handler like any: one that looks the
        // Application up first answers `404` before `405`, as the contract
        // orders (the Applications family, a later batch, does this).
        async fn lookup_then_refuse(Named(name): Named<AppName>, method: Method) -> ApiError {
            if name.0.as_str() == "known" {
                ApiError::MethodNotAllowed {
                    method,
                    allow: Arc::from([Method::GET]),
                }
            } else {
                ApiError::NoApplication
            }
        }
        let host = Arc::new(Fake);
        let route = ApiRoute::new(&host)
            .get(Users, open)
            .on_wrong(lookup_then_refuse)
            .finish();
        let router = Router::new()
            .route("/apps/{name}", route.router().clone())
            .with_state(host);
        for (uri, expected) in [
            ("/apps/known", 405),
            ("/apps/unknown", 404),
            ("/apps/Known", 404),
        ] {
            let request = Request::builder()
                .method(Method::DELETE)
                .uri(uri)
                .header(ADA.0, ADA.1)
                .body(Body::empty())
                .expect("a request");
            let response = router.clone().oneshot(request).await.expect("infallible");
            assert_eq!(response.status().as_u16(), expected, "{uri}");
        }
    }
}
