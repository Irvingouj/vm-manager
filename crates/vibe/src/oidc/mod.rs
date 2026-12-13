//! OIDC sign-in and per-subdomain sessions (blackbox/CONTRACT.md, "Sign-in
//! and sessions"; ADR 0011): the platform is the relying party, sessions
//! live in the platform database, and a browser holds opaque cookies, one
//! for the sign-in address (`auth.<domain>`) and one for each
//! Application's address, none valid anywhere else.
//!
//! The way through, as Ingress and the routes of [`routes`] drive it (the
//! sign-in address's paths are registered once, there):
//!
//! 1. [`Oidc::not_signed_in`]: a page of an Application without a session
//!    there is sent to the sign-in address, with a `state` held in a
//!    cookie of the Application's address; anything else is `401`.
//! 2. `/sign-in` ([`routes::routes`]): with a platform session, a
//!    one-time code for the Application; without, the provider's
//!    authorization endpoint (code flow, PKCE `S256`, `state`, `nonce`),
//!    the sign-in under way sealed into the `state` ([`under_way`]): the
//!    platform keeps nothing of it.
//! 3. `/callback`: the code exchanged, the ID token checked ([`token`]),
//!    the User's record and a platform session made ([`sessions`]), then
//!    on as in 2.
//! 4. [`Oidc::session_step`], `<application address>/_vm/session`: the
//!    one-time code used up, the Application's session cookie set.
//!
//! The Dashboard (`dashboard.<domain>`, crate::dashboard) is signed in to
//! the same way, with `dashboard` where an Application's name is
//! ([`signs_in_to`]); its session is an Application session of that name.
//!
//! Then [`Oidc::user_of`] gives each request with an Application's cookie
//! its User, the session renewed first when it is due.
//!
//! OIDC is a connection kept in the platform database ([`connection`]),
//! put in use when it is made and at start: every request takes the one in
//! use when it begins. The tool signs in through the browser at `/tool`
//! ([`tool`]), with an authorization of its own.
//!
//! The parts: [`crate::credentials::key`] (the installation's key), [`connection`] (the
//! connection and its settings, [`settings`]), [`crate::credentials::secret`] (values that
//! never print), [`http`] and [`provider`] (the calls to the identity
//! provider, bounded), [`token`], [`crate::credentials::seal`] (what is kept secret, at rest
//! and in `state`), [`under_way`], [`sessions`], [`tool`], [`pages`].

pub mod connection;
pub mod directory;
pub mod http;
pub mod pages;
pub mod path;
pub mod provider;
pub mod routes;
#[cfg(test)]
mod routes_tests;
pub mod sessions;
pub mod settings;
pub mod token;
pub mod tool;
pub mod under_way;

use std::sync::Arc;

use crate::administrators::Administrators;
use crate::resources::Resources;
use sessions::PendingLists;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::header::{ACCEPT, HeaderValue};
use hyper::http::request::Parts;
use hyper::{Method, Response, StatusCode};
use url::{Url, form_urlencoded};

use crate::cookies;
use crate::credentials::key::{InstallationKey, KeyProblem};
use crate::credentials::seal::{Sealer, Use};
use crate::credentials::secret::{Secret, digest, looks_random, s256, same};
use crate::origin::{AUTH_NAME, DASHBOARD_NAME, Public, Scheme};
use crate::platform_db::PlatformDatabase;
use crate::registry::{ApplicationName, Registry};
use crate::tool_credentials::ToolCredentials;
use connection::{Connected, Live, Pinned};
use directory::{Asked, Stopped, Told};
use provider::{Configuration, Problem, Tokens};
use sessions::{Current, Outcome, Sessions, log_database};
use under_way::{Begun, MAX_NEXT, MAX_STEP_ONE_STATE, NotTaken, Opened, States};

/// How long the cookie of a sign-in under way lives.
pub const SIGN_IN_COOKIE_LIFETIME: Duration = Duration::from_secs(600);

/// The longest `next`, `state` or `application` taken, in bytes.
const MAX_PARAMETER_BYTES: usize = 4096;

type Answer = Response<Full<Bytes>>;

/// OIDC sign-in, put together: what the program holds with an
/// installation's key, connected or not.
pub struct Oidc {
    read_back: crate::read_back::ReadBack,
    /// The connection in use, if any.
    live: Arc<Live>,
    sessions: Sessions,
    states: States,
    /// Seals the connection's client secret at rest.
    client_secrets: Sealer,
    database: Arc<PlatformDatabase>,
    /// Where a sign-in of the tool makes its credential.
    credentials: Arc<ToolCredentials>,
    registry: Arc<Registry>,
    /// The administrators' list: a connection adds to it.
    administrators: Arc<Administrators>,
    domain: Arc<str>,
    public: Public,
    /// How long a session lives from its sign-in.
    lifetime: Duration,
}

/// What `Oidc::new` is made with besides the key.
pub struct OidcParts {
    pub database: Arc<PlatformDatabase>,
    pub credentials: Arc<ToolCredentials>,
    pub registry: Arc<Registry>,
    /// The administrators' list.
    pub administrators: Arc<Administrators>,
    /// The Resources, whose Grants a sign-in may bind a pending address of.
    pub resources: Arc<Resources>,
    pub domain: Arc<str>,
    pub public: Public,
    /// How long the Groups read are used before the provider is asked
    /// again (`--session-renewal`).
    pub renewal: Duration,
    /// How long a session lives (`--session-lifetime`).
    pub lifetime: Duration,
}

/// A parameter of an address as it was read. One over
/// [`MAX_PARAMETER_BYTES`] is `TooLong` and its text is dropped: it is a
/// state of its own, so that no check reads it as "not given" by
/// accident (each use through [`Given`] says what it means there).
#[derive(Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(from = "String")]
enum Param {
    Short(String),
    TooLong,
}

impl From<String> for Param {
    fn from(text: String) -> Self {
        if text.len() > MAX_PARAMETER_BYTES {
            Self::TooLong
        } else {
            Self::Short(text)
        }
    }
}

/// What a parameter is, for a check to match on.
#[derive(Debug, PartialEq, Eq)]
enum Given<'a> {
    Absent,
    Short(&'a str),
    TooLong,
}

fn given(value: &Option<Param>) -> Given<'_> {
    match value {
        None => Given::Absent,
        Some(Param::Short(text)) => Given::Short(text),
        Some(Param::TooLong) => Given::TooLong,
    }
}

/// What the address of `/sign-in` holds. Over-long means: `application`
/// and `state` are refused (a 400 page, as an absent one is); `next` is
/// `/` (as an absent one is).
#[derive(Debug, serde::Deserialize)]
pub(crate) struct SignInParams {
    application: Option<Param>,
    next: Option<Param>,
    state: Option<Param>,
}

/// What the address of `/callback` holds. Over-long means: `state` is
/// refused (400, as an absent one is); `iss` is `OtherProvider` (an absent
/// one is not checked); `error` is the provider's refusal (`NotSignedIn`;
/// an absent one lets the code be used); `code` is `NoCode`, as absent.
#[derive(Debug, serde::Deserialize)]
pub(crate) struct CallbackParams {
    code: Option<Param>,
    state: Option<Param>,
    error: Option<Param>,
    iss: Option<Param>,
}

/// What the address of an Application's `/_vm/session` holds. Over-long
/// means: `code` is refused and `state` is no match for the cookie (both
/// as absent ones are); `next` is `/` (as absent).
#[derive(Debug, serde::Deserialize)]
pub(crate) struct SessionParams {
    code: Option<Param>,
    state: Option<Param>,
    next: Option<Param>,
}

/// A `next` as the pages take it: over-long or absent, it is `/`.
fn next_of(next: &Option<Param>) -> String {
    match given(next) {
        Given::Short(next) => path_only(Some(next)),
        Given::Absent | Given::TooLong => path_only(None),
    }
}

/// What came back at `/callback` as far as the address says: the code to
/// exchange, or why it is not taken. `iss` is checked first (the
/// mix-up check), then the provider's own `error`, then the `code`.
fn read_return<'q>(query: &'q CallbackParams, issuer: &str) -> Result<&'q str, ExchangeProblem> {
    match given(&query.iss) {
        Given::Absent => {}
        Given::Short(iss) if iss == issuer => {}
        Given::Short(_) | Given::TooLong => return Err(ExchangeProblem::OtherProvider),
    }
    match given(&query.error) {
        Given::Absent => {}
        Given::Short(error) => {
            return Err(ExchangeProblem::NotSignedIn {
                shown: provider_error(error),
            });
        }
        Given::TooLong => {
            return Err(ExchangeProblem::NotSignedIn {
                shown: provider_error(""),
            });
        }
    }
    match given(&query.code) {
        Given::Short(code) if !code.is_empty() => Ok(code),
        _ => Err(ExchangeProblem::NoCode),
    }
}

/// `next` as the platform takes it: a path of one leading `/` (not `//`
/// nor `/\`), no control bytes; else `/`. Bytes a `Location` cannot hold
/// as they are (a space, anything not ASCII) are percent-encoded.
pub fn path_only(next: Option<&str>) -> String {
    let Some(next) = next else {
        return "/".to_owned();
    };
    let fine = next.starts_with('/')
        && !next.starts_with("//")
        && !next.starts_with("/\\")
        && !next.bytes().any(|b| b.is_ascii_control());
    if !fine {
        return "/".to_owned();
    }
    let mut out = String::with_capacity(next.len());
    for byte in next.bytes() {
        if byte.is_ascii_graphic() && !b"\"<>`".contains(&byte) {
            out.push(char::from(byte));
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

/// Whether a session can be had at the address of `name`: an Application's
/// name (one could have), or the Dashboard's (crate::dashboard), which is
/// signed in to exactly as an Application is.
pub fn signs_in_to(name: &str) -> Option<ApplicationName> {
    if name == DASHBOARD_NAME {
        ApplicationName::shaped(name).ok()
    } else {
        ApplicationName::new(name).ok()
    }
}

/// A session checked with the cookie for one Application. Looking up
/// a stored session for a Job cannot produce this evidence.
pub(crate) struct Browser {
    application: ApplicationName,
    session: i64,
    user: crate::user::User,
}

pub(crate) struct BrowserSession {
    pub session: i64,
    pub user: crate::user::User,
}

impl Browser {
    pub(crate) fn application(&self) -> &ApplicationName {
        &self.application
    }

    pub(crate) fn user(&self) -> &crate::user::User {
        &self.user
    }

    pub(crate) fn into_session(self) -> BrowserSession {
        BrowserSession {
            session: self.session,
            user: self.user,
        }
    }
}

pub(crate) enum BrowserSignIn {
    Signed(Browser),
    None,
    Unavailable,
}

/// Whether a request asks for a page: a `GET` or `HEAD` whose `Accept` has
/// `text/html`.
pub fn asks_for_a_page(parts: &Parts) -> bool {
    (parts.method == Method::GET || parts.method == Method::HEAD)
        && parts.headers.get_all(ACCEPT).iter().any(|a| {
            a.as_bytes()
                .to_ascii_lowercase()
                .windows(9)
                .any(|w| w == b"text/html")
        })
}

impl Oidc {
    /// Not connected yet: [`Oidc::take_stored`] or [`Oidc::connect`]
    /// connects it. The error is a message for the operator.
    pub fn new(key: &InstallationKey, with: OidcParts) -> Result<Self, KeyProblem> {
        let live = Arc::new(Live::default());
        let sessions = Sessions::new(
            Arc::clone(&with.database),
            Arc::clone(&live),
            Arc::new(PendingLists {
                administrators: Arc::clone(&with.administrators),
                resources: Arc::clone(&with.resources),
                registry: Arc::clone(&with.registry),
            }),
            Sealer::new(key, Use::RefreshTokens)?,
            with.renewal,
            with.lifetime,
        );
        Ok(Self {
            read_back: crate::read_back::ReadBack::default(),
            live,
            sessions,
            states: States::new(key)?,
            client_secrets: Sealer::new(key, Use::ClientSecret)?,
            database: with.database,
            credentials: with.credentials,
            registry: with.registry,
            administrators: with.administrators,
            domain: with.domain,
            public: with.public,
            lifetime: with.lifetime,
        })
    }

    /// The connection in use, if any.
    pub fn connected(&self) -> Option<Arc<Connected>> {
        self.live.get()
    }

    /// During recovery keep handling OIDC traffic here, even if the lost
    /// write was the installation's first connection.
    pub(crate) fn uses_oidc(&self) -> bool {
        self.status() != connection::Status::NotConfigured
    }

    pub(crate) fn status(&self) -> connection::Status {
        self.live.status()
    }

    /// The renewal of a tool credential from a sign-in, found due.
    pub async fn renew_tool(&self, digest: [u8; 32]) -> Outcome {
        self.sessions.renew_tool(digest).await
    }

    pub(crate) async fn job_session(
        &self,
        id: i64,
    ) -> Result<Current, crate::platform_db::DbError> {
        if self.status().recovering() {
            return Ok(Current::Unavailable);
        }
        let found = self.sessions.by_id(id).await?;
        Ok(self.sessions.current(Ok(found)).await)
    }

    fn scheme(&self) -> Scheme {
        self.public.scheme()
    }

    fn auth_origin(&self, port: Option<u16>) -> String {
        self.public
            .origin(&format!("{AUTH_NAME}.{}", self.domain), port)
    }

    fn app_origin(&self, application: &ApplicationName, port: Option<u16>) -> String {
        self.public
            .origin(&format!("{application}.{}", self.domain), port)
    }

    fn callback(&self, port: Option<u16>) -> String {
        format!(
            "{}{}",
            self.auth_origin(port),
            path::OidcPattern::Callback.word()
        )
    }

    fn session_cookie(&self, value: &Secret) -> Option<HeaderValue> {
        cookies::set_cookie(
            cookies::session_name(self.scheme()),
            value.expose(),
            self.lifetime,
            self.scheme(),
        )
    }

    /// The value of this browser's cookie of the sign-in address, kept when
    /// it is one the platform made, else a new one; `None` when the
    /// operating system gives no randomness.
    fn browser_value(&self, parts: &Parts) -> Option<String> {
        let kept = cookies::find(&parts.headers, cookies::sign_in_name(self.scheme()))
            .filter(|v| looks_random(v))
            .map(str::to_owned);
        // Owned: the value is written into the cookie and hashed; once a
        // sign-in, 43 bytes.
        match kept {
            Some(browser) => Some(browser),
            None => Secret::random().map(|b| b.expose().to_owned()),
        }
    }

    /// The provider's authorization endpoint for a sign-in begun so.
    fn authorization(
        &self,
        connected: &Connected,
        configuration: &Configuration,
        begun: &Begun,
        port: Option<u16>,
    ) -> Url {
        // Copied: the kept configuration's address, with this sign-in's
        // query added; once a sign-in.
        let mut authorization = configuration.authorization_endpoint.clone();
        authorization
            .query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &connected.settings.client_id)
            .append_pair("redirect_uri", &self.callback(port))
            .append_pair("scope", &connected.settings.scope())
            .append_pair("state", begun.state.expose())
            .append_pair("nonce", begun.nonce.expose())
            .append_pair("code_challenge", &s256(&begun.verifier))
            .append_pair("code_challenge_method", "S256");
        authorization
    }

    fn sign_in_cookie(&self, value: &str, max_age: Duration) -> Option<HeaderValue> {
        cookies::set_cookie(
            cookies::sign_in_name(self.scheme()),
            value,
            max_age,
            self.scheme(),
        )
    }

    /// The User of a request with this Application's cookie.
    pub async fn user_of(&self, parts: &Parts, application: &ApplicationName) -> Current {
        let Some(value) = cookies::find(&parts.headers, cookies::session_name(self.scheme()))
        else {
            return Current::None;
        };
        let found = self.sessions.application(&digest(value), application).await;
        self.sessions.current(found).await
    }

    pub(crate) async fn browser(
        &self,
        parts: &Parts,
        application: ApplicationName,
    ) -> BrowserSignIn {
        if self.status().recovering() {
            return BrowserSignIn::Unavailable;
        }
        match self.user_of(parts, &application).await {
            Current::User { user, session } => BrowserSignIn::Signed(Browser {
                application,
                session,
                user,
            }),
            Current::None => BrowserSignIn::None,
            Current::Unavailable => BrowserSignIn::Unavailable,
        }
    }

    /// Step 1: a request to an Application without a session there. A
    /// page of a name an Application could have is sent to the sign-in
    /// address; anything else is `401`.
    pub fn not_signed_in(
        &self,
        parts: &Parts,
        application: Option<&str>,
        port: Option<u16>,
    ) -> Option<Answer> {
        let application = signs_in_to(application?)?;
        if !asks_for_a_page(parts) {
            return None;
        }
        // A sign-in already begun in this browser keeps its value, so
        // that two pages of one Application signing in at once both land.
        let kept = cookies::find(&parts.headers, cookies::sign_in_name(self.scheme()))
            .filter(|v| looks_random(v))
            .map(str::to_owned);
        // Owned: the value is written into the address and the cookie;
        // once a request, 43 bytes.
        let state = match kept {
            Some(state) => state,
            None => match Secret::random() {
                Some(state) => state.expose().to_owned(),
                None => return Some(pages::unavailable(&self.domain, None)),
            },
        };
        let next = parts.uri.path_and_query().map_or("/", |p| p.as_str());
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair("application", application.as_str())
            .append_pair("next", next)
            .append_pair("state", &state)
            .finish();
        let location = format!(
            "{}{}?{query}",
            self.auth_origin(port),
            path::OidcPattern::SignIn.word()
        );
        let cookie = self.sign_in_cookie(&state, SIGN_IN_COOKIE_LIFETIME);
        Some(pages::redirect(&location, cookie.into_iter().collect()))
    }

    /// The platform session of this browser, renewed when due.
    async fn platform_session(&self, parts: &Parts) -> Current {
        let Some(value) = cookies::find(&parts.headers, cookies::session_name(self.scheme()))
        else {
            return Current::None;
        };
        let found = self.sessions.platform(&digest(value)).await;
        self.sessions.current(found).await
    }

    /// Step 2.
    async fn sign_in(
        &self,
        connected: &Connected,
        parts: &Parts,
        port: Option<u16>,
        query: SignInParams,
    ) -> Answer {
        let application = match given(&query.application) {
            Given::Short(application) if let Some(target) = signs_in_to(application) => target,
            Given::Short(_) | Given::Absent | Given::TooLong => {
                return pages::failed(
                    &self.domain,
                    StatusCode::BAD_REQUEST,
                    "The address names no Application that could exist.",
                    None,
                );
            }
        };
        let next = next_of(&query.next);
        let again = format!("{}{next}", self.app_origin(&application, port));
        let again = Some(again.as_str());
        let state = match given(&query.state) {
            Given::Short(s)
                if !s.is_empty()
                    && s.len() <= MAX_STEP_ONE_STATE
                    && !s.chars().any(char::is_control) =>
            {
                s
            }
            Given::Short(_) | Given::Absent | Given::TooLong => {
                return pages::failed(
                    &self.domain,
                    StatusCode::BAD_REQUEST,
                    "The address does not say which sign-in this is, or says it in more than 128 bytes.",
                    again,
                );
            }
        };
        match self.platform_session(parts).await {
            Current::User { session, .. } => {
                return self
                    .to_application(session, &application, &next, state, port, Vec::new())
                    .await;
            }
            Current::Unavailable => return pages::unavailable(&self.domain, again),
            Current::None => {}
        }
        let configuration = match connected.provider.configuration(None).await {
            Ok(configuration) => configuration,
            Err(problem) => {
                return pages::failed(
                    &self.domain,
                    StatusCode::BAD_GATEWAY,
                    &format!(
                        "The company's sign-in could not be used: {}.",
                        problem.reason()
                    ),
                    again,
                );
            }
        };
        let Some(browser) = self.browser_value(parts) else {
            return pages::unavailable(&self.domain, again);
        };
        // Through the provider, a long `next` is `/`: the `state` carries
        // it, and some providers cut a long `state`.
        let next = if next.len() > MAX_NEXT {
            "/".to_owned()
        } else {
            next
        };
        let Some(begun) = self
            .states
            .begin(&digest(&browser), state, &application, &next)
        else {
            return pages::unavailable(&self.domain, again);
        };
        let authorization = self.authorization(connected, &configuration, &begun, port);
        let cookie = self.sign_in_cookie(&browser, SIGN_IN_COOKIE_LIFETIME);
        pages::redirect(authorization.as_str(), cookie.into_iter().collect())
    }

    /// Step 2 with a platform session: a one-time code for a known
    /// Application, sent to its `/_vm/session`; `404` for an unknown one.
    async fn to_application(
        &self,
        session: i64,
        application: &ApplicationName,
        next: &str,
        state: &str,
        port: Option<u16>,
        cookies: Vec<HeaderValue>,
    ) -> Answer {
        let again = format!("{}{next}", self.app_origin(application, port));
        let again = Some(again.as_str());
        if application.as_str() != DASHBOARD_NAME && !self.registry.may_serve(application) {
            let mut answer = pages::no_application(&self.domain, application.as_str());
            for cookie in cookies {
                answer
                    .headers_mut()
                    .append(hyper::header::SET_COOKIE, cookie);
            }
            return answer;
        }
        let Some(code) = Secret::random() else {
            return pages::unavailable(&self.domain, again);
        };
        if let Err(error) = self
            .sessions
            .make_code(session, application, &code.digest(), &digest(state))
            .await
        {
            log_database(&error);
            return pages::unavailable(&self.domain, again);
        }
        let query = form_urlencoded::Serializer::new(String::new())
            .append_pair("code", code.expose())
            .append_pair("state", state)
            .append_pair("next", next)
            .finish();
        let location = format!(
            "{}{}?{query}",
            self.app_origin(application, port),
            path::OidcPattern::Session.word()
        );
        pages::redirect(&location, cookies)
    }

    /// Step 3, for the sign-in of an Application or of the tool.
    async fn callback_step(
        &self,
        pin: &Pinned,
        parts: &Parts,
        port: Option<u16>,
        query: CallbackParams,
    ) -> Answer {
        let connected = pin.connection();
        // Until the `state` opens, it is not known which Application the
        // sign-in was for: these pages link nowhere.
        let Given::Short(state) = given(&query.state) else {
            // Absent or over-long: it names no sign-in.
            return pages::failed(
                &self.domain,
                StatusCode::BAD_REQUEST,
                "The sign-in came back without saying which sign-in it was.",
                None,
            );
        };
        let browser =
            cookies::find(&parts.headers, cookies::sign_in_name(self.scheme())).map(digest);
        let opened = match self.states.open(state, browser.as_ref()) {
            Ok(opened) => opened,
            Err(NotTaken::Unreadable) => {
                return pages::failed(
                    &self.domain,
                    StatusCode::BAD_REQUEST,
                    "This browser did not start this sign-in.",
                    None,
                );
            }
            Err(NotTaken::NoClock) => {
                // The platform's own failing, as `begin` answers it.
                return pages::unavailable(&self.domain, None);
            }
            Err(NotTaken::TooOld) => {
                return pages::failed(
                    &self.domain,
                    StatusCode::BAD_REQUEST,
                    "The sign-in took more than 10 minutes.",
                    None,
                );
            }
        };
        let pending = match opened {
            Opened::Application(pending) => pending,
            Opened::Tool(tool) => {
                // The `state` opened with it, so it is there.
                let Some(browser) = browser else {
                    return pages::tool_over(&self.domain);
                };
                return match self
                    .exchanged(connected, &query, &tool.verifier(), &tool.nonce(), port)
                    .await
                {
                    Ok(tokens) => self.tool_awaiting(pin, &tool, &browser, &tokens).await,
                    Err(problem) => {
                        pages::tool_failed(&self.domain, problem.status(), &problem.to_string())
                    }
                };
            }
        };
        let again = format!(
            "{}{}",
            self.app_origin(&pending.application, port),
            pending.next
        );
        let again = Some(again.as_str());
        let tokens = match self
            .exchanged(
                connected,
                &query,
                &pending.verifier(),
                &pending.nonce(),
                port,
            )
            .await
        {
            Ok(tokens) => tokens,
            Err(problem) => {
                return pages::failed(&self.domain, problem.status(), &problem.to_string(), again);
            }
        };
        let Some(value) = Secret::random() else {
            return pages::unavailable(&self.domain, again);
        };
        let session = match self
            .sessions
            .begin(
                pin,
                &value.digest(),
                &tokens.claims,
                &tokens.told,
                tokens.refresh_token.as_ref(),
            )
            .await
        {
            Ok(session) => session,
            Err(error) => {
                log_database(&error);
                return pages::unavailable(&self.domain, again);
            }
        };
        let cookies: Vec<HeaderValue> = self.session_cookie(&value).into_iter().collect();
        self.to_application(
            session,
            &pending.application,
            &pending.next,
            &pending.state,
            port,
            cookies,
        )
        .await
    }

    /// What came back at `/callback`, its code exchanged and the ID token
    /// checked; else the status and the words of the page that says why.
    async fn exchanged(
        &self,
        connected: &Connected,
        query: &CallbackParams,
        verifier: &Secret,
        nonce: &Secret,
        port: Option<u16>,
    ) -> Result<Tokens, ExchangeProblem> {
        let code = read_return(query, &connected.settings.issuer)?;
        // Held as a secret from here; once a sign-in.
        let code = Secret::from_text(code.to_owned());
        let exchanged = connected
            .provider
            .exchange(&code, verifier, &self.callback(port), nonce)
            .await;
        let mut tokens = match exchanged {
            Ok(tokens) => tokens,
            Err(Problem::Unanswered(why)) => return Err(ExchangeProblem::Unanswered { why }),
            Err(Problem::NoIdToken) => return Err(ExchangeProblem::NoIdToken),
            Err(Problem::Refused) => return Err(ExchangeProblem::CodeRefused),
            Err(Problem::Invalid(why)) => return Err(ExchangeProblem::Invalid { why }),
        };
        // Where the person's Groups were read from the token until now:
        // the directory, when the connection asks one.
        let asked = match &connected.directory {
            Some(directory) => {
                directory
                    .ask(
                        &tokens.claims,
                        tokens.access_token.as_ref(),
                        directory::deadline(),
                    )
                    .await
            }
            None => Asked::NotAsked,
        };
        tokens.told = match Told::of(asked, &mut tokens.claims) {
            Ok(told) => told,
            Err(Stopped::NotAnswered(why)) => {
                return Err(ExchangeProblem::DirectoryUnanswered { why });
            }
            Err(Stopped::Invalid(why)) => {
                return Err(ExchangeProblem::DirectoryInvalid { why });
            }
        };
        Ok(tokens)
    }

    /// `GET /me`.
    async fn me(&self, parts: &Parts) -> Answer {
        let session = match self.platform_session(parts).await {
            Current::User { session, .. } => session,
            Current::None => return pages::plain(StatusCode::UNAUTHORIZED, "Not signed in.\n"),
            Current::Unavailable => {
                return pages::plain(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Unavailable: try again shortly.\n",
                );
            }
        };
        match self.sessions.record(session).await {
            Ok(Some(record)) => {
                // The Groups of the platform from memory: never said on a
                // guess while memory does not know them.
                let Some(platform_groups) =
                    self.administrators.groups().now().groups_of(record.id())
                else {
                    return pages::plain(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "Unavailable: try again shortly.\n",
                    );
                };
                match serde_json::to_string(&record.with_platform_groups(platform_groups)) {
                    Ok(text) => pages::json(text),
                    Err(_) => pages::plain(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "Unavailable: try again shortly.\n",
                    ),
                }
            }
            Ok(None) => pages::plain(StatusCode::UNAUTHORIZED, "Not signed in.\n"),
            Err(error) => {
                log_database(&error);
                pages::plain(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Unavailable: try again shortly.\n",
                )
            }
        }
    }

    /// `POST /sign-out`: the platform session ends, and every Application
    /// session made from it.
    async fn sign_out(&self, parts: &Parts) -> Answer {
        if let Some(value) = cookies::find(&parts.headers, cookies::session_name(self.scheme()))
            && let Err(error) = self.sessions.end_by_cookie(&digest(value)).await
        {
            log_database(&error);
            return pages::unavailable(&self.domain, Some(path::OidcPattern::SignOut.word()));
        }
        let clear = cookies::set_cookie(
            cookies::session_name(self.scheme()),
            "",
            Duration::ZERO,
            self.scheme(),
        );
        pages::signed_out(&self.domain, clear)
    }

    /// Step 4: `GET <application address>/_vm/session`.
    pub(crate) async fn session_step(
        &self,
        parts: &Parts,
        application: &ApplicationName,
        port: Option<u16>,
        query: SessionParams,
    ) -> Answer {
        let again = format!("{}/", self.app_origin(application, port));
        let again = Some(again.as_str());
        let refused =
            |what: &str| pages::failed(&self.domain, StatusCode::BAD_REQUEST, what, again);
        let code = match given(&query.code) {
            Given::Short(code) if !code.is_empty() => code,
            _ => return refused("The address holds no sign-in code."),
        };
        let taken = match self.sessions.take_code(&digest(code)).await {
            Ok(Some(taken)) => taken,
            Ok(None) => return refused("The sign-in code is unknown, or was already used."),
            Err(error) => {
                log_database(&error);
                return pages::unavailable(&self.domain, again);
            }
        };
        let cookie = cookies::find(&parts.headers, cookies::sign_in_name(self.scheme()));
        // Over-long or absent: it matches no cookie.
        let state = match given(&query.state) {
            Given::Short(state) => Some(state),
            Given::Absent | Given::TooLong => None,
        };
        let bound = match (state, cookie) {
            (Some(state), Some(cookie)) => {
                same(state.as_bytes(), cookie.as_bytes())
                    && same(&digest(state), &taken.state_digest)
            }
            _ => false,
        };
        if taken.application != *application || !taken.fresh || !bound {
            return refused(
                "The sign-in code is not for this browser, this Application or this moment.",
            );
        }
        let Some(value) = Secret::random() else {
            return pages::unavailable(&self.domain, again);
        };
        match self
            .sessions
            .begin_application(taken.session, application, &value.digest())
            .await
        {
            Ok(true) => {}
            Ok(false) => return refused("The session this code was made from has ended."),
            Err(error) => {
                log_database(&error);
                return pages::unavailable(&self.domain, again);
            }
        }
        let next = next_of(&query.next);
        let location = format!("{}{next}", self.app_origin(application, port));
        // The cookie of step 1 is left to run out: another page of this
        // Application signing in at once in this browser holds the same
        // value, and lands with it.
        pages::redirect(&location, self.session_cookie(&value).into_iter().collect())
    }
}

/// Why a sign-in's return from the identity provider is not taken: the
/// words of the page that says so, and the status it is shown with.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
enum ExchangeProblem {
    #[error("The sign-in came back from another identity provider.")]
    OtherProvider,
    #[error("The company's sign-in did not sign you in ({shown}).")]
    NotSignedIn { shown: String },
    #[error("The sign-in came back without a code.")]
    NoCode,
    #[error("The company's sign-in could not be used: {why}.")]
    Unanswered { why: &'static str },
    #[error("The company's sign-in answered without an ID token.")]
    NoIdToken,
    #[error("The company's sign-in refused the code it gave.")]
    CodeRefused,
    #[error("The ID token does not hold: {why}.")]
    Invalid { why: &'static str },
    #[error("The company's directory did not answer when asked for your Groups: {why}.")]
    DirectoryUnanswered { why: directory::NotAnswered },
    #[error("The company's directory answered Groups the platform cannot take: {why}.")]
    DirectoryInvalid { why: directory::Invalid },
}

impl ExchangeProblem {
    /// The status of the page that says it.
    fn status(&self) -> StatusCode {
        match self {
            Self::Unanswered { .. } | Self::NoIdToken | Self::DirectoryUnanswered { .. } => {
                StatusCode::BAD_GATEWAY
            }
            Self::OtherProvider
            | Self::NotSignedIn { .. }
            | Self::NoCode
            | Self::CodeRefused
            | Self::Invalid { .. }
            | Self::DirectoryInvalid { .. } => StatusCode::BAD_REQUEST,
        }
    }
}

/// A provider's `error` as a page may show it: a short code of letters,
/// digits and `_.-`, else a word saying there was one.
fn provider_error(text: &str) -> String {
    let fine = !text.is_empty()
        && text.len() <= 64
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(&b));
    if fine {
        text.to_owned()
    } else {
        "an error".to_owned()
    }
}

#[cfg(test)]
mod exchange_tests {
    use super::*;

    // The sentences and statuses are those of the code before
    // `ExchangeProblem` existed (a `(StatusCode, String)`); the paths that
    // make each need a provider, so the type is read directly.
    #[test]
    fn each_problem_says_its_old_words_with_its_old_status() {
        let cases = [
            (
                ExchangeProblem::OtherProvider,
                StatusCode::BAD_REQUEST,
                "The sign-in came back from another identity provider.",
            ),
            (
                ExchangeProblem::NotSignedIn {
                    shown: provider_error("access_denied"),
                },
                StatusCode::BAD_REQUEST,
                "The company's sign-in did not sign you in (access_denied).",
            ),
            (
                ExchangeProblem::NotSignedIn {
                    shown: provider_error("not fine!"),
                },
                StatusCode::BAD_REQUEST,
                "The company's sign-in did not sign you in (an error).",
            ),
            (
                ExchangeProblem::NoCode,
                StatusCode::BAD_REQUEST,
                "The sign-in came back without a code.",
            ),
            (
                ExchangeProblem::Unanswered {
                    why: "it timed out",
                },
                StatusCode::BAD_GATEWAY,
                "The company's sign-in could not be used: it timed out.",
            ),
            (
                ExchangeProblem::NoIdToken,
                StatusCode::BAD_GATEWAY,
                "The company's sign-in answered without an ID token.",
            ),
            (
                ExchangeProblem::CodeRefused,
                StatusCode::BAD_REQUEST,
                "The company's sign-in refused the code it gave.",
            ),
            (
                ExchangeProblem::Invalid { why: "it expired" },
                StatusCode::BAD_REQUEST,
                "The ID token does not hold: it expired.",
            ),
        ];
        for (problem, status, words) in cases {
            assert_eq!(problem.to_string(), words);
            assert_eq!(problem.status(), status, "{words}");
        }
    }
}

#[cfg(test)]
mod parameter_tests {
    use super::*;
    use crate::page_input::read_pairs;

    const ISSUER: &str = "https://idp.example";

    fn long() -> String {
        "a".repeat(MAX_PARAMETER_BYTES + 1)
    }

    fn callback(query: &str) -> CallbackParams {
        read_pairs(query).expect("a readable query")
    }

    #[test]
    fn a_value_over_the_bound_is_its_own_state_and_the_bound_itself_is_short() {
        let params: SignInParams = read_pairs(&format!(
            "next={}&state={}",
            long(),
            "b".repeat(MAX_PARAMETER_BYTES)
        ))
        .expect("read");
        assert_eq!(given(&params.next), Given::TooLong);
        assert_eq!(given(&params.application), Given::Absent);
        assert!(matches!(given(&params.state), Given::Short(s) if s.len() == MAX_PARAMETER_BYTES));
    }

    #[test]
    fn an_issuer_given_but_over_long_or_other_is_another_provider() {
        for query in [
            format!("code=c&iss={}", long()),
            "code=c&iss=https%3A%2F%2Fother.example".to_owned(),
            "code=c&iss=".to_owned(),
        ] {
            assert_eq!(
                read_return(&callback(&query), ISSUER),
                Err(ExchangeProblem::OtherProvider),
                "{}",
                query.len()
            );
        }
        for query in ["code=c", "code=c&iss=https%3A%2F%2Fidp.example"] {
            assert_eq!(read_return(&callback(query), ISSUER), Ok("c"));
        }
    }

    #[test]
    fn an_error_given_but_over_long_is_the_providers_refusal_not_an_absent_one() {
        let query = format!("code=c&error={}", long());
        assert_eq!(
            read_return(&callback(&query), ISSUER),
            Err(ExchangeProblem::NotSignedIn {
                shown: "an error".to_owned()
            })
        );
        assert_eq!(
            read_return(&callback("code=c&error=access_denied"), ISSUER),
            Err(ExchangeProblem::NotSignedIn {
                shown: "access_denied".to_owned()
            })
        );
    }

    #[test]
    fn a_code_absent_empty_or_over_long_is_no_code() {
        for query in [
            "state=s".to_owned(),
            "code=".to_owned(),
            format!("code={}", long()),
        ] {
            assert_eq!(
                read_return(&callback(&query), ISSUER),
                Err(ExchangeProblem::NoCode)
            );
        }
    }

    #[test]
    fn a_next_absent_or_over_long_is_the_root() {
        let params: SessionParams = read_pairs(&format!("next={}", long())).expect("read");
        assert_eq!(next_of(&params.next), "/");
        let params: SessionParams = read_pairs("next=%2Fa").expect("read");
        assert_eq!(next_of(&params.next), "/a");
        assert_eq!(next_of(&None), "/");
    }
}

#[cfg(test)]
mod page_or_not_tests {
    use super::*;

    fn asks(method: Method, accept: &[&str]) -> bool {
        let mut request = axum::http::Request::builder().method(method).uri("/");
        for value in accept {
            request = request.header(axum::http::header::ACCEPT, *value);
        }
        asks_for_a_page(&request.body(()).expect("a request").into_parts().0)
    }

    // The split between a page (sent to sign in) and anything else (`401`),
    // which the Dashboard's and an Application's gates share.
    #[test]
    fn only_a_get_or_head_that_accepts_html_asks_for_a_page() {
        assert!(asks(Method::GET, &["text/html,application/xhtml+xml"]));
        assert!(asks(Method::HEAD, &["TEXT/HTML"]));
        assert!(asks(Method::GET, &["application/json", "text/html;q=0.1"]));
        assert!(!asks(Method::GET, &[]));
        assert!(!asks(Method::GET, &["application/json"]));
        assert!(!asks(Method::GET, &["*/*"]));
        assert!(!asks(Method::POST, &["text/html"]));
        assert!(!asks(Method::PUT, &["text/html"]));
    }
}
