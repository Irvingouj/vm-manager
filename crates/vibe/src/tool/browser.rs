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
//!   theme of the platform's pages, crate::theme, with the policy
//!   `default-src 'none'; style-src 'unsafe-inline'`) and closes. It ends
//!   with the command.
//! - The verifier and the grant are [`Secret`]s, which do not print; each
//!   body that carries them is bytes sent once.

use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use hyper::{Method, StatusCode};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::process::{Child, Command};
use tokio::time::Instant;
use url::{Url, form_urlencoded};

use super::client::{self, Installation, Reply, Sign};
use super::{Ending, Exit, failed, json_of, not_success, refusal, unexpected};
use crate::credentials::secret::Secret;
use crate::oidc::tool::{check_code, shown_code};
use crate::oidc::under_way::MAX_MACHINE;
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

/// A sign-in through the browser to the installation `at`, whose sign-in
/// address is `sign_in_address`; `no_browser` and `timeout` as given. The
/// answer of `POST /v1/tool-sign-ins` once confirmed (the credential, once).
pub async fn sign_in(
    at: &Installation<'_>,
    sign_in_address: &str,
    no_browser: bool,
    timeout: Duration,
) -> Result<Value, Ending> {
    let deadline = Instant::now() + timeout;
    let base = Url::parse(sign_in_address)
        .ok()
        .filter(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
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
    let opener = if no_browser { None } else { opener() };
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
            Reached::Browser(mut stream) => {
                let Some(given) = read_grant(&mut stream).await else {
                    answer(&mut stream, "404 Not Found", Said::NotHere).await;
                    continue;
                };
                grant = Some(given);
                // Asked at once, before the browser is answered: the page
                // says what came of it.
                let made = poll(at, &verifier, grant.as_ref(), deadline).await;
                match made {
                    Ok(Some(made)) => {
                        answer(&mut stream, "200 OK", Said::SignedIn).await;
                        return Ok(made);
                    }
                    Ok(None) => {
                        answer(&mut stream, "200 OK", Said::NotYet).await;
                        next_poll = Instant::now() + POLL_EVERY;
                    }
                    Err(ending) => {
                        answer(&mut stream, "200 OK", Said::Failed).await;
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
    let uname = rustix::system::uname();
    let name = uname.nodename().to_string_lossy();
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
    if let Some(browser) = std::env::var_os("BROWSER") {
        let words: Vec<String> = browser
            .to_string_lossy()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        if !words.is_empty() {
            return Some(words);
        }
    }
    if cfg!(target_os = "macos") {
        return Some(vec!["open".to_owned()]);
    }
    let display = ["DISPLAY", "WAYLAND_DISPLAY"]
        .iter()
        .any(|name| std::env::var_os(name).is_some_and(|v| !v.is_empty()));
    display.then(|| vec!["xdg-open".to_owned()])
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
    address.set_path("/tool");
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

/// The grant of `GET /?grant=<...>`, the head read within
/// [`REQUEST_WAIT`] and [`MAX_REQUEST_BYTES`]; `None` for anything else.
/// Only the first line is looked at, but the whole head is read before the
/// answer, so that nothing the browser sent is left unread when the socket
/// closes (which would reset the connection under the answer).
async fn read_grant(stream: &mut TcpStream) -> Option<Secret> {
    let mut read = Vec::new();
    let mut chunk = [0_u8; 8 * 1024];
    let head = tokio::time::timeout(REQUEST_WAIT, async {
        loop {
            let n = stream.read(&mut chunk).await.ok()?;
            if n == 0 {
                return None;
            }
            // Where the end of the head may begin: from three bytes before
            // what was just read.
            let from = read.len().saturating_sub(3);
            read.extend_from_slice(chunk.get(..n)?);
            if read.len() > MAX_REQUEST_BYTES {
                return None;
            }
            if read.get(from..)?.windows(4).any(|w| w == b"\r\n\r\n") {
                let end = read.windows(2).position(|w| w == b"\r\n")?;
                read.truncate(end);
                return Some(read);
            }
        }
    })
    .await
    .ok()??;
    let line = std::str::from_utf8(&head).ok()?;
    let mut parts = line.split(' ');
    let (Some("GET"), Some(target), Some(version), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return None;
    };
    if !version.starts_with("HTTP/1.") {
        return None;
    }
    let query = target.strip_prefix("/?")?;
    let mut grant: Option<Secret> = None;
    for (name, value) in form_urlencoded::parse(query.as_bytes()) {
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

/// Writes one small page and closes, within [`REQUEST_WAIT`]; a browser
/// that does not take it is not waited for.
async fn answer(stream: &mut TcpStream, status: &str, said: Said) {
    let page = page(said);
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'none'; style-src 'unsafe-inline'\r\nX-Content-Type-Options: nosniff\r\nReferrer-Policy: no-referrer\r\nConnection: close\r\n\r\n",
        page.len()
    );
    let written = tokio::time::timeout(REQUEST_WAIT, async {
        stream.write_all(head.as_bytes()).await?;
        stream.write_all(page.as_bytes()).await?;
        stream.flush().await?;
        stream.shutdown().await
    })
    .await;
    drop(written);
}

/// `POST /v1/tool-sign-ins`: the answer on `201`, `None` while it is not
/// confirmed. Never waited for past `deadline`.
async fn poll(
    at: &Installation<'_>,
    verifier: &Secret,
    grant: Option<&Secret>,
    deadline: Instant,
) -> Result<Option<Value>, Ending> {
    // The body is bytes sent once; it is never printed or kept.
    let body = match grant {
        Some(grant) => json!({ "verifier": verifier.expose(), "grant": grant.expose() }),
        None => json!({ "verifier": verifier.expose() }),
    };
    let wait = deadline
        .saturating_duration_since(Instant::now())
        .min(POLL_WAIT);
    if wait.is_zero() {
        return Ok(None);
    }
    let reply = client::send_waiting(
        at,
        Method::POST,
        "/v1/tool-sign-ins",
        Sign::Anyone,
        Some(Bytes::from(body.to_string())),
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
        && refusal(reply).is_some_and(|refusal| refusal.reason == "sign-in-not-confirmed")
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
        is_pending(&Reply { status, json })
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
}
