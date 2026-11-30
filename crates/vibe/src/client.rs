//! The one home of the parts every HTTP/1.1 client call of the program is
//! made of (AGENTS.md, rule 25; docs/adr/0033): TLS with the trust passed in,
//! hyper's client handshake, the connection driven beside the answer, and an
//! answer's body read up to a bound.
//!
//! What differs between the callers stays theirs, and is a parameter here
//! or what the caller does around these functions:
//!
//! - **the address.** The identity provider's is dialled by name
//!   (`oidc::http`); an Application's outbound call connects to an address
//!   that was resolved and judged, never to the name (`outbound::wire`), so
//!   the check and the connection cannot see two different answers. Neither
//!   goes through a connector abstraction: `hyper-util`'s legacy client is
//!   not enabled in the lock and would add a package, and its pool and
//!   redirects are what neither caller wants.
//! - **the bounds.** Each caller has its own time and size bounds
//!   ([`Limits`] for the head's; `max` for a whole body), and is ended by its
//!   own timeout around these functions: nothing here waits without the
//!   caller's.
//! - **what an error says.** [`Handshake`] and [`BodyError`] are mapped by
//!   the caller into its own kinds.
//!
//! The tool's calls (`tool/client.rs`, `tool/local/download.rs`,
//! `tool/local/control.rs`) are made of the same parts.

use std::io;
use std::sync::Arc;

use bytes::Bytes;
use http_body_util::{BodyExt, Limited};
use hyper::body::Body;
use hyper::client::conn::http1::{Builder, Connection, SendRequest};
use hyper_util::rt::TokioIo;
use rustls::ClientConfig;
use rustls::pki_types::ServerName;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio_rustls::TlsConnector;
use tokio_rustls::client::TlsStream;

/// The bounds of an answer's head, when the caller sets them.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// The most headers.
    pub max_headers: usize,
    /// The most bytes buffered for a head.
    pub max_buf: usize,
}

/// TLS on `stream` to `name`, with the trust of `config`. The caller bounds
/// the time and says what a failure means (the identity provider's
/// certificate refusal is told apart from the rest by the caller).
pub async fn tls<S>(
    config: &Arc<ClientConfig>,
    name: ServerName<'static>,
    stream: S,
) -> io::Result<TlsStream<S>>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    TlsConnector::from(Arc::clone(config))
        .connect(name, stream)
        .await
}

/// The client handshake of HTTP/1.1 on `io`: the sender of requests and the
/// connection, which the caller drives (see [`crate::http_drive`]) so that
/// nothing is spawned.
pub async fn handshake<T, B>(
    io: T,
    limits: Option<Limits>,
) -> Result<Handshaken<T, B>, hyper::Error>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    B: Body + Send + 'static,
    B::Data: Send,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let mut builder = Builder::new();
    if let Some(limits) = limits {
        builder
            .max_headers(limits.max_headers)
            .max_buf_size(limits.max_buf);
    }
    let (sender, connection) = builder.handshake(TokioIo::new(io)).await?;
    Ok(Handshaken { sender, connection })
}

/// What a handshake made: the sender of requests and the connection, which
/// the caller drives.
pub struct Handshaken<T, B>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    B: Body + Send + 'static,
    B::Data: Send,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    pub sender: SendRequest<B>,
    pub connection: Connection<TokioIo<T>, B>,
}

/// Why a call's answer could not be read whole.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Whole {
    /// The connection or the exchange failed (handshake, send, the body's
    /// reading).
    #[error("the exchange failed")]
    Failed,
    /// The body is longer than the bound.
    #[error("the answer's body is larger than the bound")]
    TooLarge,
}

/// An answer: its status and its whole body.
#[derive(Debug)]
pub struct Answered {
    pub status: u16,
    pub body: Bytes,
}

/// The one request on `io` and its answer read whole, up to `max` bytes of
/// body; the connection is driven beside the answer and dropped with this
/// future. The caller puts its own timeout around it.
pub async fn exchange_whole<T, B>(
    io: T,
    request: hyper::Request<B>,
    max: usize,
) -> Result<Answered, Whole>
where
    T: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    B: Body + Send + 'static,
    B::Data: Send,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    let Handshaken {
        mut sender,
        connection,
    } = handshake(io, None).await.map_err(|_| Whole::Failed)?;
    let answer = async {
        let response = sender
            .send_request(request)
            .await
            .map_err(|_| Whole::Failed)?;
        let status = response.status().as_u16();
        let body = read_bounded(response.into_body(), max).await?;
        Ok(Answered { status, body })
    };
    crate::http_drive::until_answered(connection, answer).await
}

/// `body` read whole, up to `max` bytes; one that is longer is
/// [`Whole::TooLarge`].
pub async fn read_bounded<B>(body: B, max: usize) -> Result<Bytes, Whole>
where
    B: Body,
    B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
{
    Limited::new(body, max)
        .collect()
        .await
        .map(http_body_util::Collected::to_bytes)
        .map_err(|error| {
            if error.is::<http_body_util::LengthLimitError>() {
                Whole::TooLarge
            } else {
                Whole::Failed
            }
        })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use http_body_util::Full;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpStream};

    use super::*;

    /// A server that reads one request and writes `reply` whole, ended
    /// with this value.
    struct Serving {
        address: std::net::SocketAddr,
        _task: Aborted,
    }

    /// The server's handle, aborted when dropped. Not `crate::task`'s
    /// `OwnedTask`: `client` comes before `task` in the module order
    /// (docs/architecture/module-map.md).
    struct Aborted(tokio::task::JoinHandle<()>);

    impl Drop for Aborted {
        fn drop(&mut self) {
            self.0.abort();
        }
    }

    async fn serving(reply: Vec<u8>) -> Serving {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        #[expect(
            clippy::disallowed_methods,
            reason = "test: the handle is held by `Aborted`, which ends the server with the test"
        )]
        let task = Aborted(tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut seen = [0_u8; 1024];
            drop(stream.read(&mut seen).await);
            stream.write_all(&reply).await.unwrap();
            drop(stream.shutdown().await);
        }));
        Serving {
            address,
            _task: task,
        }
    }

    fn request() -> hyper::Request<Full<Bytes>> {
        hyper::Request::builder()
            .uri("/")
            .header("host", "x")
            .body(Full::new(Bytes::new()))
            .unwrap()
    }

    async fn call(reply: &str, max: usize) -> Result<Answered, Whole> {
        let server = serving(reply.as_bytes().to_vec()).await;
        let stream = TcpStream::connect(server.address).await.unwrap();
        tokio::time::timeout(
            Duration::from_secs(5),
            exchange_whole(stream, request(), max),
        )
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn an_answer_within_the_bound_is_read_whole_with_its_status() {
        let answered = call("HTTP/1.1 201 Created\r\ncontent-length: 5\r\n\r\nhello", 5)
            .await
            .unwrap();
        assert_eq!(answered.status, 201);
        assert_eq!(&answered.body[..], b"hello");
    }

    #[tokio::test]
    async fn an_answer_past_the_bound_is_too_large_and_not_cut() {
        let answer = call("HTTP/1.1 200 OK\r\ncontent-length: 6\r\n\r\nhello!", 5).await;
        assert_eq!(answer.unwrap_err(), Whole::TooLarge);
    }

    #[tokio::test]
    async fn a_peer_that_does_not_speak_http_is_a_failed_exchange() {
        let answer = call("not http at all\r\n\r\n", 5).await;
        assert_eq!(answer.unwrap_err(), Whole::Failed);
    }

    #[tokio::test]
    async fn the_head_bounds_are_the_callers() {
        let server = serving(
            b"HTTP/1.1 200 OK\r\na: 1\r\nb: 2\r\nc: 3\r\ncontent-length: 0\r\n\r\n".to_vec(),
        )
        .await;
        let stream = TcpStream::connect(server.address).await.unwrap();
        let Handshaken {
            mut sender,
            connection,
        } = handshake::<_, Full<Bytes>>(
            stream,
            Some(Limits {
                max_headers: 2,
                max_buf: 8192,
            }),
        )
        .await
        .unwrap();
        let answer = async { sender.send_request(request()).await };
        let error = crate::http_drive::until_answered(connection, answer)
            .await
            .unwrap_err();
        assert!(error.is_parse_too_large() || error.is_parse(), "{error}");
    }
}
