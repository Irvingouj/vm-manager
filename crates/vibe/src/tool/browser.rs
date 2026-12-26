//! `vibe sign-in` through the Builder's browser (blackbox/CONTRACT.md, "The
//! tool signs in through the browser, and OIDC is connected from the tool:
//! Signing the tool in").
//!
//! - A **verifier** of 256 random bits is made and kept in memory only; its
//!   **challenge** (`BASE64URL(SHA-256(verifier))`) goes through the
//!   browser.
//! - With a browser: a listener on `127.0.0.1:<a free port>`, and the
//!   address `<sign-in address>/tool?challenge=&port=&machine=` opened with
//!   `BROWSER` (the address its last argument) or the system's own command.
//!   The command is not waited for (it may be the browser itself): its
//!   handle is held while the tool runs, its ending watched beside the
//!   listener (a failure is said on standard error), and one still running
//!   when the sign-in ends is left running. Without one: the address
//!   without a port and the check code (crate::oidc::tool::check_code) on
//!   standard error.
//! - Then `POST /v1/tool-sign-ins`, each waited for [`POLL_WAIT`] at most,
//!   all within `--timeout`. Without a port: every [`POLL_EVERY`]. With a
//!   port: only with a grant the port was given, at once when the browser
//!   reaches it, then every [`POLL_EVERY`] with that grant; never without
//!   one, so a sign-in confirmed elsewhere under the same challenge and no
//!   port does not sign this tool in.
//! - The listener takes one connection at a time, reads its head (at most
//!   [`MAX_REQUEST_BYTES`]) within [`REQUEST_WAIT`], looks only at the first
//!   line, takes only `GET /?grant=<...>`, answers one small page (the one
//!   theme of the platform's pages, crate::theme, with the platform's own
//!   policy, `theme::OWN_POLICY`) and closes. It ends
//!   with the command.
//! - The verifier and the grant are [`Secret`]s, which do not print; each
//!   body that carries them is bytes sent once.

use std::convert::Infallible;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::header::{CONTENT_TYPE, HeaderValue, REFERRER_POLICY};
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Method, Request, Response, StatusCode};
use hyper_util::rt::{TokioIo, TokioTimer};
use parking_lot::Mutex;
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};
use tokio::sync::oneshot;
use tokio::time::Instant;
use url::{Url, form_urlencoded};

use super::client::{self, Installation, Reply, Sign};
use super::{Ending, Exit, failed, json_of, not_success, refusal, unexpected};
use crate::answer::RefusalReason;
use crate::api_path::ApiPath;
use crate::credentials::secret::Secret;
use crate::oidc::path::OidcPattern;
use crate::oidc::tool::{check_code, shown_code};
use crate::oidc::under_way::MAX_MACHINE;
use crate::open::Open;
use crate::scheme::Scheme;
use maud::html;

use crate::theme::{self, Icon, Layout, Mark, Place};
use crate::tool_credentials::MAX_PRESENTED;

/// How often the installation is asked whether the sign-in was confirmed.
pub const POLL_EVERY: Duration = Duration::from_secs(2);

/// The longest one such question is waited for (and never past the
/// deadline).
pub const POLL_WAIT: Duration = Duration::from_secs(10);

/// The most read of a request's head at the tool's port: a browser sends
/// there the cookies other programs on 127.0.0.1 set. A longer head is
/// answered `404` without being read to its end.
pub const MAX_REQUEST_BYTES: usize = 64 * 1024;

/// The longest a request to the tool's port may take to arrive, and its
/// answer to be written.
pub const REQUEST_WAIT: Duration = Duration::from_secs(5);

/// Whether the sign-in opens a browser on this machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opening {
    /// It does, when one can be found.
    Browser,
    /// It does not: the address and a check code are shown.
    AddressOnly,
}

/// A sign-in through the browser to the installation `at`, whose sign-in
/// address is `sign_in_address`; `opening` and `timeout` as given. The
/// answer of `POST /v1/tool-sign-ins` once confirmed (the credential, once).
pub async fn sign_in(
    at: &Installation<'_>,
    sign_in_address: &str,
    opening: Opening,
    timeout: Duration,
) -> Result<Open, Ending> {
    let deadline = Instant::now() + timeout;
    let base = Url::parse(sign_in_address)
        .ok()
        .filter(|u| Scheme::of(u.scheme()).is_some() && u.host_str().is_some())
        .ok_or_else(|| unexpected(*at, "the sign-in address it gave is not one"))?;
    let verifier = Secret::random().ok_or_else(|| {
        Ending::new(
            Exit::Failed,
            "failed",
            "the operating system gave no randomness: run the command again".into(),
        )
    })?;
    let challenge = verifier.digest();
    let challenge_text = URL_SAFE_NO_PAD.encode(challenge);
    let machine = machine_name();
    let opener = if opening == Opening::AddressOnly {
        None
    } else {
        opener()
    };
    let listener = match opener {
        Some(_) => Some(
            TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
                .await
                .map_err(|e| cannot_listen(&e))?,
        ),
        None => None,
    };
    let port = match &listener {
        Some(listener) => Some(listener.local_addr().map_err(|e| cannot_listen(&e))?.port()),
        None => None,
    };
    let address = tool_address(&base, &challenge_text, port, &machine);
    // The browser command's handle, held while the tool runs and dropped
    // (not killed) at its end: a browser still running is the person's.
    let mut opened: Option<Child> = None;
    match (opener, port) {
        (Some(opener), Some(_)) => {
            super::say_on_stderr(&format!(
                "Opening your browser to sign the tool in. If it does not open, open this address on this computer:\n{address}\n"
            ));
            opened = open(opener, address.as_str());
        }
        _ => {
            super::say_on_stderr(&format!(
                "Open this address in a browser, on any device, and sign in:\n{address}\nWhen the page asks for it, type this check code: {}\n",
                shown_code(&check_code(&challenge))
            ));
        }
    }
    let with_port = listener.is_some();
    let mut grant: Option<Secret> = None;
    let mut next_poll = Instant::now();
    loop {
        // With a port, asked only once the port was given a grant.
        let may_poll = !with_port || grant.is_some();
        let reached = tokio::select! {
            () = tokio::time::sleep_until(deadline) => {
                return Err(not_finished(at, &address, timeout));
            }
            () = tokio::time::sleep_until(next_poll), if may_poll => Reached::Poll,
            ended = ended(&mut opened) => Reached::Opener(ended),
            accepted = accept(listener.as_ref()) => Reached::Browser(accepted),
        };
        match reached {
            Reached::Opener(ended) => {
                opened = None;
                match ended {
                    Ok(status) if status.success() => {}
                    Ok(status) => super::say_on_stderr(&format!(
                        "The command that opens the browser ended with {status}: open the address above yourself if no browser opened."
                    )),
                    Err(error) => super::say_on_stderr(&format!(
                        "The command that opens the browser could not be waited for ({error}): open the address above yourself if no browser opened."
                    )),
                }
            }
            Reached::Poll => {
                next_poll = Instant::now() + POLL_EVERY;
                if let Some(made) = poll(at, &verifier, grant.as_ref(), deadline).await? {
                    return Ok(made);
                }
                if Instant::now() >= deadline {
                    return Err(not_finished(at, &address, timeout));
                }
            }
            Reached::Browser(stream) => {
                let mut met = Meeting::begin(stream);
                let Some(given) = met.grant().await else {
                    met.finish().await;
                    continue;
                };
                grant = Some(given);
                // Asked at once, before the browser is answered: the page
                // says what came of it.
                let made = poll(at, &verifier, grant.as_ref(), deadline).await;
                match made {
                    Ok(Some(made)) => {
                        met.answer(Said::SignedIn).await;
                        return Ok(made);
                    }
                    Ok(None) => {
                        met.answer(Said::NotYet).await;
                        next_poll = Instant::now() + POLL_EVERY;
                    }
                    Err(ending) => {
                        met.answer(Said::Failed).await;
                        return Err(ending);
                    }
                }
            }
        }
    }
}

/// What the loop of [`sign_in`] was woken by.
enum Reached {
    /// Time to ask the installation.
    Poll,
    /// The browser command ended.
    Opener(std::io::Result<std::process::ExitStatus>),
    /// A connection to the tool's port.
    Browser(TcpStream),
}

fn cannot_listen(error: &std::io::Error) -> Ending {
    Ending::new(
        Exit::Failed,
        "failed",
        format!(
            "the tool cannot listen on 127.0.0.1 for the browser ({error}): run the command again, or with --no-browser"
        ),
    )
}

/// The browser command's ending; never, while there is none.
async fn ended(opened: &mut Option<Child>) -> std::io::Result<std::process::ExitStatus> {
    match opened {
        Some(child) => child.wait().await,
        None => std::future::pending().await,
    }
}

/// The machine's host name, at most [`MAX_MACHINE`] bytes, without control
/// characters; `machine` when the system gives none.
fn machine_name() -> String {
    #[cfg(not(target_os = "windows"))]
    let uname = rustix::system::uname();
    #[cfg(not(target_os = "windows"))]
    let name = uname.nodename().to_string_lossy();
    #[cfg(target_os = "windows")]
    let name = whoami::hostname().unwrap_or_default();
    kept_machine_name(&name)
}

/// `name` without control characters, at most [`MAX_MACHINE`] UTF-8 bytes
/// and never part of a character; `machine` when nothing remains.
fn kept_machine_name(name: &str) -> String {
    let mut kept = String::new();
    for c in name.chars().filter(|c| !c.is_control()) {
        if kept.len() + c.len_utf8() > MAX_MACHINE {
            break;
        }
        kept.push(c);
    }
    if kept.trim().is_empty() {
        "machine".to_owned()
    } else {
        kept
    }
}

/// The command that opens the browser, without the address: the words of
/// `BROWSER` when it is set, else the system's own when there is a display.
fn opener() -> Option<Vec<String>> {
    let settings = crate::config::settings();
    if !settings.browser.is_empty() {
        // Copied: the words are handed to a child process once.
        return Some(settings.browser.clone());
    }
    if cfg!(target_os = "macos") {
        return Some(vec!["open".to_owned()]);
    }
    settings.display.then(|| vec!["xdg-open".to_owned()])
}

/// Starts the opener with the address as its last argument, without
/// waiting for it: its handle, or `None` when it could not start (said on
/// standard error; the address is there too).
fn open(opener: Vec<String>, address: &str) -> Option<Child> {
    let mut words = opener.into_iter();
    let program = words.next()?;
    let child = Command::new(program)
        .args(words)
        .arg(address)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
    match child {
        Ok(child) => Some(child),
        Err(error) => {
            super::say_on_stderr(&format!(
                "The browser could not be opened ({error}): open the address above yourself."
            ));
            None
        }
    }
}

/// `<sign-in address>/tool?challenge=&port=&machine=`.
fn tool_address(base: &Url, challenge: &str, port: Option<u16>, machine: &str) -> Url {
    let mut address = base.clone();
    address.set_path(OidcPattern::Tool.word());
    address.set_fragment(None);
    let mut query = form_urlencoded::Serializer::new(String::new());
    query.append_pair("challenge", challenge);
    if let Some(port) = port {
        query.append_pair("port", &port.to_string());
    }
    query.append_pair("machine", machine);
    address.set_query(Some(&query.finish()));
    address
}

/// The next connection to the listener; never, without one.
async fn accept(listener: Option<&TcpListener>) -> TcpStream {
    match listener {
        Some(listener) => match listener.accept().await {
            Ok((stream, _)) => stream,
            // Not a browser that can be answered: wait on.
            Err(_) => std::future::pending().await,
        },
        None => std::future::pending().await,
    }
}

/// What a page the tool serves on the loopback address says.
#[derive(Clone, Copy)]
enum Said {
    /// The sign-in is the tool's.
    SignedIn,
    /// An answer that is not for the sign-in the tool waits for.
    NotYet,
    /// The tool could not finish.
    Failed,
    /// Anything but `GET /?grant=<...>`.
    NotHere,
}

/// The page of `said`, dressed by the one theme (crate::theme): no form,
/// no link, nothing loaded.
fn page(said: Said) -> String {
    let (title, main) = match said {
        Said::SignedIn => (
            "Signed in",
            html! {
                (theme::state_title(Mark::Ok, Icon::Check, "The tool is signed in"))
                p role="status" { "You can close this page and go back to the tool." }
            },
        ),
        Said::NotYet => (
            "Not signed in",
            html! {
                (theme::state_title(Mark::Error, Icon::Cross, "The tool is not signed in"))
                p { "This answer is not for the sign-in the tool is waiting for. Run " code { "vibe sign-in" } " again if it has ended." }
            },
        ),
        Said::Failed => (
            "Not signed in",
            html! {
                (theme::state_title(
                    Mark::Error,
                    Icon::Cross,
                    "The tool could not finish signing in",
                ))
                p { "See what the tool says, then run " code { "vibe sign-in" } " again." }
            },
        ),
        Said::NotHere => (
            "Not here",
            html! {
                (theme::state_title(Mark::Info, Icon::Unknown, "Nothing is here"))
                p.soft { "This address is the tool's own, for the sign-in it is waiting for." }
            },
        ),
    };
    theme::page(title, Place::Tool, Layout::Card, &main).into_string()
}

/// The grant of `GET /?grant=<...>`: only that request, a query of exactly
/// one `grant` whose value is 1 to [`MAX_PRESENTED`] characters of
/// `A-Z a-z 0-9 - _`; `None` for anything else.
fn grant_of(request: &Request<Incoming>) -> Option<Secret> {
    // Origin-form only (`GET /?grant=..`): a target with a scheme or an
    // authority (`GET http://x/?grant=..`) is not what the browser sends
    // here, and hyper would accept it.
    if request.method() != Method::GET
        || request.uri().path() != "/"
        || request.uri().scheme().is_some()
        || request.uri().authority().is_some()
    {
        return None;
    }
    let mut grant: Option<Secret> = None;
    for (name, value) in form_urlencoded::parse(request.uri().query()?.as_bytes()) {
        if name == "grant" {
            if grant.is_some() {
                return None;
            }
            grant = Some(Secret::from_text(value.into_owned()));
        }
    }
    grant.filter(|g| {
        let g = g.expose();
        !g.is_empty()
            && g.len() <= MAX_PRESENTED
            && g.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    })
}

/// The page of `said` as an answer with `status`: the one theme's page and
/// the platform's own headers (crate::theme::own_headers), nothing loaded.
fn answer_of(status: StatusCode, said: Said) -> Response<Full<Bytes>> {
    let mut response = Response::new(Full::new(Bytes::from(page(said))));
    *response.status_mut() = status;
    response.headers_mut().insert(
        CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    theme::own_headers(response.headers_mut());
    // The tool's own value, not the platform's `same-origin`: the address of
    // this page carries the grant, and nothing of it may be sent on to
    // another site as a referrer. It was `no-referrer` before the page was
    // served by hyper, and a refactor does not change a security property.
    response
        .headers_mut()
        .insert(REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

/// One connection to the tool's port, served by hyper as the local run's
/// are: one request (`keep_alive` is off, so the connection closes after
/// its answer), its head read within [`REQUEST_WAIT`] and
/// [`MAX_REQUEST_BYTES`]. The service takes the grant out of the request,
/// hands it to [`Meeting::grant`] and waits for what the tool says of it;
/// anything else it answers `404` at once. The connection is driven by the
/// caller (nothing is spawned): a browser that does not take its answer is
/// not waited for past [`REQUEST_WAIT`].
struct Meeting {
    connection: Pin<Box<dyn Future<Output = Result<(), hyper::Error>> + Send>>,
    given: oneshot::Receiver<Secret>,
    says: Option<oneshot::Sender<Said>>,
}

impl Meeting {
    fn begin(stream: TcpStream) -> Self {
        let (given_tx, given) = oneshot::channel::<Secret>();
        let (says, said_rx) = oneshot::channel::<Said>();
        // One request a connection: the channels are taken by the first.
        let state = Arc::new(Mutex::new(Some((given_tx, said_rx))));
        let service = service_fn(move |request: Request<Incoming>| {
            let state = Arc::clone(&state);
            async move {
                let taken = state.lock().take();
                let answer = match (taken, grant_of(&request)) {
                    (Some((given_tx, said_rx)), Some(grant)) => {
                        drop(given_tx.send(grant));
                        // The tool did not say (it ended): the page of a
                        // failure.
                        let said = said_rx.await.unwrap_or(Said::Failed);
                        answer_of(StatusCode::OK, said)
                    }
                    _ => answer_of(StatusCode::NOT_FOUND, Said::NotHere),
                };
                Ok::<_, Infallible>(answer)
            }
        });
        let connection = http1::Builder::new()
            .keep_alive(false)
            .max_buf_size(MAX_REQUEST_BYTES)
            .timer(TokioTimer::new())
            .header_read_timeout(REQUEST_WAIT)
            .serve_connection(TokioIo::new(stream), service);
        Self {
            connection: Box::pin(connection),
            given,
            says: Some(says),
        }
    }

    /// The grant the browser brought, `None` when it brought none (it was
    /// answered `404`, or the connection ended or took too long).
    async fn grant(&mut self) -> Option<Secret> {
        let given = &mut self.given;
        tokio::select! {
            grant = given => grant.ok(),
            _ = &mut self.connection => None,
            () = tokio::time::sleep(REQUEST_WAIT) => None,
        }
    }

    /// Lets the connection write what it has (the `404`), within
    /// [`REQUEST_WAIT`].
    async fn finish(&mut self) {
        drop(tokio::time::timeout(REQUEST_WAIT, &mut self.connection).await);
    }

    /// Says `said` of the grant, and lets the answer be written.
    async fn answer(&mut self, said: Said) {
        if let Some(says) = self.says.take() {
            says.send(said).ok();
        }
        self.finish().await;
    }
}

/// The body of `POST /v1/tool-sign-ins` (read by `oidc::tool::TakeBody`):
/// the verifier and, once the browser handed it over, the grant, each
/// written only by `hidden::store`.
#[derive(serde::Serialize)]
struct SignInBody<'a> {
    #[serde(serialize_with = "crate::hidden::store")]
    verifier: &'a crate::hidden::HiddenText,
    #[serde(
        serialize_with = "crate::hidden::store_any",
        skip_serializing_if = "Option::is_none"
    )]
    grant: Option<&'a crate::hidden::HiddenText>,
}

/// `POST /v1/tool-sign-ins`: the answer on `201`, `None` while it is not
/// confirmed. Never waited for past `deadline`.
async fn poll(
    at: &Installation<'_>,
    verifier: &Secret,
    grant: Option<&Secret>,
    deadline: Instant,
) -> Result<Option<Open>, Ending> {
    // The body is bytes sent once; it is never printed or kept.
    let body = serde_json::to_vec(&SignInBody {
        verifier: verifier.hidden(),
        grant: grant.map(Secret::hidden),
    })
    .map_err(|_| {
        Ending::new(
            Exit::Failed,
            "unexpected-answer",
            "the request could not be written: run the command again".to_owned(),
        )
    })?;
    let wait = deadline
        .saturating_duration_since(Instant::now())
        .min(POLL_WAIT);
    if wait.is_zero() {
        return Ok(None);
    }
    let reply = client::send_waiting(
        at,
        Method::POST,
        &ApiPath::ToolSignIns.target(),
        Sign::Anyone,
        Some(Bytes::from(body)),
        wait,
    )
    .await;
    let reply: Reply = match reply {
        Ok(reply) => reply,
        // Late: asked again at the next poll, or ended at the deadline.
        Err(client::Failure::Unreachable(_)) if Instant::now() >= deadline => return Ok(None),
        Err(failure) => return Err(failed(*at, failure)),
    };
    match reply.status {
        StatusCode::CREATED => json_of(*at, reply.json).map(Some),
        _ if is_pending(&reply) => Ok(None),
        _ => Err(not_success(*at, &reply)),
    }
}

/// Whether the answer says the sign-in is not confirmed yet (`409
/// sign-in-not-confirmed`): the poll asks again.
fn is_pending(reply: &Reply) -> bool {
    reply.status == StatusCode::CONFLICT
        && refusal(reply).is_some_and(|refusal| refusal.is(RefusalReason::SignInNotConfirmed))
}

/// `sign-in-not-finished`: the address again and the command to run.
fn not_finished(at: &Installation<'_>, address: &Url, timeout: Duration) -> Ending {
    Ending::new(
        Exit::Refused,
        "sign-in-not-finished",
        format!(
            "the sign-in was not finished within {} seconds: nobody confirmed it at {address} (nothing was kept). When you are ready, run `vibe sign-in {}` again and answer in the browser",
            timeout.as_secs(),
            at.options()
        ),
    )
}

#[cfg(test)]
mod poll_tests {
    use hyper::StatusCode;
    use serde_json::json;

    use super::super::client::Reply;
    use super::is_pending;

    fn pending(status: StatusCode, json: Option<serde_json::Value>) -> bool {
        is_pending(&Reply {
            status,
            json: json.map(crate::open::Open::from),
        })
    }

    #[test]
    fn a_sign_in_not_confirmed_yet_is_asked_again() {
        let wire = json!({"error": {"reason": "sign-in-not-confirmed", "message": "m"}});
        assert!(pending(StatusCode::CONFLICT, Some(wire)));
    }

    #[test]
    fn any_other_answer_is_an_ending() {
        let other = json!({"error": {"reason": "sign-in-expired", "message": "m"}});
        assert!(!pending(StatusCode::CONFLICT, Some(other)));
        // The same reason under another status, or no envelope at all.
        let wire = json!({"error": {"reason": "sign-in-not-confirmed", "message": "m"}});
        assert!(!pending(StatusCode::BAD_REQUEST, Some(wire)));
        assert!(!pending(StatusCode::CONFLICT, Some(json!({"error": "x"}))));
        assert!(!pending(StatusCode::CONFLICT, None));
    }

    #[test]
    fn the_body_holds_the_verifier_and_the_grant_once_there_is_one() {
        use crate::credentials::secret::Secret;
        let verifier = Secret::from_text("v".to_owned());
        let grant = Secret::from_text("g".to_owned());
        let body = |grant: Option<&Secret>| {
            serde_json::to_string(&super::SignInBody {
                verifier: verifier.hidden(),
                grant: grant.map(Secret::hidden),
            })
            .unwrap()
        };
        assert_eq!(body(None), r#"{"verifier":"v"}"#);
        assert_eq!(body(Some(&grant)), r#"{"verifier":"v","grant":"g"}"#);
    }
}

#[cfg(test)]
mod port_tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    /// What a browser gets from the tool's port for `head` and the grant the
    /// tool took from it: the raw answer text and the grant. `said` is what
    /// the tool says when a grant was given.
    async fn meet(head: String, said: Said) -> (String, Option<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        #[expect(
            clippy::disallowed_methods,
            reason = "test: the handle is awaited below for the text the browser got"
        )]
        let client = tokio::spawn(async move {
            let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
            stream.write_all(head.as_bytes()).await.unwrap();
            let mut text = Vec::new();
            drop(stream.read_to_end(&mut text).await);
            String::from_utf8_lossy(&text).into_owned()
        });
        let stream = accept(Some(&listener)).await;
        let mut met = Meeting::begin(stream);
        let grant = match met.grant().await {
            Some(grant) => {
                met.answer(said).await;
                Some(grant)
            }
            None => {
                met.finish().await;
                None
            }
        };
        let text = client.await.unwrap();
        (text, grant.map(|g| g.expose().to_owned()))
    }

    fn get(target: &str, extra: &str) -> String {
        format!("GET {target} HTTP/1.1\r\nHost: 127.0.0.1\r\n{extra}Connection: close\r\n\r\n")
    }

    fn status_of(text: &str) -> &str {
        text.lines().next().unwrap_or("")
    }

    #[tokio::test]
    async fn a_grant_is_taken_and_the_page_says_what_came_of_it() {
        let (text, grant) = meet(get("/?grant=abc-DEF_123", ""), Said::SignedIn).await;
        assert_eq!(grant.as_deref(), Some("abc-DEF_123"));
        assert!(status_of(&text).starts_with("HTTP/1.1 200"), "{text}");
        assert!(text.contains("The tool is signed in"), "{text}");
        let lower = text.to_ascii_lowercase();
        assert!(
            lower.contains("content-type: text/html; charset=utf-8"),
            "{text}"
        );
        assert!(lower.contains("cache-control: no-store"), "{text}");
        assert!(lower.contains("x-content-type-options: nosniff"), "{text}");
        assert!(lower.contains("referrer-policy: no-referrer\r\n"), "{text}");
        assert!(lower.contains("connection: close"), "{text}");
        assert!(lower.contains("content-length:"), "{text}");
        assert!(
            lower
                .contains("content-security-policy: default-src 'none'; style-src 'unsafe-inline'"),
            "{text}"
        );
        let (text, _) = meet(get("/?grant=abc", ""), Said::NotYet).await;
        assert!(text.contains("The tool is not signed in"), "{text}");
        let (text, _) = meet(get("/?grant=abc", ""), Said::Failed).await;
        assert!(text.contains("could not finish signing in"), "{text}");
    }

    #[tokio::test]
    async fn anything_but_get_with_one_good_grant_is_404_and_gives_no_grant() {
        let cases = [
            get("/other?grant=abc", ""),
            get("http://x/?grant=abc", ""),
            get("http://127.0.0.1/?grant=abc", ""),
            "POST /?grant=abc HTTP/1.1\r\nHost: x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned(),
            get("/", ""),
            get("/?", ""),
            get("/?grant=", ""),
            get("/?grant=a&grant=b", ""),
            get("/?grant=a%20b", ""),
            get(&format!("/?grant={}", "a".repeat(10_000)), ""),
            get("/?other=abc", ""),
        ];
        for head in cases {
            let shown = head.chars().take(60).collect::<String>();
            let (text, grant) = meet(head, Said::SignedIn).await;
            assert_eq!(grant, None, "{shown}");
            assert!(
                status_of(&text).starts_with("HTTP/1.1 404"),
                "{shown}: {text}"
            );
            assert!(text.contains("Nothing is here"), "{shown}: {text}");
        }
    }

    #[tokio::test]
    async fn a_head_of_up_to_64_kib_is_read() {
        for kib in [12_usize, 60] {
            let cookie = format!("Cookie: c={}\r\n", "x".repeat(kib * 1024));
            let (text, grant) = meet(get("/?grant=g1", &cookie), Said::SignedIn).await;
            assert_eq!(grant.as_deref(), Some("g1"), "{kib} KiB");
            assert!(status_of(&text).starts_with("HTTP/1.1 200"), "{kib} KiB");
        }
    }
}
