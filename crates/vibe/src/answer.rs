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
use hyper::StatusCode;
use serde::{Deserialize, Serialize};

use crate::log;
use crate::platform_db::DbError;

words! {
    /// The `reason` of a refusal of the API: a word, the same on every
    /// installation, written by [`ApiError::reason`](crate::api) and the
    /// sign-in's own answers, and read by the tool through [`Self::of`]. A word
    /// a newer server writes is `None` there and stays text in the tool's
    /// ending (ADR 0036).
    #[derive(Hash)]
    RefusalReason {
    NotSignedIn => "not-signed-in",
    NotAnAdministrator => "not-an-administrator",
    NotWithAToolCredential => "not-with-a-tool-credential",
    NotShared => "not-shared",
    NotAContributor => "not-a-contributor",
    NoGrant => "no-grant",
    NotFound => "not-found",
    /// No recorded hosted Git push matches a Version submission.
    NoSource => "no-source",
    StandInSignIn => "stand-in-sign-in",
    NoSecretKey => "no-secret-key",
    SignInNotConfirmed => "sign-in-not-confirmed",
    MethodNotAllowed => "method-not-allowed",
    Malformed => "malformed",
    InvalidName => "invalid-name",
    ReservedName => "reserved-name",
    NameTaken => "name-taken",
    MigrationsDiverged => "migrations-diverged",
    MigrationFailed => "migration-failed",
    MigrationRefused => "migration-refused",
    MigrationTimedOut => "migration-timed-out",
    /// A bundle that does not load (`crate::load`, [`Self::of_load`]).
    LoadSyntaxError => "load-syntax-error",
    LoadNotDefined => "load-not-defined",
    LoadThrew => "load-threw",
    LoadNotFinished => "load-not-finished",
    LoadNoHandler => "load-no-handler",
    AmbiguousEmail => "ambiguous-email",
    /// `write` to everyone, asked without the person's confirmation.
    ConfirmationRequired => "confirmation-required",
    ConfirmationNeeded => "confirmation-needed",
    LastContributor => "last-contributor",
    LastAdministrator => "last-administrator",
    NoAdministrator => "no-administrator",
    TooMany => "too-many",
    ServingChanged => "serving-changed",
    NoPreviousVersion => "no-previous-version",
    Busy => "busy",
    LoginFailed => "login-failed",
    ConnectionIncomplete => "connection-incomplete",
    ChangedMeanwhile => "changed-meanwhile",
    WrongKind => "wrong-kind",
    StructureTooLarge => "structure-too-large",
    StructureUnavailable => "structure-unavailable",
    TooLarge => "too-large",
    TimedOut => "timed-out",
    Unavailable => "unavailable",
    Internal => "internal",
    StorageNotConfigured => "storage-not-configured",
    OutsideStorageRoot => "outside-storage-root",
    DirectoryLink => "directory-link",
    DirectoryMissing => "directory-missing",
    NotADirectory => "not-a-directory",
    DirectoryNotWritable => "directory-not-writable",
    DirectoryUnusable => "directory-unusable",
    DirectoryInUse => "directory-in-use",
    InvalidIssuer => "invalid-issuer",
    /// A directory's address (or a Google key's `token_uri`) that is not
    /// `https`, nor `http` on a loopback address.
    InvalidEndpoint => "invalid-endpoint",
    /// A Group of the platform named that is not there.
    UnknownGroup => "unknown-group",
    IdentityProviderUnusable => "identity-provider-unusable",
    /// A Version's static files break a rule of the list.
    StaticRefused => "static-refused",
    /// A Version lists a file not held for its Application's name.
    StaticFileMissing => "static-file-missing",
    /// A static file's bytes are not the SHA-256 its path says.
    Sha256Mismatch => "sha256-mismatch",
    }
}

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
                body: Bytes::from_static(UNWRITABLE.as_bytes()),
            },
        }
    }

    pub(crate) fn error(status: StatusCode, reason: RefusalReason, message: &str) -> Self {
        Self::refusal(status, reason, message, NoExtras {})
    }

    /// A refusal with `extras` beside its reason and its message.
    ///
    /// `reason` and `message` are copied into the body's owned strings: a
    /// refusal is the end of a request, two short texts once, and an owned
    /// envelope is what the tool reads back into as well.
    pub(crate) fn refusal(
        status: StatusCode,
        reason: RefusalReason,
        message: &str,
        extras: impl Serialize,
    ) -> Self {
        Self::json(
            status,
            &ErrorBody {
                error: ErrorWords {
                    reason: reason.word().to_owned(),
                    message: message.to_owned(),
                    extras,
                },
            },
        )
    }

    pub(crate) fn unavailable(error: &DbError) -> Self {
        log::report(&crate::platform_db::PlatformDatabaseFailed {
            error: error.to_string(),
        });
        Self::error(
            StatusCode::SERVICE_UNAVAILABLE,
            RefusalReason::Unavailable,
            "the platform could not reach its database: try again shortly",
        )
    }
}

/// The body of the answer when an answer could not be written: a constant,
/// because it is made when serializing failed. Its `reason` is
/// [`RefusalReason::Internal`]'s word, held by a test.
const UNWRITABLE: &str =
    r#"{"error":{"reason":"internal","message":"the answer could not be written"}}"#;

#[cfg(test)]
mod tests {
    use super::UNWRITABLE;
    use hyper::StatusCode;
    use serde::Serialize;
    use serde_json::json;

    use super::{Answer, ErrorBody, NoExtras, RefusalReason};

    #[test]
    fn the_reasons_of_a_refusal_are_the_words_every_installation_writes() {
        let words: Vec<&str> = RefusalReason::ALL.iter().map(|r| r.word()).collect();
        assert_eq!(
            words,
            [
                "not-signed-in",
                "not-an-administrator",
                "not-with-a-tool-credential",
                "not-shared",
                "not-a-contributor",
                "no-grant",
                "not-found",
                "stand-in-sign-in",
                "no-secret-key",
                "sign-in-not-confirmed",
                "method-not-allowed",
                "malformed",
                "invalid-name",
                "reserved-name",
                "name-taken",
                "migrations-diverged",
                "migration-failed",
                "migration-refused",
                "migration-timed-out",
                "load-syntax-error",
                "load-not-defined",
                "load-threw",
                "load-not-finished",
                "load-no-handler",
                "ambiguous-email",
                "confirmation-needed",
                "last-contributor",
                "last-administrator",
                "no-administrator",
                "too-many",
                "serving-changed",
                "no-previous-version",
                "busy",
                "login-failed",
                "connection-incomplete",
                "changed-meanwhile",
                "wrong-kind",
                "structure-too-large",
                "structure-unavailable",
                "too-large",
                "timed-out",
                "unavailable",
                "internal",
                "storage-not-configured",
                "outside-storage-root",
                "directory-link",
                "directory-missing",
                "not-a-directory",
                "directory-not-writable",
                "directory-unusable",
                "directory-in-use",
                "invalid-issuer",
                "invalid-endpoint",
                "unknown-group",
                "identity-provider-unusable",
                "static-refused",
                "static-file-missing",
                "sha256-mismatch",
            ]
        );
        // A word a newer server writes is read as none of them, and the
        // reader that matched on text keeps the word whole.
        assert_eq!(RefusalReason::of("a-newer-reason"), None);
        assert_eq!(RefusalReason::of("Not-Found"), None);
    }

    fn body_of(answer: &Answer) -> serde_json::Value {
        serde_json::from_slice(&answer.body).expect("the body is JSON")
    }

    #[test]
    fn a_plain_refusal_has_its_status_its_reason_and_its_message() {
        let answer = Answer::error(
            StatusCode::NOT_FOUND,
            RefusalReason::NotFound,
            "no such thing",
        );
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
            RefusalReason::MigrationRefused,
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

    /// The constant body says the word of `RefusalReason::Internal`.
    #[test]
    fn the_unwritable_answer_names_the_internal_reason() {
        let body: serde_json::Value = serde_json::from_str(UNWRITABLE).expect("JSON");
        assert_eq!(body["error"]["reason"], RefusalReason::Internal.word());
    }
}
