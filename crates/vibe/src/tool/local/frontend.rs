//! The optional browser half of `vibe dev`. Only the local front can reach
//! this middleware, over a socket inside the run's private scratch folder.

use std::path::PathBuf;
use std::pin::Pin;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::header::{self, HeaderValue};
use hyper::{Method, Request, Response, StatusCode};
use tokio::net::UnixStream;

use super::super::child::{self, Kept};
use super::super::{Ending, Exit};
use super::{page, run};
use crate::client;
use crate::server::Tunnel;

#[derive(Clone, Copy)]
pub(super) enum Mode {
    Static,
    Vite { port: u16 },
}

pub(super) struct Endpoint(PathBuf);

pub(super) struct Process {
    socket: PathBuf,
    // Dropping the run kills the group, including on an interrupted start.
    run: Pin<Box<dyn Future<Output = ()>>>,
}

impl Process {
    pub(super) fn endpoint(&self) -> Endpoint {
        Endpoint(self.socket.clone())
    }

    pub(super) async fn ended(self) {
        self.run.await;
    }
}

pub(super) fn failed() -> Ending {
    Ending::new(
        Exit::Failed,
        "frontend-failed",
        "Vite could not serve browser/index.html. Check the entry and run npm ci to install the project's frontend tools.".into(),
    )
}

pub(super) async fn start(base: &run::Base<'_>) -> Result<Option<Process>, Ending> {
    let Mode::Vite { port } = base.frontend else {
        return Ok(None);
    };
    let socket = base.own.join("v");
    let mut command = tokio::process::Command::new("node");
    command
        .current_dir(base.project)
        .env_clear()
        .env(
            "PATH",
            crate::config::settings()
                .tool_path
                .as_deref()
                .ok_or_else(failed)?,
        )
        .env("HOME", base.own)
        .env("TMPDIR", base.own)
        .args(["--input-type=module", "-e", include_str!("frontend.mjs")])
        .arg(&socket)
        .arg(port.to_string());
    let mut process = Process {
        socket,
        run: Box::pin(async move {
            child::run_command(command, Kept::up_to(0), Kept::up_to(0))
                .await
                .ok();
        }),
    };
    // Probe the transformed entry, not just the existence of the socket.
    let ready = crate::wait::forever(Duration::from_millis(40), async || {
        let io = UnixStream::connect(&process.socket).await.ok()?;
        let request = Request::builder()
            .uri("/")
            .header(header::HOST, "localhost")
            .header(header::ACCEPT, super::dev::HTML_MIME)
            .body(Full::new(Bytes::new()))
            .ok()?;
        Some(
            client::exchange_whole(io, request, MAX_FILE)
                .await
                .is_ok_and(|a| a.status == 200),
        )
    });
    tokio::select! {
        () = &mut process.run => Err(failed()),
        result = tokio::time::timeout(Duration::from_secs(30), ready) => {
            if matches!(result, Ok(true)) { Ok(Some(process)) } else { Err(failed()) }
        }
    }
}

// One file per admitted connection; never buffer a stream of updates.
const MAX_FILE: usize = 8 * 1024 * 1024;
type Reply = Response<Full<Bytes>>;

impl Endpoint {
    pub(super) async fn answer(&self, request: Request<Incoming>, address: &str) -> Reply {
        if !matches!(*request.method(), Method::GET | Method::HEAD) {
            return page::method_not_allowed();
        }
        if request.uri().authority().is_some() || request.uri().path().starts_with("//") {
            return page::not_found();
        }
        let headers = request.headers();
        let origin = address.trim_end_matches('/');
        let mut origins = headers.get_all(header::ORIGIN).iter();
        let from = origins.next();
        if headers.get_all(header::HOST).iter().count() != 1
            || origins.next().is_some()
            || from.is_some_and(|h| h != origin)
        {
            return page::other_origin();
        }
        if let Some(upgrade) = headers.get(header::UPGRADE)
            && (request.method() != Method::GET
                || request.uri().path() != "/"
                || !upgrade.as_bytes().eq_ignore_ascii_case(b"websocket")
                || !headers.get_all(header::CONNECTION).iter().any(|line| {
                    line.as_bytes()
                        .split(|b| *b == b',')
                        .any(|part| part.trim_ascii().eq_ignore_ascii_case(b"upgrade"))
                })
                || from.is_none()
                || headers
                    .get(header::SEC_WEBSOCKET_PROTOCOL)
                    .is_none_or(|v| v != "vite-hmr"))
        {
            return page::other_origin();
        }
        tokio::time::timeout(Duration::from_secs(15), self.exchange(request))
            .await
            .ok()
            .flatten()
            .unwrap_or_else(|| {
                page::plain(StatusCode::BAD_GATEWAY, "Vite did not answer.\n".into())
            })
    }

    async fn exchange(&self, mut request: Request<Incoming>) -> Option<Reply> {
        // Rebuild the request. Never forward cookies, credentials, arbitrary
        // connection headers, a body, or an authority from the request URI.
        let mut builder = Request::builder()
            .method(request.method())
            .uri(request.uri().path_and_query()?.as_str())
            .header(header::HOST, request.headers().get(header::HOST)?);
        let tunnel = if request.headers().contains_key(header::UPGRADE) {
            builder = builder
                .header(header::CONNECTION, "Upgrade")
                .header(header::UPGRADE, "websocket");
            for field in [
                header::ORIGIN,
                header::SEC_WEBSOCKET_KEY,
                header::SEC_WEBSOCKET_VERSION,
                header::SEC_WEBSOCKET_PROTOCOL,
            ] {
                builder = builder.header(&field, request.headers().get(&field)?);
            }
            Some(request.extensions_mut().remove::<Tunnel>()?)
        } else {
            if let Some(accept) = request.headers().get(header::ACCEPT) {
                builder = builder.header(header::ACCEPT, accept);
            }
            None
        };
        let outgoing = builder.body(Full::new(Bytes::new())).ok()?;
        let io = UnixStream::connect(&self.0).await.ok()?;
        let client::Handshaken {
            mut sender,
            connection,
        } = client::handshake(io, None).await.ok()?;
        let answer = async {
            let response = sender.send_request(outgoing).await.ok()?;
            let mut reply = Response::builder().status(response.status());
            if response.status() == StatusCode::SWITCHING_PROTOCOLS {
                let slot = tunnel?;
                for field in [
                    header::CONNECTION,
                    header::UPGRADE,
                    header::SEC_WEBSOCKET_ACCEPT,
                    header::SEC_WEBSOCKET_PROTOCOL,
                ] {
                    reply = reply.header(&field, response.headers().get(&field)?);
                }
                slot.connect(
                    hyper::upgrade::on(request),
                    hyper::upgrade::on(response).await.ok()?,
                );
                return reply.body(Full::new(Bytes::new())).ok();
            }
            if !response.status().is_success() {
                return Some(page::not_found());
            }
            if let Some(content) = response.headers().get(header::CONTENT_TYPE) {
                reply = reply.header(header::CONTENT_TYPE, content);
            }
            let body = client::read_bounded(response.into_body(), MAX_FILE)
                .await
                .ok()?;
            reply
                .header(header::CACHE_CONTROL, HeaderValue::from_static("no-store"))
                .header("cross-origin-resource-policy", "same-origin")
                .body(Full::new(body))
                .ok()
        };
        crate::http_drive::until_answered(connection.with_upgrades(), answer).await
    }
}
