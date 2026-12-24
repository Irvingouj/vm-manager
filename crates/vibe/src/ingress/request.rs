//! HTTP checks that precede all execution resources. The body is untouched
//! until a checked, non-static request consumes its admission.

use std::error::Error;
use std::ops::ControlFlow::{self, Break, Continue};
use std::sync::Arc;

use bytes::Bytes;
use http_body_util::Full;
use hyper::body::Body;
use hyper::header::{CONTENT_LENGTH, HOST};
use hyper::http::request::Parts;
use hyper::{HeaderMap, Method, Response, StatusCode};
use tokio::sync::mpsc;

use super::{
    Answered, BODY_CHUNKS, HostName, Ingress, Known, MAX_REQUEST_BODY_BYTES, Pump, StaticServed,
    application_unknown, finish, host_name, name_under, no_application, not_shared,
};
use crate::boundary::{AskedChannel, BodyAsked, HeaderText, RequestMethod};
use crate::cookies;
use crate::oidc::asks_for_a_page;
use crate::origin::{Address, Host, Scheme, from_another_origin};
use crate::registry::{ApplicationName, Stop};
use crate::request_id::RequestId;
use crate::runner::admission::{Admitted, Denied, Foreground, Prepared, Refusal};
use crate::runner::{Incoming, IncomingBody};
use crate::sent::{Sent, SentControl, SentStream};
use crate::sign_in::remove_reserved_headers;
use crate::theme::own;
use crate::tool_credentials;

pub(super) struct Identified {
    name: ApplicationName,
    source: Foreground,
    port: Option<u16>,
}

pub(super) struct Checked<'a> {
    admitted: Admitted<'a>,
    method: RequestMethod,
    stated_length: Option<u64>,
    pub(super) port: Option<u16>,
}

impl Ingress {
    pub(super) async fn identify(
        &self,
        parts: &Parts,
        known: &Known<'_>,
    ) -> ControlFlow<Answered, Identified> {
        let Some(HostName { name: host, port }) = parts.headers.get(HOST).and_then(host_name)
        else {
            return Break(finish(
                known,
                own(StatusCode::BAD_REQUEST, "Bad request: no Host header.\n"),
            ));
        };
        let stated = match crate::sign_in::attest(self.sign_in(), parts) {
            Ok(stated) => stated,
            Err(refusal) => return Break(finish(known, *refusal)),
        };
        let name = name_under(&host, &self.applications.domain);
        let source = match self.foreground(parts, stated, name, port).await {
            Ok(source) => source,
            Err(refusal) => return Break(finish(known, *refusal)),
        };
        let known = Known {
            user: Some(source.user().id.as_str()),
            ..*known
        };
        if from_another_origin(
            &parts.method,
            &parts.headers,
            &self.public.origin(&host, port),
        ) {
            return Break(finish(
                &known,
                own(
                    StatusCode::FORBIDDEN,
                    "Refused: this request comes from another origin than the Application's own.\n",
                ),
            ));
        }
        let Some(name) = name.and_then(|n| ApplicationName::new(n).ok()) else {
            return Break(finish(&known, no_application()));
        };
        Continue(Identified { name, source, port })
    }
}

impl Identified {
    pub(super) async fn check<'a>(
        self,
        ingress: &'a Ingress,
        id: &'a RequestId,
        parts: &Parts,
        known: &Known<'_>,
    ) -> ControlFlow<Answered, Checked<'a>> {
        let Self { name, source, port } = self;
        let admitted = match ingress.admission(id).http(&name, source).await {
            Ok(admitted) => admitted,
            Err(Denied {
                reason: refusal,
                source,
            }) => {
                let user = source.user().id.as_str();
                let known = Known {
                    user: Some(user),
                    application: (!matches!(refusal, Refusal::Missing)).then_some(&name),
                    ..*known
                };
                let answer = match refusal {
                    Refusal::Missing => no_application(),
                    Refusal::Unknown => application_unknown(),
                    Refusal::NotShared if asks_for_a_page(parts) => {
                        ingress.not_shared_page(&name, user, port).await
                    }
                    Refusal::NotShared => not_shared(&name),
                    Refusal::Disabled => ingress.disabled_answer(parts, &name, user, port).await,
                };
                return Break(finish(&known, answer));
            }
        };
        let known = Known {
            user: Some(admitted.user().id.as_str()),
            application: Some(&admitted.serving().application),
            version: Some(admitted.serving().version),
            ..*known
        };
        let Some(method) = RequestMethod::of(&parts.method.as_str().to_ascii_uppercase()) else {
            return Break(finish(
                &known,
                own(StatusCode::METHOD_NOT_ALLOWED, "Method not allowed.\n"),
            ));
        };
        let stated_length = parts
            .headers
            .get(CONTENT_LENGTH)
            .and_then(|value| value.to_str().ok())
            .and_then(|text| text.trim().parse::<u64>().ok());
        if stated_length.is_some_and(|stated| {
            stated > u64::try_from(MAX_REQUEST_BODY_BYTES).unwrap_or(u64::MAX)
        }) {
            return Break(finish(
                &known,
                own(
                    StatusCode::PAYLOAD_TOO_LARGE,
                    "The request body is too large.\n",
                ),
            ));
        }
        if let Some(response) = ingress.static_file(parts, &admitted).await {
            return Break(finish(&known, response));
        }
        Continue(Checked {
            admitted,
            method,
            stated_length,
            port,
        })
    }
}

pub(super) struct Handling {
    pub(super) prepared: Prepared<'static>,
    pub(super) pump: Option<Pump>,
}

impl Checked<'_> {
    pub(super) fn prepare<B>(self, ingress: &Ingress, parts: &mut Parts, body: B) -> Handling
    where
        B: Body<Data = Bytes> + Send + Unpin + 'static,
        B::Error: Into<Box<dyn Error + Send + Sync>>,
    {
        // Only the first read starts the body clock. The pump waits when
        // the code or the response stream has not drained BODY_CHUNKS.
        let AskedChannel { signal, asked } = BodyAsked::channel();
        let (body, pump) = if body.is_end_stream() {
            (IncomingBody::None, None)
        } else {
            let (chunks_tx, chunks_rx) = mpsc::channel(BODY_CHUNKS);
            let pump = Pump::start(body, chunks_tx, MAX_REQUEST_BODY_BYTES, asked);
            (IncomingBody::Stream(chunks_rx), Some(pump))
        };
        remove_reserved_headers(&mut parts.headers);
        tool_credentials::remove_credentials(&mut parts.headers);
        cookies::remove_platform_cookies(&mut parts.headers);
        let request = Incoming {
            method: self.method,
            url: Address {
                scheme: Scheme::Http,
                host: Host::Under {
                    label: self.admitted.serving().application.as_str(),
                    domain: &ingress.applications.domain,
                },
                port: None,
                path: parts.uri.path_and_query().map_or("/", |p| p.as_str()),
            }
            .text(),
            headers: for_application(&parts.headers),
            body,
            stated_length: self.stated_length,
        };
        Handling {
            prepared: self.admitted.prepare(request, signal),
            pump,
        }
    }
}

enum StaticFrom<'a> {
    Database { name: &'a ApplicationName, id: i64 },
    Disk(std::path::PathBuf),
}

impl Ingress {
    async fn static_file(&self, parts: &Parts, admitted: &Admitted<'_>) -> Option<Response<Sent>> {
        if !matches!(parts.method, Method::GET | Method::HEAD) {
            return None;
        }
        let wants = crate::static_site::Wants::of(&parts.headers);
        let path = parts.uri.path();
        if let Some(folder) = parts.extensions.get::<crate::static_serve::LocalFolder>() {
            // The local run uses the project's files as they are now.
            let located = folder.0.find(path, wants)?;
            let file = crate::static_serve::Disk::describe(located.place)
                .await
                .ok()?;
            return Some(self.static_answer(
                parts,
                crate::static_site::Matched {
                    path: located.path,
                    file: &file,
                },
                StaticFrom::Disk(located.place.to_path_buf()),
                admitted.stop(),
            ));
        }
        let serving = admitted.serving();
        let found = serving.site.as_deref()?.lookup(path, wants)?;
        Some(self.static_answer(
            parts,
            found,
            StaticFrom::Database {
                name: &serving.application,
                id: serving.declared.application_id?,
            },
            admitted.stop(),
        ))
    }

    fn static_answer(
        &self,
        parts: &Parts,
        found: crate::static_site::Matched<'_>,
        from: StaticFrom<'_>,
        stop: &Arc<Stop>,
    ) -> Response<Sent> {
        let crate::static_site::Matched { path, file } = found;
        let reply = crate::static_site::reply(path, file, &parts.headers);
        let mut response = match (reply.body, &parts.method) {
            (Some(span), &Method::GET) if span.length > 0 => {
                // The stream keeps its own file metadata and stop signal
                // after the request and its admission have gone away.
                let file = match from {
                    StaticFrom::Database { name, id } => crate::static_serve::body(
                        Arc::clone(&self.applications.registry),
                        name.clone(),
                        id,
                        file.clone(),
                        span,
                    ),
                    StaticFrom::Disk(place) => crate::static_serve::disk_body(place, span),
                };
                Response::new(Sent::Stream(SentStream::static_file(
                    file,
                    parts.extensions.get::<SentControl>().cloned(),
                    Arc::clone(stop),
                )))
            }
            _ => Response::new(Sent::Whole(Full::new(Bytes::new()))),
        };
        *response.status_mut() = reply.status;
        for (name, value) in reply.headers {
            response.headers_mut().insert(name, value);
        }
        response.extensions_mut().insert(StaticServed);
        response
    }
}

/// The headers as the code is handed them: one value per name, repeated
/// headers joined as the Fetch standard joins them.
fn for_application(headers: &HeaderMap) -> Vec<HeaderText> {
    headers
        .keys()
        .map(|name| HeaderText {
            name: name.as_str().to_owned(),
            value: headers
                .get_all(name)
                .iter()
                .map(|value| String::from_utf8_lossy(value.as_bytes()))
                .collect::<Vec<_>>()
                .join(", "),
        })
        .collect()
}
