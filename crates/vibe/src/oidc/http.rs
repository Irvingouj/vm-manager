//! Calls to the identity provider: HTTP/1.1 through hyper's client
//! connection, over TLS (rustls with ring; the authorities of
//! crate::trust: Mozilla's roots compiled in and those of `VIBE_CA_FILE`)
//! for `https`, plain for a loopback `http` issuer (crate::oidc::settings).
//!
//! **Bounds.** Every call, from resolving the name to the last byte of the
//! answer, ends within [`CALL_TIMEOUT`], and by the caller's deadline when
//! it gives one (a renewal's 10 seconds, all its calls together); the
//! answer's body is read up to
//! [`MAX_BODY_BYTES`], and one that is larger is no answer. No redirect is
//! followed. The connection is driven inside the call's own future, so
//! nothing is left running when the call ends, however it ends.
//!
//! What is sent may hold secrets (the client secret, a code, a PKCE
//! verifier, a refresh token); none of it is ever in an error, which says
//! only what kind of failure it was.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http_body_util::Full;
use hyper::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE, HOST, HeaderValue, USER_AGENT};
use hyper::{Method, Request};
use tokio::net::TcpStream;
use tokio::time::Instant;
use url::Url;

use crate::origin::Scheme;
use crate::trust::{ConfigError, Refusal};

/// The longest one call to the identity provider may take, all of it.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(10);

/// The most of an answer's body read.
pub const MAX_BODY_BYTES: usize = 1024 * 1024;

/// Why a call brought no answer that can be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.as_str())]
pub enum Failure {
    /// It could not be connected to, or the connection failed.
    Unreachable,
    /// It did not answer within [`CALL_TIMEOUT`].
    TimedOut,
    /// Its answer is larger than [`MAX_BODY_BYTES`].
    TooLarge,
    /// The TLS handshake failed on its certificate: why, as rustls said it.
    Certificate(Refusal),
}

impl Failure {
    pub fn as_str(self) -> &'static str {
        match self {
            // The log's words are the contract's: a provider whose
            // certificate is not taken is one that cannot be reached.
            Self::Unreachable | Self::Certificate(_) => "unreachable",
            Self::TimedOut => "timed-out",
            Self::TooLarge => "too-large",
        }
    }
}

/// An answer: its status and its body.
pub struct Answer {
    pub status: u16,
    pub body: Bytes,
}

/// A client for the identity provider's addresses.
pub struct Client {
    tls: Arc<rustls::ClientConfig>,
}

impl Client {
    /// The error is a message for the operator. `vibe serve` has built
    /// the trust store at start (crate::trust), so this takes what it built.
    pub fn new() -> Result<Self, ConfigError> {
        Ok(Self {
            tls: crate::trust::client_config()?,
        })
    }

    /// `GET url`, asking for JSON; ended by `deadline` too when given.
    pub async fn get(&self, url: &Url, deadline: Option<Instant>) -> Result<Answer, Failure> {
        self.call(Method::GET, url, None, None, deadline).await
    }

    /// `GET url` with `authorization` (a directory asked with a bearer
    /// token, crate::oidc::directory), asking for JSON; ended by
    /// `deadline` too.
    pub async fn get_authorized(
        &self,
        url: &Url,
        authorization: HeaderValue,
        deadline: Instant,
    ) -> Result<Answer, Failure> {
        self.call(Method::GET, url, None, Some(authorization), Some(deadline))
            .await
    }

    /// `POST url` with a form body, and `authorization` when given; ended
    /// by `deadline` too when given.
    pub async fn post_form(
        &self,
        url: &Url,
        form: String,
        authorization: Option<HeaderValue>,
        deadline: Option<Instant>,
    ) -> Result<Answer, Failure> {
        self.call(Method::POST, url, Some(form), authorization, deadline)
            .await
    }

    async fn call(
        &self,
        method: Method,
        url: &Url,
        form: Option<String>,
        authorization: Option<HeaderValue>,
        deadline: Option<Instant>,
    ) -> Result<Answer, Failure> {
        let own = Instant::now() + CALL_TIMEOUT;
        let ends = deadline.map_or(own, |deadline| deadline.min(own));
        tokio::time::timeout_at(ends, self.exchange(method, url, form, authorization))
            .await
            .map_err(|_| Failure::TimedOut)?
    }

    async fn exchange(
        &self,
        method: Method,
        url: &Url,
        form: Option<String>,
        authorization: Option<HeaderValue>,
    ) -> Result<Answer, Failure> {
        let host = url.host_str().ok_or(Failure::Unreachable)?;
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let tls = url.scheme() == Scheme::Https.word();
        let port = url.port_or_known_default().ok_or(Failure::Unreachable)?;
        let stream = TcpStream::connect((host, port))
            .await
            .map_err(|_| Failure::Unreachable)?;
        let target = match url.query() {
            Some(query) => format!("{}?{query}", url.path()),
            None => url.path().to_owned(),
        };
        let authority = match url.port() {
            Some(port) => format!("{}:{port}", url.host_str().unwrap_or_default()),
            None => url.host_str().unwrap_or_default().to_owned(),
        };
        let mut builder = Request::builder()
            .method(method)
            .uri(target)
            .header(HOST, authority)
            .header(USER_AGENT, "vibe")
            .header(ACCEPT, "application/json");
        if form.is_some() {
            builder = builder.header(CONTENT_TYPE, "application/x-www-form-urlencoded");
        }
        if let Some(mut authorization) = authorization {
            authorization.set_sensitive(true);
            builder = builder.header(AUTHORIZATION, authorization);
        }
        let request = builder
            .body(Full::new(Bytes::from(form.unwrap_or_default())))
            .map_err(|_| Failure::Unreachable)?;
        if tls {
            let name = rustls::pki_types::ServerName::try_from(host.to_owned())
                .map_err(|_| Failure::Unreachable)?;
            let stream = crate::client::tls(&self.tls, name, stream)
                .await
                .map_err(|error| match crate::trust::refusal(&error) {
                    Some(refusal) => Failure::Certificate(refusal),
                    None => Failure::Unreachable,
                })?;
            send(stream, request).await
        } else {
            send(stream, request).await
        }
    }
}

/// The request on one connection, and its answer read whole.
async fn send<T>(io: T, request: Request<Full<Bytes>>) -> Result<Answer, Failure>
where
    T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send + 'static,
{
    match crate::client::exchange_whole(io, request, MAX_BODY_BYTES).await {
        Ok(answered) => Ok(Answer {
            status: answered.status,
            body: answered.body,
        }),
        Err(crate::client::Whole::TooLarge) => Err(Failure::TooLarge),
        Err(crate::client::Whole::Failed) => Err(Failure::Unreachable),
    }
}
