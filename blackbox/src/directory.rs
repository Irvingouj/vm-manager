//! Stand-ins for the two directories the platform asks for a person's
//! Groups (CONTRACT.md, "Asking the directory for a person's Groups"), made
//! from Microsoft's and Google's documentation as the contract cites it:
//!
//! - [`Graph`], Microsoft Graph's `GET /v1.0/me/transitiveMemberOf`, asked
//!   with the person's own access token. The token is one the harness's
//!   identity provider gave at its token endpoint with the ID token: the
//!   provider keeps whose each access token is ([`AccessTokens`]), and the
//!   stand-in answers for that person (a bearer the provider never gave is
//!   `401`).
//! - [`Google`], Google's token endpoint (the JWT bearer grant, the JWT
//!   verified with the public half of the test's [`GoogleKey`]) and the
//!   Directory API's `GET /admin/directory/v1/groups?userKey=..`, asked with
//!   a token it gave.
//!
//! Each answers each person as the test scripts it ([`Reply`]): Groups (and,
//! for Graph, objects of other types), split into pages; a status instead;
//! a body that is no JSON, one over 1 MiB, a next page under another root,
//! pages without end, more than 1,000 Groups; and a delay before any
//! answer. Each records every request it got ([`Asked`]), so that a test
//! can say "asked once", "not asked", "asked with these parameters".
//!
//! Both listen on a loopback port of their own, served by
//! [`crate::http::Acceptor`], each connection on a thread of its own that
//! the stand-in joins when it is dropped (a scripted delay ends early
//! then).

use std::collections::HashMap;
use std::fmt;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ring::rand::{SecureRandom, SystemRandom};
use serde_json::{Value, json};
use url::Url;

use crate::administrators::Entry;
use crate::connection::{Connection, Directory};
use crate::http::Acceptor;
use crate::oidc::{
    AccessTokens, Answer, Incoming, Person, Provider, read_request, rsa_jwk, write_answer,
};
use crate::sessions::{ADA, Installation, ada, oidc_options};
use crate::shared_database::SharedDatabase;

/// The `@odata.type` of a Group in Graph's answers.
pub const GRAPH_GROUP: &str = "#microsoft.graph.group";
/// The `@odata.type` of a directory role, which is not a Group.
pub const GRAPH_ROLE: &str = "#microsoft.graph.directoryRole";
/// Graph's path the platform asks.
pub const GRAPH_PATH: &str = "/v1.0/me/transitiveMemberOf";
/// The scope of the token the platform asks for with a Google key.
pub const GOOGLE_SCOPE: &str = "https://www.googleapis.com/auth/admin.directory.group.readonly";
/// The grant type of that request.
pub const JWT_BEARER: &str = "urn:ietf:params:oauth:grant-type:jwt-bearer";
/// The Directory API's path the platform asks.
pub const GOOGLE_GROUPS_PATH: &str = "/admin/directory/v1/groups";
/// The token endpoint's path on the [`Google`] stand-in.
pub const GOOGLE_TOKEN_PATH: &str = "/token";
/// The service account's address in the test's key.
pub const CLIENT_EMAIL: &str = "vm-directory@vm-tests.iam.gserviceaccount.com";
/// More than the 1 MiB the platform reads of an answer.
const TOO_LARGE_BYTES: usize = 1024 * 1024 + 64 * 1024;
/// How many pages [`Reply::EndlessPages`] gives at most: more than the 20
/// the platform follows.
pub const ENDLESS_PAGES: usize = 30;
/// How often a delayed answer looks whether the stand-in is stopping.
const POLL: Duration = Duration::from_millis(10);

/// One object a directory answers: a Group, or (Graph) another type.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DirGroup {
    /// Graph's `@odata.type`; ignored by [`Google`].
    pub kind: String,
    pub id: String,
    /// `displayName` (Graph) or `name` (Google); none: not in the answer.
    pub name: Option<String>,
    /// Google's `email`.
    pub email: Option<String>,
}

impl DirGroup {
    /// A Graph Group with its name.
    pub fn group(id: &str, name: &str) -> Self {
        Self {
            kind: GRAPH_GROUP.to_owned(),
            id: id.to_owned(),
            name: Some(name.to_owned()),
            email: None,
        }
    }

    /// A Graph Group answered with its type and id alone (an object the
    /// application may not read).
    pub fn unnamed(id: &str) -> Self {
        Self {
            kind: GRAPH_GROUP.to_owned(),
            id: id.to_owned(),
            name: None,
            email: None,
        }
    }

    /// A Graph directory role: not a Group.
    pub fn role(id: &str, name: &str) -> Self {
        Self {
            kind: GRAPH_ROLE.to_owned(),
            id: id.to_owned(),
            name: Some(name.to_owned()),
            email: None,
        }
    }

    /// A Google Group: its id, name and address.
    pub fn google(id: &str, name: &str, email: &str) -> Self {
        Self {
            kind: "admin#directory#group".to_owned(),
            id: id.to_owned(),
            name: Some(name.to_owned()),
            email: Some(email.to_owned()),
        }
    }

    fn graph_json(&self) -> Value {
        let mut object = json!({ "@odata.type": self.kind, "id": self.id });
        if let Some(name) = &self.name {
            object["displayName"] = json!(name);
        }
        object
    }

    fn google_json(&self) -> Value {
        json!({
            "kind": "admin#directory#group",
            "id": self.id,
            "email": self.email,
            "name": self.name,
            "directMembersCount": "1",
        })
    }
}

/// How a directory answers one person.
#[derive(Clone, Debug)]
pub enum Reply {
    /// These objects, `per_page` a page (the last page has no next).
    Objects {
        objects: Vec<DirGroup>,
        per_page: usize,
    },
    /// This status instead, with the directory's error body.
    Status(u16),
    /// This status with exactly this body (what a refusal's code is read
    /// from: Graph's `error.code`, Google's `error.errors[0].reason` or
    /// `error.status`).
    Error { status: u16, body: Value },
    /// `200` with a body that is no JSON.
    NotJson,
    /// `200` with a JSON body over 1 MiB.
    TooLarge,
    /// (Graph) a first page whose `@odata.nextLink` is under another root.
    AnotherRoot,
    /// A Group a page and a next page every time, [`ENDLESS_PAGES`] pages.
    EndlessPages,
    /// This many Groups (`group-00000`, ...), in pages of `per_page`.
    Many { count: usize, per_page: usize },
}

impl Reply {
    /// These objects, all on one page.
    pub fn objects(objects: &[DirGroup]) -> Self {
        Self::Objects {
            objects: objects.to_vec(),
            per_page: objects.len().max(1),
        }
    }

    /// These objects, `per_page` a page.
    pub fn paged(objects: &[DirGroup], per_page: usize) -> Self {
        Self::Objects {
            objects: objects.to_vec(),
            per_page: per_page.max(1),
        }
    }

    /// No objects.
    pub fn none() -> Self {
        Self::objects(&[])
    }

    /// The objects of page `page` and whether another follows.
    fn page(&self, page: usize, google: bool) -> (Vec<DirGroup>, bool) {
        match self {
            Self::Objects { objects, per_page } => {
                let from = page.saturating_mul(*per_page);
                let to = from.saturating_add(*per_page).min(objects.len());
                let slice = objects.get(from..to).unwrap_or_default().to_vec();
                (slice, to < objects.len())
            }
            Self::EndlessPages => (vec![generated(page, google)], page + 1 < ENDLESS_PAGES),
            Self::Many { count, per_page } => {
                let from = page.saturating_mul(*per_page);
                let to = from.saturating_add(*per_page).min(*count);
                (
                    (from..to).map(|n| generated(n, google)).collect(),
                    to < *count,
                )
            }
            Self::AnotherRoot => (vec![generated(page, google)], true),
            Self::Status(_) | Self::Error { .. } | Self::NotJson | Self::TooLarge => {
                (Vec::new(), false)
            }
        }
    }
}

/// The `n`th made-up Group.
fn generated(n: usize, google: bool) -> DirGroup {
    let id = format!("group-{n:05}");
    if google {
        DirGroup::google(&id, &format!("Group {n}"), &format!("{id}@example.test"))
    } else {
        DirGroup::group(&id, &format!("Group {n}"))
    }
}

/// One request a stand-in got.
#[derive(Clone, Debug)]
pub struct Asked {
    pub method: String,
    pub path: String,
    /// The query as sent, before decoding.
    pub raw_query: String,
    /// The query, decoded.
    pub query: Vec<(String, String)>,
    /// Whether the bearer was one this stand-in (Google) or the identity
    /// provider (Graph) gave.
    pub bearer_known: bool,
    /// The person the request was answered for: the access token's `sub`
    /// (Graph), the `userKey` (Google).
    pub person: Option<String>,
    pub at: Instant,
}

impl Asked {
    pub fn query_param(&self, name: &str) -> Option<&str> {
        self.query
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    }
}

/// One JWT the Google token endpoint was given.
#[derive(Clone, Debug)]
pub struct Assertion {
    pub header: Value,
    pub claims: Value,
    /// `Ok` when it verified (signature and every claim the contract
    /// names), else why not.
    pub verified: Result<(), String>,
    pub at: Instant,
}

struct State {
    replies: HashMap<String, Reply>,
    default: Reply,
    delay: Duration,
    asked: Vec<Asked>,
    // Google only.
    assertions: Vec<Assertion>,
    tokens: HashMap<String, Instant>,
    tokens_given: usize,
    expires_in: u64,
    token_refusal: Option<(u16, String)>,
    subject: Option<String>,
}

struct Shared {
    state: Mutex<State>,
    stop: AtomicBool,
    connections: Mutex<Vec<JoinHandle<()>>>,
    rng: SystemRandom,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn random(&self) -> String {
        let mut bytes = [0_u8; 24];
        self.rng
            .fill(&mut bytes)
            .unwrap_or_else(|_| panic!("the operating system gave no randomness"));
        crate::body::hex(&bytes)
    }
}

/// What both stand-ins share: the listener, the script and the record.
struct StandIn {
    shared: Arc<Shared>,
    acceptor: Option<Acceptor>,
}

impl StandIn {
    fn start(answer: impl Fn(&Incoming, &Shared, &str) -> Answer + Send + Sync + 'static) -> Self {
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                replies: HashMap::new(),
                default: Reply::none(),
                delay: Duration::ZERO,
                asked: Vec::new(),
                assertions: Vec::new(),
                tokens: HashMap::new(),
                tokens_given: 0,
                expires_in: 3600,
                token_refusal: None,
                subject: None,
            }),
            stop: AtomicBool::new(false),
            connections: Mutex::new(Vec::new()),
            rng: SystemRandom::new(),
        });
        let answer = Arc::new(answer);
        let serving = Arc::clone(&shared);
        let acceptor = Acceptor::start(move |stream: TcpStream| {
            let shared = Arc::clone(&serving);
            let answer = Arc::clone(&answer);
            let root = stream
                .local_addr()
                .map(|a| format!("http://127.0.0.1:{}", a.port()))
                .unwrap_or_default();
            let handle = thread::spawn(move || serve(stream, &shared, &root, answer.as_ref()));
            let mut connections = serving
                .connections
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            connections.retain(|c| !c.is_finished());
            connections.push(handle);
        });
        Self {
            shared,
            acceptor: Some(acceptor),
        }
    }

    fn address(&self) -> SocketAddr {
        self.acceptor
            .as_ref()
            .map_or_else(|| panic!("a stand-in that stopped"), Acceptor::address)
    }

    fn root(&self) -> String {
        format!("http://127.0.0.1:{}", self.address().port())
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        drop(self.acceptor.take());
        let connections: Vec<JoinHandle<()>> = self
            .shared
            .connections
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .drain(..)
            .collect();
        for connection in connections {
            drop(connection.join());
        }
    }
}

fn serve(
    mut stream: TcpStream,
    shared: &Shared,
    root: &str,
    answer: &(dyn Fn(&Incoming, &Shared, &str) -> Answer + Send + Sync),
) {
    drop(stream.set_read_timeout(Some(Duration::from_secs(10))));
    drop(stream.set_write_timeout(Some(Duration::from_secs(10))));
    let Some(incoming) = read_request(&mut stream) else {
        return;
    };
    let delay = shared.lock().delay;
    if !delay.is_zero() {
        crate::wait::eventually_every(delay, POLL, || shared.stop.load(Ordering::SeqCst));
    }
    let answer = answer(&incoming, shared, root);
    write_answer(&mut stream, &answer);
}

fn split_target(target: &str) -> (String, String, Vec<(String, String)>) {
    let parsed = Url::parse(&format!("http://stand-in{target}")).ok();
    let path = parsed
        .as_ref()
        .map_or_else(|| target.to_owned(), |u| u.path().to_owned());
    let raw = parsed
        .as_ref()
        .and_then(|u| u.query().map(str::to_owned))
        .unwrap_or_default();
    let query = parsed
        .as_ref()
        .map(|u| u.query_pairs().into_owned().collect())
        .unwrap_or_default();
    (path, raw, query)
}

fn bearer_of(incoming: &Incoming) -> Option<String> {
    incoming
        .header("authorization")
        .and_then(|v| v.strip_prefix("Bearer ").map(str::to_owned))
}

fn not_json() -> Answer {
    Answer {
        status: 200,
        content_type: "application/json",
        headers: Vec::new(),
        body: b"<html>this is no JSON</html>".to_vec(),
    }
}

fn too_large(key: &str) -> Answer {
    let padding = "x".repeat(TOO_LARGE_BYTES);
    Answer::json(200, &json!({ key: [], "padding": padding }))
}

/// The script's controls, the same on both stand-ins.
macro_rules! script_methods {
    () => {
        /// How the directory answers this person (by `sub` for Graph, by
        /// `userKey` for Google) from now on.
        pub fn reply(&self, person: &str, reply: Reply) {
            self.inner
                .shared
                .lock()
                .replies
                .insert(person.to_owned(), reply);
        }

        /// How it answers anybody without a reply of their own (at first:
        /// no Groups).
        pub fn reply_to_others(&self, reply: Reply) {
            self.inner.shared.lock().default = reply;
        }

        /// A delay before every answer from now on.
        pub fn delay(&self, delay: Duration) {
            self.inner.shared.lock().delay = delay;
        }

        /// Every request it got so far, in order.
        pub fn asked(&self) -> Vec<Asked> {
            self.inner.shared.lock().asked.clone()
        }

        /// The requests for this person's Groups so far.
        pub fn asked_for(&self, person: &str) -> Vec<Asked> {
            self.asked()
                .into_iter()
                .filter(|a| a.person.as_deref() == Some(person) && a.path != GOOGLE_TOKEN_PATH)
                .collect()
        }

        /// Forgets what it was asked so far.
        pub fn forget(&self) {
            self.inner.shared.lock().asked.clear();
        }

        /// The root the platform is pointed at (the connection's
        /// `endpoint`).
        pub fn endpoint(&self) -> String {
            self.inner.root()
        }

        pub fn address(&self) -> SocketAddr {
            self.inner.address()
        }
    };
}

/// Microsoft Graph's stand-in.
pub struct Graph {
    inner: StandIn,
}

impl Graph {
    /// Starts it, answering for the people whose access tokens `tokens`
    /// knows.
    pub fn start(tokens: &AccessTokens) -> Self {
        let tokens = tokens.clone();
        Self {
            inner: StandIn::start(move |incoming, shared, root| {
                graph_answer(incoming, shared, root, &tokens)
            }),
        }
    }

    script_methods!();
}

fn graph_error(status: u16) -> Answer {
    let code = match status {
        401 => "InvalidAuthenticationToken",
        403 => "Authorization_RequestDenied",
        404 => "Request_ResourceNotFound",
        429 => "TooManyRequests",
        408 => "RequestTimeout",
        _ => "ServiceError",
    };
    let mut answer = Answer::json(
        status,
        &json!({ "error": { "code": code, "message": format!("the stand-in's {status}") } }),
    );
    if matches!(status, 429 | 503) {
        answer
            .headers
            .push(("Retry-After".to_owned(), "1".to_owned()));
    }
    answer
}

fn graph_answer(incoming: &Incoming, shared: &Shared, root: &str, tokens: &AccessTokens) -> Answer {
    let (path, raw_query, query) = split_target(&incoming.target);
    let person = bearer_of(incoming).and_then(|b| tokens.owner(&b));
    let asked = Asked {
        method: incoming.method.clone(),
        path: path.clone(),
        raw_query,
        query: query.clone(),
        bearer_known: person.is_some(),
        person: person.clone(),
        at: Instant::now(),
    };
    let mut state = shared.lock();
    state.asked.push(asked);
    if incoming.method != "GET" || path != GRAPH_PATH {
        return graph_error(404);
    }
    let Some(person) = person else {
        return graph_error(401);
    };
    let reply = state
        .replies
        .get(&person)
        .cloned()
        .unwrap_or_else(|| state.default.clone());
    drop(state);
    let page: usize = query
        .iter()
        .find(|(n, _)| n == "$skiptoken")
        .and_then(|(_, v)| v.parse().ok())
        .unwrap_or(0);
    match reply {
        Reply::Status(status) => graph_error(status),
        Reply::Error { status, body } => Answer::json(status, &body),
        Reply::NotJson => not_json(),
        Reply::TooLarge => too_large("value"),
        reply => {
            let (objects, more) = reply.page(page, false);
            let mut body = json!({
                "@odata.context": format!("{root}/v1.0/$metadata#directoryObjects(id,displayName)"),
                "value": objects.iter().map(DirGroup::graph_json).collect::<Vec<_>>(),
            });
            if more {
                let next_root = if matches!(reply, Reply::AnotherRoot) {
                    "https://graph.another.example.test".to_owned()
                } else {
                    root.to_owned()
                };
                body["@odata.nextLink"] = json!(format!(
                    "{next_root}{GRAPH_PATH}?$select=id,displayName&$top=999&$skiptoken={}",
                    page + 1
                ));
            }
            Answer::json(200, &body)
        }
    }
}

/// A Google service account's key, as the test makes it: an RSA key of the
/// harness's (`fixtures/directory/*.pem`, made with `openssl genpkey`) and
/// the JSON file Google gives. The key never prints.
#[derive(Clone)]
pub struct GoogleKey {
    pem: String,
    key_id: String,
    client_email: String,
    path: PathBuf,
}

impl GoogleKey {
    /// The test's key.
    pub fn main() -> Self {
        Self::of("google-key.pem", "3f1c0e7a9b2d4c6e8f0a1b2c3d4e5f6a7b8c9d0e")
    }

    /// Another key of the same service account (one the stand-in does not
    /// take: a JWT it signs does not verify).
    pub fn other() -> Self {
        Self::of(
            "google-other-key.pem",
            "9a8b7c6d5e4f3a2b1c0d9e8f7a6b5c4d3e2f1a0b",
        )
    }

    fn of(file: &str, key_id: &str) -> Self {
        let path = crate::program::manifest_dir()
            .join("fixtures")
            .join("directory")
            .join(file);
        let pem = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read the test's key {}: {e}", path.display()));
        Self {
            pem,
            key_id: key_id.to_owned(),
            client_email: CLIENT_EMAIL.to_owned(),
            path,
        }
    }

    /// The key's `private_key_id`.
    pub fn key_id(&self) -> &str {
        &self.key_id
    }

    /// The key's `client_email`.
    pub fn client_email(&self) -> &str {
        &self.client_email
    }

    /// The base64 body of the private key's PEM, one line of it at a time
    /// joined: what must never be found in an answer, a page or the log.
    /// Never print it.
    pub fn secret_lines(&self) -> Vec<String> {
        self.pem
            .lines()
            .filter(|l| !l.starts_with("-----") && l.len() > 16)
            .map(str::to_owned)
            .collect()
    }

    /// The key file's JSON, as Google gives it, its token asked at
    /// `token_uri`.
    pub fn file_json(&self, token_uri: &str) -> Value {
        json!({
            "type": "service_account",
            "project_id": "vm-tests",
            "private_key_id": self.key_id,
            "private_key": self.pem,
            "client_email": self.client_email,
            "client_id": "100000000000000000001",
            "auth_uri": "https://accounts.google.com/o/oauth2/auth",
            "token_uri": token_uri,
            "auth_provider_x509_cert_url": "https://www.googleapis.com/oauth2/v1/certs",
            "client_x509_cert_url": format!("https://www.googleapis.com/robot/v1/metadata/x509/{}", self.client_email),
            "universe_domain": "googleapis.com",
        })
    }

    /// Writes the key file into `dir` (a [`crate::tool::Machine`]'s root,
    /// say); its path.
    pub fn write_into(&self, dir: &Path, token_uri: &str) -> PathBuf {
        let path = dir.join(format!("google-key-{}.json", self.key_id));
        std::fs::write(&path, self.file_json(token_uri).to_string())
            .unwrap_or_else(|e| panic!("cannot write the key file {}: {e}", path.display()));
        path
    }

    /// A JWT of these claims signed with the key, as the platform makes
    /// one: for the stand-in's own tests, which ask it directly.
    pub fn sign(&self, claims: &Value) -> String {
        crate::oidc::rs256_jwt(
            &crate::oidc::rsa_key_at(&self.path),
            &SystemRandom::new(),
            &self.key_id,
            claims,
        )
    }

    fn jwk(&self) -> Value {
        rsa_jwk(&crate::oidc::rsa_key_at(&self.path), &self.key_id)
    }
}

impl fmt::Debug for GoogleKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GoogleKey(<hidden>, key_id {})", self.key_id)
    }
}

/// Google's token endpoint and Directory API's stand-in.
pub struct Google {
    inner: StandIn,
}

impl Google {
    /// Starts it, taking JWTs signed by `key` (and by no other).
    pub fn start(key: &GoogleKey) -> Self {
        let jwk = key.jwk();
        let email = key.client_email().to_owned();
        Self {
            inner: StandIn::start(move |incoming, shared, root| {
                google_answer(incoming, shared, root, &jwk, &email)
            }),
        }
    }

    script_methods!();

    /// Its token endpoint, for the key's `token_uri`.
    pub fn token_uri(&self) -> String {
        format!("{}{GOOGLE_TOKEN_PATH}", self.inner.root())
    }

    /// The `sub` every JWT must carry from now on (none: no `sub`).
    pub fn expect_subject(&self, subject: Option<&str>) {
        self.inner.shared.lock().subject = subject.map(str::to_owned);
    }

    /// The `expires_in` of the tokens it gives from now on (at first an
    /// hour); a token is taken until then.
    pub fn expires_in(&self, seconds: u64) {
        self.inner.shared.lock().expires_in = seconds;
    }

    /// Refuses every token request with this status and OAuth `error`
    /// from now on (none: gives tokens again).
    pub fn refuse_tokens(&self, refusal: Option<(u16, &str)>) {
        self.inner.shared.lock().token_refusal = refusal.map(|(s, e)| (s, e.to_owned()));
    }

    /// Every JWT it was given so far.
    pub fn assertions(&self) -> Vec<Assertion> {
        self.inner.shared.lock().assertions.clone()
    }

    /// How many tokens it gave.
    pub fn tokens_given(&self) -> usize {
        self.inner.shared.lock().tokens_given
    }
}

fn now_secs() -> i64 {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    i64::try_from(secs).unwrap_or(i64::MAX)
}

/// Why `jwt` is not one the platform must make, or `Ok`.
fn verify(
    jwt: &str,
    jwk: &Value,
    email: &str,
    token_uri: &str,
    subject: Option<&str>,
) -> Result<(), String> {
    let header = crate::oidc::header_of(jwt).ok_or("no header")?;
    if header["alg"] != "RS256" {
        return Err(format!("alg {}", header["alg"]));
    }
    if !crate::oidc::rs256_verifies(jwt, jwk) {
        return Err("the signature does not verify with the key's public half".to_owned());
    }
    let claims = crate::oidc::claims_of(jwt).ok_or("no claims")?;
    if claims["iss"] != email {
        return Err(format!("iss {}", claims["iss"]));
    }
    if claims["scope"] != GOOGLE_SCOPE {
        return Err(format!("scope {}", claims["scope"]));
    }
    if claims["aud"] != token_uri {
        return Err(format!("aud {}", claims["aud"]));
    }
    let (Some(iat), Some(exp)) = (claims["iat"].as_i64(), claims["exp"].as_i64()) else {
        return Err("iat and exp are not numbers".to_owned());
    };
    if exp <= iat || exp - iat > 60 {
        return Err(format!(
            "exp {exp} is not within 60 seconds after iat {iat}"
        ));
    }
    let now = now_secs();
    if (iat - now).abs() > 60 || exp < now {
        return Err(format!("iat {iat} is not now ({now}), or exp has passed"));
    }
    match (subject, claims.get("sub")) {
        (None, None) => Ok(()),
        (Some(want), Some(got)) if got == want => Ok(()),
        (want, got) => Err(format!("sub {got:?}, expected {want:?}")),
    }
}

fn google_error(status: u16) -> Answer {
    let reason = match status {
        401 => "authError",
        403 => "forbidden",
        404 => "notFound",
        429 => "rateLimitExceeded",
        _ => "backendError",
    };
    let mut answer = Answer::json(
        status,
        &json!({ "error": { "code": status, "message": format!("the stand-in's {status}"), "errors": [ { "reason": reason } ] } }),
    );
    if matches!(status, 429 | 503) {
        answer
            .headers
            .push(("Retry-After".to_owned(), "1".to_owned()));
    }
    answer
}

fn google_answer(
    incoming: &Incoming,
    shared: &Shared,
    root: &str,
    jwk: &Value,
    email: &str,
) -> Answer {
    let (path, raw_query, query) = split_target(&incoming.target);
    if incoming.method == "POST" && path == GOOGLE_TOKEN_PATH {
        let form: Vec<(String, String)> = url::form_urlencoded::parse(&incoming.body)
            .into_owned()
            .collect();
        let field = |name: &str| form.iter().find(|(n, _)| n == name).map(|(_, v)| v.clone());
        let mut state = shared.lock();
        state.asked.push(Asked {
            method: incoming.method.clone(),
            path,
            raw_query,
            query,
            bearer_known: false,
            person: None,
            at: Instant::now(),
        });
        let jwt = field("assertion").unwrap_or_default();
        let token_uri = format!("{root}{GOOGLE_TOKEN_PATH}");
        let mut verified = verify(&jwt, jwk, email, &token_uri, state.subject.as_deref());
        if field("grant_type").as_deref() != Some(JWT_BEARER) {
            verified = Err(format!("grant_type {:?}", field("grant_type")));
        }
        state.assertions.push(Assertion {
            header: crate::oidc::header_of(&jwt).unwrap_or(Value::Null),
            claims: crate::oidc::claims_of(&jwt).unwrap_or(Value::Null),
            verified: verified.clone(),
            at: Instant::now(),
        });
        if let Some((status, error)) = state.token_refusal.clone() {
            return Answer::json(
                status,
                &json!({ "error": error, "error_description": "the stand-in refuses" }),
            );
        }
        if verified.is_err() {
            return Answer::json(
                400,
                &json!({ "error": "invalid_grant", "error_description": "Invalid JWT Signature." }),
            );
        }
        let token = format!("ya29.stand-in-{}", shared.random());
        let expires_in = state.expires_in;
        state.tokens.insert(
            token.clone(),
            Instant::now() + Duration::from_secs(expires_in),
        );
        state.tokens_given += 1;
        return Answer::json(
            200,
            &json!({ "access_token": token, "expires_in": expires_in, "token_type": "Bearer" }),
        );
    }
    let bearer = bearer_of(incoming);
    let user_key = query
        .iter()
        .find(|(n, _)| n == "userKey")
        .map(|(_, v)| v.clone());
    let mut state = shared.lock();
    let known = bearer
        .as_deref()
        .and_then(|b| state.tokens.get(b))
        .is_some_and(|until| *until > Instant::now());
    state.asked.push(Asked {
        method: incoming.method.clone(),
        path: path.clone(),
        raw_query,
        query: query.clone(),
        bearer_known: known,
        person: user_key.clone(),
        at: Instant::now(),
    });
    if incoming.method != "GET" || path != GOOGLE_GROUPS_PATH {
        return google_error(404);
    }
    if !known {
        return google_error(401);
    }
    let Some(user_key) = user_key else {
        return google_error(400);
    };
    let reply = state
        .replies
        .get(&user_key)
        .cloned()
        .unwrap_or_else(|| state.default.clone());
    drop(state);
    let page: usize = query
        .iter()
        .find(|(n, _)| n == "pageToken")
        .and_then(|(_, v)| v.strip_prefix("page-"))
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    match reply {
        Reply::Status(status) => google_error(status),
        Reply::Error { status, body } => Answer::json(status, &body),
        Reply::NotJson => not_json(),
        Reply::TooLarge => too_large("groups"),
        reply => {
            let (groups, more) = reply.page(page, true);
            let mut body = json!({
                "kind": "admin#directory#groups",
                "etag": "\"stand-in\"",
                "groups": groups.iter().map(DirGroup::google_json).collect::<Vec<_>>(),
            });
            if more {
                body["nextPageToken"] = json!(format!("page-{}", page + 1));
            }
            Answer::json(200, &body)
        }
    }
}

// --- Installations that ask a directory ---------------------------------------

/// Ada at the provider with no Groups that matter: she is a Platform
/// administrator by her own id on the list, so that she stays one whatever
/// the directory answers.
pub fn ada_by_id() -> Person {
    ada()
}

/// A person whose ID token holds these Groups in its claim (`read`).
pub fn holding(sub: &str, groups: &[&str]) -> Person {
    Person::new(sub)
        .named(sub)
        .email(&format!("{sub}@example.test"))
        .in_groups(groups)
}

/// A person whose ID token says their Groups are elsewhere, as Microsoft
/// Entra ID says it past its limit (`hasgroups`, no Groups claim).
pub fn elsewhere(sub: &str) -> Person {
    Person::new(sub)
        .named(sub)
        .email(&format!("{sub}@example.test"))
        .groups_claim(None)
        .claim("hasgroups", json!(true))
}

/// The connection to `provider` with Ada alone on the administrators' list
/// (by her id) and this directory.
pub fn connection_with(provider: &Provider, directory: Option<Directory>) -> Connection {
    let connection = Connection::to(provider).administrators(&[Entry::user(ADA)]);
    match directory {
        Some(directory) => connection.directory(directory),
        None => connection,
    }
}

/// An installation asking the [`Graph`] stand-in with this `ask` (none:
/// left out), Ada and these people at the provider, `vibe serve` given
/// `more`. The installation ends before the stand-in.
pub fn entra_world(people: &[Person], ask: Option<&str>, more: &[&str]) -> (Installation, Graph) {
    entra_world_with(people, ask, &oidc_options().args_extra(more))
}

/// As [`entra_world`], the program started with these options (an
/// installation's key and `--public-scheme http` among them:
/// [`oidc_options`]), Applications included.
pub fn entra_world_with(
    people: &[Person],
    ask: Option<&str>,
    options: &crate::vm::VmOptions,
) -> (Installation, Graph) {
    let mut all = vec![ada_by_id()];
    all.extend(people.iter().cloned());
    let provider = Provider::start(&all);
    let graph = Graph::start(&provider.access_tokens());
    let connection = connection_with(&provider, Some(Directory::entra(ask, &graph.endpoint())));
    let at = Installation::connected(provider, options, &connection);
    (at, graph)
}

/// An installation asking the [`Google`] stand-in with [`GoogleKey::main`]
/// (its `token_uri` the stand-in's) and this `subject`, Ada and these
/// people at the provider, `vibe serve` given `more`.
pub fn google_world(
    people: &[Person],
    subject: Option<&str>,
    more: &[&str],
) -> (Installation, Google, GoogleKey) {
    let mut all = vec![ada_by_id()];
    all.extend(people.iter().cloned());
    let provider = Provider::start(&all);
    let key = GoogleKey::main();
    let google = Google::start(&key);
    google.expect_subject(subject);
    // The tool reads the key's file itself: a folder of the harness holds
    // it while the connection is made.
    let holder = crate::tool::Machine::new();
    let directory = google_directory(&key, &google, &holder, subject);
    let connection = connection_with(&provider, Some(directory));
    let at = Installation::connected(provider, &oidc_options().args_extra(more), &connection);
    drop(holder);
    (at, google, key)
}

/// An installation with the claim alone (no directory), Ada (by id) and
/// these people.
pub fn claim_world(people: &[Person], more: &[&str]) -> Installation {
    let mut all = vec![ada_by_id()];
    all.extend(people.iter().cloned());
    let provider = Provider::start(&all);
    let connection = connection_with(&provider, None);
    Installation::connected(provider, &oidc_options().args_extra(more), &connection)
}

/// Registers the database Resource `name` as the holder of `admin` (a tool
/// credential of a Platform administrator); its shared database.
pub fn register(at: &Installation, admin: &str, name: &str) -> SharedDatabase {
    let db = SharedDatabase::create();
    let answer = crate::sessions::post_as_tool(
        at,
        admin,
        "/v1/resources",
        &crate::scenario::resource_body(name, &db, &db.reader),
    );
    assert_eq!(
        answer.status,
        201,
        "registering {name}\n{}",
        answer.describe()
    );
    db
}

/// Gives the directory Group `id` `access` on `resource`, as `admin`;
/// must be `200`. The answer.
pub fn grant_to_group(
    at: &Installation,
    admin: &str,
    resource: &str,
    id: &str,
    access: &str,
) -> Value {
    let answer = crate::sessions::post_as_tool(
        at,
        admin,
        &format!("/v1/resources/{resource}/grants"),
        &json!({ "group": id, "access": access }),
    );
    assert_eq!(answer.status, 200, "granting {id}\n{}", answer.describe());
    answer.json()
}

/// `your_access` on `resource` for the holder of `credential`.
pub fn your_access(at: &Installation, credential: &str, resource: &str) -> Value {
    let answer =
        crate::tool::bearer(&at.vm, &format!("/v1/resources/{resource}"), credential).send();
    assert_eq!(answer.status, 200, "{}", answer.describe());
    answer.json()["your_access"].clone()
}

/// `GET /v1/me` for the holder of `credential`, whatever it answers.
pub fn me_of(at: &Installation, credential: &str) -> crate::http::Response {
    crate::tool::bearer(&at.vm, "/v1/me", credential).send()
}

/// The Groups `GET /v1/me` says for the holder of `credential` (must be
/// `200`), sorted.
pub fn groups_of(at: &Installation, credential: &str) -> Vec<String> {
    let me = me_of(at, credential);
    assert_eq!(me.status, 200, "{}", me.describe());
    let mut groups: Vec<String> = me.json()["groups"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|g| g.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    groups.sort();
    groups
}

/// `groups_read` of `GET /v1/me` for the holder of `credential` (must be
/// `200`).
pub fn state_of(at: &Installation, credential: &str) -> Value {
    let me = me_of(at, credential);
    assert_eq!(me.status, 200, "{}", me.describe());
    me.json()["groups_read"].clone()
}

/// Makes the Application `name` as the holder of `admin`, sends
/// `fixtures/<file>` as its first Version declaring these Resources (name,
/// access level), and shares it with everyone; each must succeed.
pub fn deploy(at: &Installation, admin: &str, name: &str, file: &str, declared: &[(&str, &str)]) {
    let post = |target: &str, body: &Value| crate::sessions::post_as_tool(at, admin, target, body);
    let made = post("/v1/applications", &json!({ "name": name }));
    assert_eq!(made.status, 201, "making {name}\n{}", made.describe());
    let body = crate::api::version_body_declaring(&crate::vm::fixture_bundle(file), declared);
    let sent = crate::sessions::send_tool_version_verified(at, admin, name, &body);
    assert_eq!(
        sent.status,
        201,
        "sending {name}'s Version\n{}",
        sent.describe()
    );
    let shared = post(
        &format!("/v1/applications/{name}/sharing"),
        &json!({ "add": [{ "everyone": true }] }),
    );
    assert_eq!(shared.status, 200, "sharing {name}\n{}", shared.describe());
}

/// One call of `fixtures/operations.js` deployed as `application`, made by
/// this browser (which has a platform session): the host's answer as the
/// code was handed it.
pub fn operation_in_browser(
    at: &Installation,
    browser: &mut crate::browser::Browser,
    application: &str,
    call: &Value,
) -> Value {
    // The Application's own cookie, by the way of `/_vm/session`.
    browser.navigate(&at.app_url(application, "/"));
    let url = at.app_url(application, "/");
    let request = browser
        .request("POST", &url)
        .json(&json!({ "calls": [call] }));
    let answer = browser.send(&url, &request);
    assert_eq!(answer.status, 200, "{}", answer.describe());
    answer.json()["answers"][0].clone()
}

/// The `directory` of a connection to the [`Google`] stand-in with `key`,
/// its file written into `holder`'s folder for the tool, and `subject`.
pub fn google_directory(
    key: &GoogleKey,
    google: &Google,
    holder: &crate::tool::Machine,
    subject: Option<&str>,
) -> Directory {
    let path = key.write_into(holder.root(), &google.token_uri());
    Directory::google(
        key.file_json(&google.token_uri()),
        Some(&path),
        subject,
        &google.endpoint(),
    )
}
