//! HTTP presentation owns the request pump until a streamed answer
//! takes it. A disable wins over a body error or an Application answer.

use std::sync::Arc;

use bytes::Bytes;
use http_body_util::Full;
use hyper::header::{CONTENT_LENGTH, HeaderValue, TRANSFER_ENCODING};
use hyper::http::request::Parts;
use hyper::{Method, Response, StatusCode};

use super::{
    Answered, BodyEnd, GivenToCode, Ingress, LIMIT_HEADER, LimitPage, LimitReached, Pump,
    copy_headers,
};
use crate::runner::{Answer, AnswerBody, Completed, Outcome, Presentation};
use crate::sent::{Sent, SentControl, SentStream};
use crate::theme::own;

impl Ingress {
    pub(super) async fn respond(
        &self,
        parts: &Parts,
        port: Option<u16>,
        control: Option<SentControl>,
        pump: Option<Pump>,
        completed: Completed,
    ) -> Answered {
        let Completed {
            presentation,
            outcome,
        } = completed;
        // How the body ended, when it has: a failure found before the
        // answer was decided is the platform's to answer for, whatever the
        // code did; one found later ends the connection, which the client
        // can tell by the `content-length` it was promised.
        let body_failed = pump.as_ref().and_then(Pump::ended);
        let outcome = outcome.after_stop(&presentation.stop);
        let ran = outcome.given();
        let platform_answer = match body_failed {
            Some(BodyEnd::TooLarge) => Some((
                StatusCode::PAYLOAD_TOO_LARGE,
                "The request body is too large.\n",
            )),
            Some(BodyEnd::Stalled) => Some((
                StatusCode::REQUEST_TIMEOUT,
                "The request body did not arrive in time.\n",
            )),
            Some(BodyEnd::Ended | BodyEnd::Gone | BodyEnd::GivenUp) | None => None,
        };
        // A disable comes first (CONTRACT.md, "What an Application is
        // handed"): a request to an Application disabled meanwhile is
        // answered as disabled, also when its body had failed.
        let mut response = match (outcome, platform_answer) {
            (Outcome::Stopped { .. }, _) => self
                .disabled_answer(
                    parts,
                    &presentation.observation.application,
                    presentation.observation.user.as_str(),
                    port,
                )
                .await
                .map(Sent::from),
            (_, Some((status, text))) => own(status, text).map(Sent::from),
            (Outcome::Answered(answer), None) => {
                code_response(&parts.method, control, pump, &presentation, answer)
            }
            (Outcome::Failed, None) => own(
                StatusCode::INTERNAL_SERVER_ERROR,
                "The Application failed. The reason is in the program's log.\n",
            )
            .map(Sent::from),
            (Outcome::Limit(limit), None) => {
                // The fixed `500`, saying which limit (CONTRACT.md, "A
                // request ended at a limit"): the header's word is the
                // engine's, the sentence the page's, with no number.
                let page = LimitPage(limit);
                let mut response =
                    own(StatusCode::INTERNAL_SERVER_ERROR, page.sentence()).map(Sent::from);
                response
                    .headers_mut()
                    .insert(LIMIT_HEADER, HeaderValue::from_static(limit.word()));
                response.extensions_mut().insert(LimitReached(limit));
                response
            }
            // The busy answer, one for every want of room (the program's,
            // the Application's share, its engine process's) and for the
            // wait before a process that fell starts again.
            (Outcome::RetryAfter(seconds), None) => {
                let mut response = own(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Busy: try again shortly.\n",
                )
                .map(Sent::from);
                vibe_protocol::wire::retry_after_in(
                    response.headers_mut(),
                    std::time::Duration::from_secs(seconds),
                );
                response
            }
        };
        // The Application's code was given the request: its log entry,
        // made now and handed over without waiting, before the request
        // record. The head is decided now; a body it streams goes on after
        // this, and the records do not wait for it.
        if ran {
            self.account(
                &presentation.observation,
                &parts.method,
                parts.uri.path(),
                response.status(),
            );
            response.extensions_mut().insert(GivenToCode);
        }
        Answered::executed(presentation.observation, response)
    }
}

fn code_response(
    method: &Method,
    control: Option<SentControl>,
    mut pump: Option<Pump>,
    presentation: &Presentation,
    answer: Answer,
) -> Response<Sent> {
    // An answer with no body on the wire has none, whatever the
    // code answered (CONTRACT.md, "What an Application is
    // handed"): nothing is sent, a `204` carries no
    // `content-length`, and a body given back is not asked for.
    let bodiless = method == Method::HEAD || matches!(answer.status, 204 | 304);
    // The length the platform states for a body it sends
    // itself: a file's size; `None` for the request's own body
    // given back (its stated one, or none and the body is sent
    // chunked).
    let answer_length = match &answer.body {
        AnswerBody::Streamed { length, .. } => *length,
        AnswerBody::Whole(_) => None,
    };
    // What a `HEAD` says of the length the same `GET` would
    // send is the representation's and frames nothing (no
    // body follows): the code's `content-length`, when it is
    // a number, is kept for a `HEAD` (a `204` and a `304`
    // carry none). CONTRACT.md, "Storage: Reading part of a
    // file": `serve` answers a `HEAD` with what `GET` would.
    let head_length = (method == Method::HEAD && !matches!(answer.status, 204 | 304))
        .then(|| {
            answer
                .headers
                .iter()
                .rev()
                .find(|(name, _)| name == CONTENT_LENGTH)
                .map(|(_, value)| value.clone())
                .filter(|value| {
                    !value.as_bytes().is_empty() && value.as_bytes().iter().all(u8::is_ascii_digit)
                })
        })
        .flatten();
    let mut response = match answer.body {
        AnswerBody::Whole(_) if bodiless => Response::new(Sent::Whole(Full::new(Bytes::new()))),
        AnswerBody::Whole(body) => Response::new(Sent::Whole(Full::new(body))),
        AnswerBody::Streamed { .. } if bodiless => {
            // Not asked for: the runtime closed the stream, and
            // the pump (not moved into the response) is dropped
            // with the request, so nothing is read from the
            // client.
            Response::new(Sent::Whole(Full::new(Bytes::new())))
        }
        AnswerBody::Streamed { chunks, held, .. } => {
            // A body the host itself feeds, which the code did
            // not read: the host sends it, and what feeds it
            // goes on past the request's code — the connection's
            // own pump for the request's body given back, the
            // file's pump taken over by the answer for a
            // Storage file's. The connection watches the sending
            // (see crate::sent).
            let mut owned = held;
            if let Some(task) = pump.as_mut().and_then(Pump::take_task) {
                owned.push(task);
            }
            Response::new(Sent::Stream(SentStream::new(
                chunks,
                control,
                Some(Arc::clone(&presentation.stop)),
                owned,
            )))
        }
    };
    *response.status_mut() =
        StatusCode::from_u16(answer.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    // How the answer is framed is the platform's: the code's own
    // framing headers are never sent (CONTRACT.md, "How a
    // response is framed").
    copy_headers(
        response.headers_mut(),
        &presentation.observation.application,
        answer.headers,
    );
    if bodiless {
        response.headers_mut().remove(CONTENT_LENGTH);
        response.headers_mut().remove(TRANSFER_ENCODING);
        if let Some(length) = head_length {
            response.headers_mut().insert(CONTENT_LENGTH, length);
        }
    } else if matches!(response.body(), Sent::Stream(_)) {
        // The host sets `content-length` itself: the file's
        // size for a file, whatever the code set; for the
        // request's own body given back, the request's stated
        // one, and when the request stated none, none — and
        // the body is sent chunked.
        match answer_length.or(presentation.content_length) {
            Some(length) => {
                if let Ok(value) = HeaderValue::from_str(&length.to_string()) {
                    response.headers_mut().insert(CONTENT_LENGTH, value);
                }
            }
            None => {
                response.headers_mut().remove(CONTENT_LENGTH);
            }
        }
    }
    response
}
