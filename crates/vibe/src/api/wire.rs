//! The API's shapes that the program writes in one module and reads in
//! another (ADR 0029).
//!
//! What a refusal carries beside its `reason` and `message` is [`Extras`]:
//! written by the API's handlers (`Answer::refusal`), read by the tool
//! ([`Refusal`]), the same member types for both. The envelope around it is
//! `crate::answer::ErrorBody`, which is in `answer` and not here because the
//! module order puts `answer` before `api`.
//!
//! The extras are written as the members of the reason's own struct and are
//! read by the reason: the reader takes the envelope's `reason` and `message`
//! and then reads what is left as that reason's struct, each member of which
//! may be missing (what the tool did before: each member on its own, empty
//! when absent). `reason` stays a word in the envelope: a closed enum of
//! every reason the API says would change the ~120 `Answer::error` call
//! sites and is left to the batch that introduces the API's error type.

use serde::{Deserialize, Deserializer, Serialize};

use super::applications::EntryView;
use crate::answer::{ErrorBody, NoExtras};
use crate::open::Open;

/// The members a refusal has beside `reason` and `message`, by what it is
/// about. The enum is untagged: on the wire it is only the members of the
/// struct it holds.
#[derive(Debug, PartialEq, Serialize)]
#[serde(untagged)]
pub(crate) enum Extras<'a> {
    /// `migration-failed`.
    MigrationFailed(MigrationFailed),
    /// `migration-refused`.
    MigrationRefused(MigrationRefused),
    /// `login-failed`.
    LoginFailed(LoginFailed),
    /// `no-grant`.
    NoGrant(NoGrant),
    /// `unknown-email` and `ambiguous-email`.
    Email(EmailEntry),
    /// `last-contributor` and `too-many`.
    Entries(Listed<'a>),
    /// No members beside `reason` and `message`.
    Nothing(NoExtras),
}

impl Extras<'static> {
    /// What `rest`, the members of a refusal beside its `reason` and its
    /// `message`, hold for `reason`: that reason's struct (a member missing
    /// is empty), and nothing for a reason that has none or that this
    /// program does not know.
    pub(crate) fn of(reason: &str, rest: &Open) -> Self {
        let read = match reason {
            "migration-failed" => rest.to().map(Self::MigrationFailed),
            "migration-refused" => rest.to().map(Self::MigrationRefused),
            "login-failed" => rest.to().map(Self::LoginFailed),
            "no-grant" => rest.to().map(Self::NoGrant),
            "unknown-email" | "ambiguous-email" => rest.to().map(Self::Email),
            "last-contributor" | "too-many" => rest.to().map(Self::Entries),
            _ => return Self::Nothing(NoExtras {}),
        };
        read.unwrap_or(Self::Nothing(NoExtras {}))
    }
}

/// An API refusal as the tool reads it: the envelope, and the extras of its
/// reason.
#[derive(Debug, PartialEq)]
pub(crate) struct Refusal {
    pub reason: String,
    /// Empty when the body had none.
    pub message: String,
    pub extras: Extras<'static>,
}

impl<'de> Deserialize<'de> for Refusal {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let ErrorBody { error } = ErrorBody::<Open>::deserialize(deserializer)?;
        let extras = Extras::of(&error.reason, &error.extras);
        Ok(Self {
            reason: error.reason,
            message: error.message,
            extras,
        })
    }
}

/// `migration-failed`: the migration, the SQLSTATE and the database's own
/// words.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct MigrationFailed {
    pub migration: String,
    pub code: String,
    pub database_message: String,
}

/// `migration-refused`: the migration and the rule of the platform's it
/// breaks.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct MigrationRefused {
    pub migration: String,
    pub rule: String,
}

/// `login-failed`: each login that failed, and why.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct LoginFailed {
    pub failed: Vec<LoginFailure>,
}

/// A login of a Resource that could not be used: `read`, `write` or
/// `structure`, and `unreachable`, `refused`, `no-such-database` or
/// `timed-out`.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct LoginFailure {
    pub login: String,
    pub why: String,
}

/// `no-grant`: the Resource and whom to ask for a Grant on it.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct NoGrant {
    pub resource: String,
    pub contact: String,
}

/// `unknown-email` and `ambiguous-email`: the entry the change named.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct EmailEntry {
    pub entry: EmailOnly,
}

/// The email a change of a list named and the platform could not resolve.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct EmailOnly {
    pub email: String,
}

/// `last-contributor` and `too-many`: the entries the change was about.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Listed<'a> {
    pub entries: Vec<EntryView<'a>>,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        EmailEntry, EmailOnly, Extras, LoginFailed, LoginFailure, MigrationFailed,
        MigrationRefused, NoGrant, Refusal,
    };
    use hyper::StatusCode;

    use crate::answer::{Answer, ErrorBody, ErrorWords, NoExtras};

    /// `extras` written beside `reason` and `message`, as the API writes
    /// them, and the wire as it is.
    fn written(reason: &str, extras: Extras<'_>) -> serde_json::Value {
        serde_json::to_value(ErrorBody {
            error: ErrorWords {
                reason: reason.to_owned(),
                message: "a sentence".to_owned(),
                extras,
            },
        })
        .expect("an envelope is written")
    }

    fn read(wire: serde_json::Value) -> Result<Refusal, serde_json::Error> {
        serde_json::from_value(wire)
    }

    /// What is written, through the real envelope type, is read back as
    /// the same extras.
    fn round_trip(reason: &str, make: impl Fn() -> Extras<'static>) -> serde_json::Value {
        let wire = written(reason, make());
        let refusal = read(wire.clone()).expect("an envelope is read");
        assert_eq!(refusal.reason, reason);
        assert_eq!(refusal.message, "a sentence");
        assert_eq!(refusal.extras, make());
        wire
    }

    /// The body `Answer::refusal` writes for these extras, as text.
    fn answered(reason: &str, extras: Extras<'_>) -> String {
        let answer = Answer::refusal(
            StatusCode::UNPROCESSABLE_ENTITY,
            reason,
            "a sentence",
            extras,
        );
        String::from_utf8(answer.body.to_vec()).expect("a body is text")
    }

    /// The members are written flat beside `reason` and `message`, in this
    /// order and in these words (the flatten path of the real answer).
    #[test]
    fn answer_refusal_writes_each_reasons_members_flat() {
        assert_eq!(
            answered(
                "migration-failed",
                Extras::MigrationFailed(MigrationFailed {
                    migration: "0001_a".into(),
                    code: "42P01".into(),
                    database_message: "no table".into(),
                })
            ),
            r#"{"error":{"reason":"migration-failed","message":"a sentence","migration":"0001_a","code":"42P01","database_message":"no table"}}"#
        );
        assert_eq!(
            answered(
                "migration-refused",
                Extras::MigrationRefused(MigrationRefused {
                    migration: "0002_b".into(),
                    rule: "no-drop".into(),
                })
            ),
            r#"{"error":{"reason":"migration-refused","message":"a sentence","migration":"0002_b","rule":"no-drop"}}"#
        );
        assert_eq!(
            answered(
                "login-failed",
                Extras::LoginFailed(LoginFailed {
                    failed: vec![LoginFailure {
                        login: "read".into(),
                        why: "refused".into(),
                    }],
                })
            ),
            r#"{"error":{"reason":"login-failed","message":"a sentence","failed":[{"login":"read","why":"refused"}]}}"#
        );
        assert_eq!(
            answered(
                "no-grant",
                Extras::NoGrant(NoGrant {
                    resource: "orders".into(),
                    contact: "the data team".into(),
                })
            ),
            r#"{"error":{"reason":"no-grant","message":"a sentence","resource":"orders","contact":"the data team"}}"#
        );
    }

    /// An envelope is read strictly: `reason` and `message` are texts when
    /// they are there, and `message` absent is empty. A `message` that is
    /// null or not a text is not an envelope; a member of a known reason
    /// with the wrong type is read as no extras at all.
    #[test]
    fn the_envelope_is_read_strictly() {
        assert!(read(json!({"error": {"reason": "x", "message": null}})).is_err());
        assert!(read(json!({"error": {"reason": "x", "message": 3}})).is_err());
        assert!(read(json!({"error": {"reason": 3, "message": "m"}})).is_err());
        assert_eq!(
            read(json!({"error": {"reason": "x"}}))
                .expect("an envelope")
                .message,
            ""
        );
        let wrong = read(
            json!({"error": {"reason": "migration-failed", "message": "m",
            "migration": 3, "code": "42P01"}}),
        )
        .expect("an envelope");
        assert_eq!(wrong.extras, Extras::Nothing(NoExtras {}));
    }

    #[test]
    fn a_plain_refusal_has_a_reason_and_a_message_only() {
        assert_eq!(
            written("not-found", Extras::Nothing(NoExtras {})),
            json!({"error": {"reason": "not-found", "message": "a sentence"}})
        );
        let refusal = read(json!({"error": {"reason": "x", "message": "m", "something": 1}}))
            .expect("an envelope");
        assert_eq!(refusal.extras, Extras::Nothing(NoExtras {}));
    }

    #[test]
    fn migration_failed_names_its_three_members() {
        let wire = round_trip("migration-failed", || {
            Extras::MigrationFailed(MigrationFailed {
                migration: "0001_a".into(),
                code: "42P01".into(),
                database_message: "no such table".into(),
            })
        });
        assert_eq!(
            wire,
            json!({"error": {"reason": "migration-failed", "message": "a sentence",
                "migration": "0001_a", "code": "42P01", "database_message": "no such table"}})
        );
    }

    #[test]
    fn a_partial_migration_failed_keeps_what_it_has() {
        let refusal = read(json!({"error": {"reason": "migration-failed", "migration": "0001_a"}}))
            .expect("an envelope");
        assert_eq!(refusal.message, "");
        assert_eq!(
            refusal.extras,
            Extras::MigrationFailed(MigrationFailed {
                migration: "0001_a".into(),
                ..MigrationFailed::default()
            })
        );
    }

    #[test]
    fn migration_refused_names_its_rule() {
        let wire = round_trip("migration-refused", || {
            Extras::MigrationRefused(MigrationRefused {
                migration: "0002_b".into(),
                rule: "no-drop".into(),
            })
        });
        assert_eq!(
            wire,
            json!({"error": {"reason": "migration-refused", "message": "a sentence",
                "migration": "0002_b", "rule": "no-drop"}})
        );
    }

    #[test]
    fn login_failed_lists_each_login() {
        let wire = round_trip("login-failed", || {
            Extras::LoginFailed(LoginFailed {
                failed: vec![LoginFailure {
                    login: "read".into(),
                    why: "refused".into(),
                }],
            })
        });
        assert_eq!(
            wire,
            json!({"error": {"reason": "login-failed", "message": "a sentence",
                "failed": [{"login": "read", "why": "refused"}]}})
        );
    }

    #[test]
    fn no_grant_names_the_resource_and_the_contact() {
        let wire = round_trip("no-grant", || {
            Extras::NoGrant(NoGrant {
                resource: "orders".into(),
                contact: "the data team".into(),
            })
        });
        assert_eq!(
            wire,
            json!({"error": {"reason": "no-grant", "message": "a sentence",
                "resource": "orders", "contact": "the data team"}})
        );
    }

    #[test]
    fn an_unknown_or_ambiguous_email_names_the_entry() {
        for reason in ["unknown-email", "ambiguous-email"] {
            let wire = round_trip(reason, || {
                Extras::Email(EmailEntry {
                    entry: EmailOnly {
                        email: "a@b.test".into(),
                    },
                })
            });
            assert_eq!(
                wire,
                json!({"error": {"reason": reason, "message": "a sentence",
                    "entry": {"email": "a@b.test"}}})
            );
        }
    }

    #[test]
    fn what_is_not_an_envelope_is_not_read() {
        for wire in [
            json!({"error": "text"}),
            json!({"error": {"message": "m"}}),
            json!({"message": "m"}),
            json!([1, 2]),
            json!(null),
        ] {
            assert!(read(wire).is_err());
        }
    }

    /// A reason is read with its own members only: the members of another
    /// reason are not its extras.
    #[test]
    fn a_reason_takes_its_own_members_only() {
        let refusal = read(json!({"error": {"reason": "no-grant", "message": "m", "rule": "x"}}))
            .expect("an envelope");
        assert_eq!(refusal.extras, Extras::NoGrant(NoGrant::default()));
    }
}
