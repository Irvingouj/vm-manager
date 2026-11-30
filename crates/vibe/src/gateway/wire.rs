//! What the gateway answers Application code with (blackbox/CONTRACT.md,
//! "The raw host interface", "Refusal reasons", "Storage", "Outbound
//! calls"; docs/adr/0029, 0031): each shape is a type that derives
//! `Serialize`, made by one constructor, and turned into the value the
//! engine's boundary wants (`crate::boundary` keeps `serde_json::Value`) in
//! one place, [`Said::into_boundary`]. The SDK's `wire.ts` reads these shapes,
//! and `wire_samples.rs` writes them to `sdk/wire-samples.json` from these
//! types.
//!
//! The words are the vocabulary's ([`super::vocabulary`]): a refusal's
//! reason is a [`Reason`], a failure's kind a [`FailureKind`], a limit's name
//! a [`LimitWord`], a statement's reason the statement check's own
//! [`check::Reason`]. No writer of the gateway spells one.
//!
//! Exceptions of rule 15, counted in `blackbox/tests/structure_json.rs`:
//! this file holds `serde_json::Value` where the boundary wants one
//! ([`Said`]), and takes a `Value` built elsewhere for a result's rows
//! (`executor::wire`) and a history (`own_db`), which are those modules'.

use std::borrow::Cow;

use serde::Serialize;
use serde_json::{Map, Value};

use super::vocabulary::{FailureKind, LimitWord, Reason};
use crate::check;
use crate::log;

log::record_type! {
    /// A shape of the gateway could not be written as JSON (a defect).
    AnswerNotWritten = "answer-not-written", Info {
        value: Option<()>
    }
}

/// An answer made for Application code, kept as what the boundary wants.
#[derive(Debug)]
pub struct Said(Value);

impl Said {
    /// What a shape writes. A shape of this file always writes (nothing in
    /// them can fail to); one that did not would be a defect, and the code
    /// then gets no answer it can read, which the SDK names `unreadable`.
    fn of<T: Serialize>(shape: &T) -> Self {
        match serde_json::to_value(shape) {
            Ok(value) => Self(value),
            Err(_) => {
                log::report(&AnswerNotWritten { value: None });
                Self(Value::Null)
            }
        }
    }

    /// `{ ok: body }`, as Application code receives an allowed answer.
    #[must_use]
    pub fn ok<T: Serialize>(body: &T) -> Self {
        Self::of(&Allowed { ok: body })
    }

    /// `{ ok: body }` for a body written by another module as a `Value`:
    /// a result's rows and a history.
    #[must_use]
    pub fn ok_built(body: Value) -> Self {
        // Moved in, not serialised again.
        let mut wire = Map::with_capacity(1);
        wire.insert("ok".into(), body);
        Self(Value::Object(wire))
    }

    /// `{ ok: {} }`.
    #[must_use]
    pub fn ok_empty() -> Self {
        Self::ok(&Nothing {})
    }

    /// `{ ok: null }`.
    #[must_use]
    pub fn ok_null() -> Self {
        Self::ok(&None::<Nothing>)
    }

    /// `{ error: { kind, ... } }`.
    #[must_use]
    pub fn failure(failure: &Failed) -> Self {
        Self::of(&ErrorOf { error: failure })
    }

    /// `{ refused: { refusal: { reason, ... }, fix } }`.
    #[must_use]
    pub fn refusal(refusal: &Refusal) -> Self {
        Self::of(&RefusedAs {
            refused: RefusedBody {
                refusal: RefusalBody {
                    reason: refusal.kind,
                    extras: &refusal.extras,
                    outbound: refusal.outbound.as_ref(),
                },
                fix: &refusal.fix,
            },
        })
    }

    /// The value the engine's boundary takes: the one place.
    #[must_use]
    pub fn into_boundary(self) -> Value {
        self.0
    }
}

#[derive(Serialize)]
struct Allowed<'a, T: Serialize> {
    ok: &'a T,
}

#[derive(Serialize)]
struct ErrorOf<'a> {
    error: &'a Failed,
}

#[derive(Serialize)]
struct RefusedAs<'a> {
    refused: RefusedBody<'a>,
}

#[derive(Serialize)]
struct RefusedBody<'a> {
    refusal: RefusalBody<'a>,
    fix: &'a str,
}

#[derive(Serialize)]
struct RefusalBody<'a> {
    reason: Reason,
    #[serde(flatten)]
    extras: &'a Extras,
    #[serde(flatten)]
    outbound: Option<&'a Outbound>,
}

/// An empty object.
#[derive(Serialize)]
struct Nothing {}

// ------------------------------------------------------------ allowed answers

/// The `ok` of `tx.begin`.
#[derive(Serialize)]
pub struct Begun<'a> {
    pub tx: &'a str,
}

/// The `user` of `whoami`.
#[derive(Serialize)]
pub struct Who<'a> {
    pub id: &'a str,
    pub groups: &'a [String],
}

/// The `ok` of `whoami`.
#[derive(Serialize)]
pub struct Whoami<'a> {
    pub user: Who<'a>,
    pub application: &'a str,
    pub version: u64,
    pub request: &'a str,
}

/// A file's metadata, as every Storage answer gives it.
#[derive(Serialize)]
pub struct Info<'a> {
    pub key: &'a str,
    pub size: u64,
    pub content_type: &'a str,
    pub last_modified: String,
}

/// What the glue turns into the `ReadableStream` the id names.
#[derive(Serialize)]
pub struct Stream {
    #[serde(rename = "$stream")]
    pub stream: u64,
}

/// The `ok` of `storage.get` that opened a file.
#[derive(Serialize)]
pub struct Opened<'a> {
    #[serde(flatten)]
    pub info: Info<'a>,
    pub body: Stream,
}

/// The `ok` of `storage.list`.
#[derive(Serialize)]
pub struct Listed<'a> {
    pub files: Vec<Info<'a>>,
    pub folders: &'a [String],
    pub cursor: Option<&'a str>,
}

/// The `ok` of a `fetch`.
#[derive(Serialize)]
pub struct Fetched<'a> {
    pub status: u16,
    #[serde(rename = "statusText")]
    pub status_text: &'a str,
    pub headers: Vec<(&'a str, String)>,
    pub url: &'a str,
    pub redirected: bool,
    pub body: Option<Stream>,
}

// ------------------------------------------------------------------- failures

/// An operation's failure: `{ kind, ... }`, with what its kind says besides.
/// One constructor for each kind, so that a kind never carries the wrong
/// members.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Failed {
    kind: FailureKind,
    #[serde(flatten)]
    detail: Detail,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
enum Detail {
    Bare {},
    Message {
        message: Cow<'static, str>,
    },
    Limit {
        limit: LimitWord,
    },
    Database {
        code: String,
        message: String,
    },
    Statement {
        reason: check::Reason,
        message: String,
    },
    InvalidKey {
        rule: &'static str,
        message: &'static str,
    },
    NotReachable {
        reason: &'static str,
    },
    Unreachable {
        why: Why,
    },
}

/// Why a `fetch` could not reach the host.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Why {
    Dns,
    Connect,
    Tls,
    Protocol,
}

impl Failed {
    fn bare(kind: FailureKind) -> Self {
        Self {
            kind,
            detail: Detail::Bare {},
        }
    }

    fn message(kind: FailureKind, message: impl Into<Cow<'static, str>>) -> Self {
        Self {
            kind,
            detail: Detail::Message {
                message: message.into(),
            },
        }
    }

    /// No place for the call, or the answer did not come in time.
    #[must_use]
    pub fn unavailable() -> Self {
        Self::bare(FailureKind::Unavailable)
    }

    /// A bound ended the operation.
    #[must_use]
    pub fn limit(limit: LimitWord) -> Self {
        Self {
            kind: FailureKind::Limit,
            detail: Detail::Limit { limit },
        }
    }

    /// Arguments that cannot be read; the sentence never names what was sent.
    #[must_use]
    pub fn malformed(problem: impl Into<Cow<'static, str>>) -> Self {
        Self::message(FailureKind::Malformed, problem)
    }

    /// An id that is not an open transaction of the request in flight.
    #[must_use]
    pub fn no_transaction() -> Self {
        Self::message(
            FailureKind::NoTransaction,
            "this is not an open transaction of the request in flight: a transaction id works only in the request that began it, until it is committed, rolled back or ended by the platform; begin a new one with tx.begin",
        )
    }

    /// A shared database registered without a write login.
    #[must_use]
    pub fn read_only_resource(instead: &'static str) -> Self {
        Self::message(FailureKind::ReadOnlyResource, instead)
    }

    /// Postgres failed the statement.
    #[must_use]
    pub fn database(code: &str, message: &str) -> Self {
        Self {
            kind: FailureKind::Database,
            detail: Detail::Database {
                code: code.to_owned(),
                message: message.to_owned(),
            },
        }
    }

    /// The statement check refused the statement.
    #[must_use]
    pub fn statement(refused: &check::Refused) -> Self {
        Self {
            kind: FailureKind::Statement,
            detail: Detail::Statement {
                reason: refused.reason,
                message: refused.message.clone(),
            },
        }
    }

    /// A Storage key broke a rule.
    #[must_use]
    pub fn invalid_key(rule: &'static str, message: &'static str) -> Self {
        Self {
            kind: FailureKind::InvalidKey,
            detail: Detail::InvalidKey { rule, message },
        }
    }

    /// A file and a folder of the same name.
    #[must_use]
    pub fn key_conflict() -> Self {
        Self::message(
            FailureKind::KeyConflict,
            "a file and a folder of the same name cannot both exist: a file is a folder of this key, or this key is a folder of other files",
        )
    }

    /// The Storage Resource's disk or quota is full.
    #[must_use]
    pub fn full() -> Self {
        Self::message(
            FailureKind::Full,
            "the disk or the quota of the Storage Resource is full: ask the Resource's contact to make room",
        )
    }

    /// A key that names something that is not a plain file.
    #[must_use]
    pub fn not_reachable(reason: &'static str) -> Self {
        Self {
            kind: FailureKind::NotReachable,
            detail: Detail::NotReachable { reason },
        }
    }

    /// A commit of a transaction Postgres had aborted.
    #[must_use]
    pub fn transaction_aborted() -> Self {
        Self::message(
            FailureKind::TransactionAborted,
            "a statement in the transaction had failed, so it was rolled back instead of committed: nothing it did was kept",
        )
    }

    /// A body that could not be read to its end.
    #[must_use]
    pub fn body_failed() -> Self {
        Self::bare(FailureKind::BodyFailed)
    }

    /// A redirect the call's `redirect: "error"` refuses.
    #[must_use]
    pub fn redirect() -> Self {
        Self::bare(FailureKind::Redirect)
    }

    /// A redirect that needs a body that cannot be sent again.
    #[must_use]
    pub fn body_not_replayable() -> Self {
        Self::bare(FailureKind::BodyNotReplayable)
    }

    /// The host could not be reached.
    #[must_use]
    pub fn unreachable(why: Why) -> Self {
        Self {
            kind: FailureKind::Unreachable,
            detail: Detail::Unreachable { why },
        }
    }

    /// The kind: the word of the answer's `kind`.
    #[must_use]
    pub fn kind(&self) -> FailureKind {
        self.kind
    }

    /// The word the Operation log entry's `error` says: the bound for a
    /// limit, the SQLSTATE for a database failure, else the kind.
    #[must_use]
    pub fn entry_word(&self) -> &str {
        match &self.detail {
            Detail::Limit { limit } => limit.word(),
            Detail::Database { code, .. } => code,
            _ => self.kind.word(),
        }
    }

    /// What an executor's failure is for Application code.
    #[must_use]
    pub fn of_executor(failure: &crate::executor::Failure) -> Self {
        use crate::executor::Failure;
        match failure {
            Failure::Database { code, message } => Self::database(code, message),
            Failure::Limit(limit) => Self::limit(limit_word(*limit)),
            Failure::Unavailable => Self::unavailable(),
        }
    }
}

impl From<Failed> for Said {
    fn from(failure: Failed) -> Self {
        Said::failure(&failure)
    }
}

/// The executor's limit, as the word Application code is told.
#[must_use]
pub fn limit_word(limit: crate::executor::Limit) -> LimitWord {
    use crate::executor::Limit;
    match limit {
        Limit::Rows => LimitWord::Rows,
        Limit::Bytes => LimitWord::Bytes,
        Limit::Time => LimitWord::Time,
    }
}

// -------------------------------------------------------------------- refusals

/// What a refusal says besides its reason, for each reason that says more.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
enum Extras {
    Bare {},
    Resource {
        #[serde(skip_serializing_if = "Option::is_none")]
        resource: Option<String>,
    },
    DeclaredElsewhere {
        resource: String,
        kind: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        declared_kind: Option<&'static str>,
    },
    RegisteredElsewhere {
        resource: String,
        kind: &'static str,
        #[serde(skip_serializing_if = "Option::is_none")]
        registered_kind: Option<&'static str>,
    },
    DeclaredLower {
        resource: String,
        declared: &'static str,
        needed: &'static str,
    },
    NoGrant {
        resource: String,
        user: String,
        needed: &'static str,
        held: Option<&'static str>,
        contact: String,
    },
}

/// What an outbound call's refusal says of the call: its host (null when
/// there is none) and, at a redirect, the host it came from.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Outbound {
    host: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    redirected_from: Option<String>,
}

/// Why an operation was refused, and how to fix it.
#[derive(Clone, Debug, PartialEq)]
pub struct Refusal {
    kind: Reason,
    /// The reason's word: what the `host-call` record and the Operation log
    /// say. Only ever [`Reason::word`] of `kind`.
    pub reason: &'static str,
    extras: Extras,
    outbound: Option<Outbound>,
    /// One sentence saying how to fix it.
    pub fix: String,
}

impl Refusal {
    fn new(kind: Reason, extras: Extras, fix: String) -> Self {
        Self {
            kind,
            reason: kind.word(),
            extras,
            outbound: None,
            fix,
        }
    }

    /// A refusal of `kind` that says nothing more.
    pub(super) fn bare(kind: Reason, fix: String) -> Self {
        Self::new(kind, Extras::Bare {}, fix)
    }

    /// A refusal that names the Resource.
    pub(super) fn of_resource(kind: Reason, resource: &str, fix: String) -> Self {
        Self::new(
            kind,
            Extras::Resource {
                resource: Some(resource.to_owned()),
            },
            fix,
        )
    }

    /// `log-unavailable`: the Resource, when it is not the own database.
    pub(super) fn log_unavailable_of(resource: Option<&str>, fix: String) -> Self {
        Self::new(
            Reason::LogUnavailable,
            Extras::Resource {
                resource: resource.map(str::to_owned),
            },
            fix,
        )
    }

    /// `not-declared`, saying the kinds (`other`: the kind the name is
    /// declared as, when it is another).
    pub(super) fn not_declared_kinds(
        resource: &str,
        asked: &'static str,
        other: Option<&'static str>,
        fix: String,
    ) -> Self {
        Self::new(
            Reason::NotDeclared,
            Extras::DeclaredElsewhere {
                resource: resource.to_owned(),
                kind: asked,
                declared_kind: other,
            },
            fix,
        )
    }

    /// `not-registered`, saying the kinds.
    pub(super) fn not_registered_kinds(
        resource: &str,
        asked: &'static str,
        other: Option<&'static str>,
        fix: String,
    ) -> Self {
        Self::new(
            Reason::NotRegistered,
            Extras::RegisteredElsewhere {
                resource: resource.to_owned(),
                kind: asked,
                registered_kind: other,
            },
            fix,
        )
    }

    /// `declared-lower`.
    pub(super) fn declared_lower(
        resource: &str,
        declared: &'static str,
        needed: &'static str,
        fix: String,
    ) -> Self {
        Self::new(
            Reason::DeclaredLower,
            Extras::DeclaredLower {
                resource: resource.to_owned(),
                declared,
                needed,
            },
            fix,
        )
    }

    /// `no-grant`.
    pub(super) fn no_grant(
        resource: &str,
        user: &str,
        needed: &'static str,
        held: Option<&'static str>,
        contact: &str,
        fix: String,
    ) -> Self {
        Self::new(
            Reason::NoGrant,
            Extras::NoGrant {
                resource: resource.to_owned(),
                user: user.to_owned(),
                needed,
                held,
                contact: contact.to_owned(),
            },
            fix,
        )
    }

    /// Says the call's `host` (null when there is none), as every refusal of
    /// an outbound call does; keeps the host a redirect came from.
    #[must_use]
    pub(super) fn with_host(mut self, host: Option<&str>) -> Self {
        let redirected_from = self.outbound.take().and_then(|o| o.redirected_from);
        self.outbound = Some(Outbound {
            host: host.map(str::to_owned),
            redirected_from,
        });
        self
    }

    /// Says the host a redirect came from, when there is one.
    #[must_use]
    pub(super) fn redirected_from(mut self, from: Option<&str>) -> Self {
        if let Some(from) = from {
            let host = self.outbound.take().and_then(|o| o.host);
            self.outbound = Some(Outbound {
                host,
                redirected_from: Some(from.to_owned()),
            });
        }
        self
    }

    /// The reason.
    #[must_use]
    pub fn kind(&self) -> Reason {
        self.kind
    }

    /// `{ refused: { refusal: { reason, ... }, fix } }`, as Application code
    /// receives it.
    #[must_use]
    pub fn to_wire(&self) -> Value {
        Said::refusal(self).into_boundary()
    }
}
