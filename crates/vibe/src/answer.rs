//! An answer of the platform's API: a status and a JSON body, and the one
//! shape of an error's body (`{"error": {"reason", "message", ..extras}}`).
//! What answers a path of the API returns one, whichever module it lives in.
//!
//! The envelope ([`ErrorBody`], [`ErrorWords`]) is here, and not in
//! `api::wire` with the API's other shapes, because the module order puts
//! `answer` before `api` and the envelope is written by [`Answer::error`]. It
//! is generic over its extras: a refusal that carries more than its reason
//! and its message names them in a type of its own (`api::wire::Extras` is
//! the one the API writes and the tool reads), and a plain one carries
//! [`NoExtras`].

use bytes::Bytes;
use hyper::{Method, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::log;
use crate::platform_db::DbError;

/// The body of every refusal of the API: `{"error": {..}}`. Written by
/// [`Answer`], read by the tool.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct ErrorBody<X = NoExtras> {
    pub error: ErrorWords<X>,
}

/// What a refusal says: its `reason` (a word, the same on every
/// installation), its `message` (a sentence for a person) and its `extras`,
/// members beside them that only some reasons have, flattened into the same
/// object. An envelope is read strictly: `reason` and `message` must be
/// texts when they are there; a `message` that is absent reads as empty (the
/// readers that tolerated its absence keep doing so), and one that is null
/// or not a text is not this shape. The API writes neither.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct ErrorWords<X = NoExtras> {
    pub reason: String,
    #[serde(default)]
    pub message: String,
    #[serde(flatten)]
    pub extras: X,
}

/// The extras of a refusal that has none: it writes no member of its own.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct NoExtras {}

/// An answer of the API: a status and a JSON body.
pub struct Answer {
    pub status: StatusCode,
    pub body: Bytes,
}

impl Answer {
    /// `value` as JSON, written straight from what it borrows.
    pub(crate) fn json(status: StatusCode, value: &impl Serialize) -> Self {
        match serde_json::to_vec(value) {
            Ok(body) => Self {
                status,
                body: Bytes::from(body),
            },
            // Only a map with keys that are not strings fails, and the
            // views below have none.
            Err(_) => Self {
                status: StatusCode::INTERNAL_SERVER_ERROR,
                body: Bytes::from_static(
                    br#"{"error":{"reason":"internal","message":"the answer could not be written"}}"#,
                ),
            },
        }
    }

    pub(crate) fn error(status: StatusCode, reason: &str, message: &str) -> Self {
        Self::refusal(status, reason, message, NoExtras {})
    }

    /// A refusal with `extras` beside its reason and its message.
    ///
    /// `reason` and `message` are copied into the body's owned strings: a
    /// refusal is the end of a request, two short texts once, and an owned
    /// envelope is what the tool reads back into as well.
    pub(crate) fn refusal(
        status: StatusCode,
        reason: &str,
        message: &str,
        extras: impl Serialize,
    ) -> Self {
        Self::json(
            status,
            &ErrorBody {
                error: ErrorWords {
                    reason: reason.to_owned(),
                    message: message.to_owned(),
                    extras,
                },
            },
        )
    }

    pub(crate) fn not_found(message: &str) -> Self {
        Self::error(StatusCode::NOT_FOUND, "not-found", message)
    }

    pub(crate) fn method_not_allowed(method: &Method, allowed: &str) -> Self {
        Self::error(
            StatusCode::METHOD_NOT_ALLOWED,
            "method-not-allowed",
            &format!("this path does not take {method}: use {allowed}"),
        )
    }

    pub(crate) fn malformed(problem: &str, form: &str) -> Self {
        Self::error(
            StatusCode::BAD_REQUEST,
            "malformed",
            &format!("the body is not the JSON asked for ({problem}): send {form}"),
        )
    }

    pub(crate) fn unavailable(error: &DbError) -> Self {
        log::record(
            "platform-database-failed",
            json!({ "error": error.to_string() }),
        );
        Self::error(
            StatusCode::SERVICE_UNAVAILABLE,
            "unavailable",
            "the platform could not reach its database: try again shortly",
        )
    }
}

#[cfg(test)]
mod tests {
    use hyper::StatusCode;
    use serde::Serialize;
    use serde_json::json;

    use super::{Answer, ErrorBody, NoExtras};

    fn body_of(answer: &Answer) -> serde_json::Value {
        serde_json::from_slice(&answer.body).expect("the body is JSON")
    }

    #[test]
    fn a_plain_refusal_has_its_status_its_reason_and_its_message() {
        let answer = Answer::error(StatusCode::NOT_FOUND, "not-found", "no such thing");
        assert_eq!(answer.status, StatusCode::NOT_FOUND);
        assert_eq!(
            body_of(&answer),
            json!({"error": {"reason": "not-found", "message": "no such thing"}})
        );
    }

    #[test]
    fn a_refusal_with_extras_has_them_beside_its_reason_and_its_message() {
        #[derive(Serialize)]
        struct Beside {
            rule: &'static str,
        }
        let answer = Answer::refusal(
            StatusCode::UNPROCESSABLE_ENTITY,
            "migration-refused",
            "no",
            Beside { rule: "no-drop" },
        );
        assert_eq!(answer.status, StatusCode::UNPROCESSABLE_ENTITY);
        assert_eq!(
            body_of(&answer),
            json!({"error": {"reason": "migration-refused", "message": "no", "rule": "no-drop"}})
        );
    }

    #[test]
    fn the_envelope_is_read_back_and_a_missing_message_is_empty() {
        let read: ErrorBody<NoExtras> =
            serde_json::from_value(json!({"error": {"reason": "x"}})).expect("an envelope");
        assert_eq!(
            (read.error.reason.as_str(), read.error.message.as_str()),
            ("x", "")
        );
        assert!(serde_json::from_value::<ErrorBody>(json!({"error": "text"})).is_err());
        assert!(serde_json::from_value::<ErrorBody>(json!({"error": {"message": "m"}})).is_err());
    }
}
