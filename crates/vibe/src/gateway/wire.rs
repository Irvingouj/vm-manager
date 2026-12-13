//! What the gateway answers Application code with (blackbox/CONTRACT.md,
//! "The raw host interface", "Refusal reasons", "Storage", "Outbound
//! calls"; docs/adr/0029, 0031): each shape is a type that derives
//! `Serialize`, made by one constructor, and written once into the
//! [`Open`] the engine's boundary takes, [`Said::into_boundary`] (the engine
//! hands it to the vendored runtime as its `serde_json::Value` in one
//! function, `vibe-engine`'s `host.rs` `to_runtime`). The SDK's `wire.ts` reads these
//! shapes, and `wire_samples.rs` writes them to `sdk/wire-samples.json` from
//! these types.
//!
//! The words are the vocabulary's ([`super::vocabulary`]): a refusal's
//! reason is a [`Reason`], a failure's kind a [`FailureKind`], a limit's name
//! a [`LimitWord`], a statement's reason the statement check's own
//! [`check::Reason`]. No writer of the gateway spells one.
//!
//! A result's rows (`executor`) and a history (`own_db`) arrive as the
//! [`Open`] those modules made, moved into `{ ok: .. }`, not written again.

use serde::Serialize;

use crate::boundary::Permit;
use crate::open::Open;
use crate::shares::Holding;

use authz::AccessLevel;

use super::vocabulary::{FailureKind, LimitWord, ReachWord, Reason};
use crate::calendar::Seconds;
use crate::check;
use crate::log;
use crate::resources::ResourceKind;
use crate::who::NamedView;

log::record_type! {
    /// A shape of the gateway could not be written as JSON: a defect, the
    /// answer is then `null`. (A record of this event is new with the typed
    /// answers; before them nothing could fail to be written.)
    AnswerNotWritten = "answer-not-written", Error {}
}

/// An answer made for Application code, kept as what the boundary wants,
/// and what the program holds for it until it has been handed to the
/// engine process: a result's place among the results held
/// (blackbox/CONTRACT.md, "What the program holds of results at once").
#[derive(Debug)]
pub struct Said {
    value: Open,
    held: Option<Holding>,
}

impl Said {
    /// What a shape writes. A shape of this file always writes (nothing in
    /// them can fail to); one that did not would be a defect, and the code
    /// then gets no answer it can read (`null`), which the SDK names
    /// `unreadable`.
    fn of<T: Serialize>(shape: &T) -> Self {
        match Open::from_typed(shape) {
            Ok(value) => Self::bare(value),
            Err(_) => {
                log::report(&AnswerNotWritten {});
                Self::bare(Open::default())
            }
        }
    }

    /// `{ ok: body }`, as Application code receives an allowed answer. Only
    /// a type of this file is an [`Answer`]: a map or a tuple made on the
    /// spot does not compile.
    #[must_use]
    pub fn ok<T: Answer>(body: &T) -> Self {
        Self::of(&Allowed { ok: body })
    }

    /// `{ ok: body }` for a result's rows, which `executor::wire` writes (a
    /// cell is a value of the column's type, so the body is an `Open`).
    #[must_use]
    pub fn rows(body: Open) -> Self {
        Self::built(body)
    }

    /// `{ ok: body }` for a history, which `own_db` writes whole.
    #[must_use]
    pub fn changes(body: Open) -> Self {
        Self::built(body)
    }

    fn built(body: Open) -> Self {
        // Moved in, not serialised again.
        Self::bare(Open::one_member("ok", body))
    }

    /// `{ ok: {} }`.
    #[must_use]
    pub fn ok_empty() -> Self {
        Self::ok(&Nothing {})
    }

    pub fn enqueued(id: &crate::job_id::JobId) -> Self {
        Self::of(&Allowed { ok: id })
    }

    /// `{ ok: null }`.
    #[must_use]
    pub fn ok_null() -> Self {
        Self::of(&Allowed {
            ok: &None::<Nothing>,
        })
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

    fn bare(value: Open) -> Self {
        Self { value, held: None }
    }

    /// The same answer, holding `held` until it has been handed over.
    #[must_use]
    pub fn holding(self, held: Holding) -> Self {
        Self {
            held: Some(held),
            ..self
        }
    }

    /// The value the engine's boundary takes, and what is held for it
    /// until it has been handed over: the one place.
    #[must_use]
    pub fn into_boundary(self) -> Given {
        Given {
            answer: self.value,
            held: self.held.map(Permit::new),
        }
    }
}

/// An answer as the boundary takes it: the value, and what the program
/// holds for it until it is written to the engine process.
pub use crate::boundary::Given;

/// What `Said::ok` takes: an answer of this file, and no other shape. A new
/// one is made here, with the samples the SDK's reader of it is held to
/// (`wire_samples.rs`): without them the tests do not build.
pub trait Answer: Serialize + sealed::Sealed {
    /// Answers of every shape this type has, as they are written (test only:
    /// the SDK's `sdk/wire-samples.json` is made of them).
    #[cfg(test)]
    fn samples() -> Vec<Said>;
}

mod sealed {
    pub trait Sealed {}
}

/// Declares the answers of this file: each is sealed, and keyed in the list
/// of samples by the name the SDK's file has for it.
macro_rules! answers {
    ($($ty:ty => $key:literal),* $(,)?) => {
        $(impl sealed::Sealed for $ty {})*

        /// Every answer type with its samples (test only).
        #[cfg(test)]
        pub(super) fn every_answer() -> Vec<(&'static str, Vec<Said>)> {
            vec![$(($key, <$ty as Answer>::samples())),*]
        }
    };
}

answers! {
    Nothing => "deletes",
    Begun<'_> => "begins",
    Whoami<'_> => "whoami",
    Info<'_> => "infos",
    Option<Info<'_>> => "heads",
    Opened<'_> => "files",
    Unserved<'_> => "unserved",
    Listed<'_> => "listed",
    Fetched<'_> => "fetches",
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
    pub application: &'a crate::application_name::ApplicationName,
    pub version: u64,
    pub request: &'a str,
}

/// A file's metadata, as every Storage answer gives it.
#[derive(Serialize)]
pub struct Info<'a> {
    pub key: &'a str,
    pub size: u64,
    pub content_type: &'a str,
    pub last_modified: Seconds,
    /// The file's entity tag (`storage::etag_of`).
    pub etag: &'a str,
}

/// What the glue turns into the `ReadableStream` the id names.
#[derive(Serialize)]
pub struct Stream {
    #[serde(rename = "$stream")]
    pub stream: u64,
}

/// The bytes a get's body holds.
#[derive(Serialize)]
pub struct ByteRange {
    pub offset: u64,
    pub length: u64,
}

words! {
    /// Whether a get read the whole file or a range of it: a range asked
    /// and ignored (not read, or its `If-Range` did not match) is `whole`,
    /// and the whole file asked for by `bytes=0-` is `part`.
    Extent {
        Whole => "whole",
        Part => "part",
    }
}

/// The `ok` of `storage.get` that opened a file.
#[derive(Serialize)]
pub struct Opened<'a> {
    #[serde(flatten)]
    pub info: Info<'a>,
    pub range: ByteRange,
    /// Only for a range that came from a request's `Range` header.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub taking: Option<Extent>,
    pub body: Stream,
}

/// The `ok` of `storage.get` whose condition did not hold: the file's
/// metadata and which condition, with no body and no range.
#[derive(Serialize)]
pub struct Unserved<'a> {
    #[serde(flatten)]
    pub info: Info<'a>,
    pub not_served: crate::storage::NotServed,
}

/// The `ok` of `storage.list`.
#[derive(Serialize)]
pub struct Listed<'a> {
    pub files: Vec<Info<'a>>,
    pub folders: &'a [String],
    pub cursor: Option<&'a str>,
}

/// A header of a fetch's answer: its name and its value as text. On the
/// wire it is the list `[name, value]`, which the glue reads.
pub struct FetchedHeader<'a> {
    pub name: &'a str,
    pub value: String,
}

// A hand `Serialize`, kept on purpose: `#[serde(into = "[..; 2]")]` needs
// `Clone` and would copy the name and the value of every header of every
// fetch answer; this writes the borrowed pair as it stands, the same
// `[name, value]` bytes.
impl Serialize for FetchedHeader<'_> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (self.name, &self.value).serialize(serializer)
    }
}

/// The `ok` of a `fetch`.
#[derive(Serialize)]
pub struct Fetched<'a> {
    pub status: u16,
    #[serde(rename = "statusText")]
    pub status_text: &'a str,
    pub headers: Vec<FetchedHeader<'a>>,
    pub url: &'a str,
    pub redirected: bool,
    pub body: Option<Stream>,
}

impl Answer for Nothing {
    #[cfg(test)]
    fn samples() -> Vec<Said> {
        vec![Said::ok_empty()]
    }
}

impl Answer for Begun<'_> {
    #[cfg(test)]
    fn samples() -> Vec<Said> {
        vec![Said::ok(&Begun { tx: "tx-1" })]
    }
}

impl Answer for Whoami<'_> {
    #[cfg(test)]
    fn samples() -> Vec<Said> {
        let groups = vec!["builders".to_owned()];
        vec![Said::ok(&Whoami {
            user: Who {
                id: "ada",
                groups: &groups,
            },
            application: &"tickets".into(),
            version: 3,
            request: "req-1",
        })]
    }
}

#[cfg(test)]
fn sample_info() -> Info<'static> {
    Info {
        key: "reports/q3.pdf",
        size: 1234,
        content_type: "application/pdf",
        last_modified: Seconds(crate::calendar::Timestamp::from_unix_seconds(1_700_000_000)),
        etag: "0123456789abcdef0123456789abcdef",
    }
}

impl Answer for Info<'_> {
    #[cfg(test)]
    fn samples() -> Vec<Said> {
        vec![Said::ok(&sample_info())]
    }
}

impl Answer for Option<Info<'_>> {
    #[cfg(test)]
    fn samples() -> Vec<Said> {
        vec![Said::ok(&Some(sample_info())), Said::ok_null()]
    }
}

impl Answer for Opened<'_> {
    #[cfg(test)]
    fn samples() -> Vec<Said> {
        vec![
            Said::ok(&Opened {
                info: sample_info(),
                range: ByteRange {
                    offset: 0,
                    length: 1234,
                },
                taking: None,
                body: Stream { stream: 7 },
            }),
            Said::ok(&Opened {
                info: sample_info(),
                range: ByteRange {
                    offset: 100,
                    length: 50,
                },
                taking: None,
                body: Stream { stream: 8 },
            }),
            Said::ok(&Opened {
                info: sample_info(),
                range: ByteRange {
                    offset: 100,
                    length: 50,
                },
                taking: Some(Extent::Part),
                body: Stream { stream: 9 },
            }),
            Said::ok(&Opened {
                info: sample_info(),
                range: ByteRange {
                    offset: 0,
                    length: 1234,
                },
                taking: Some(Extent::Whole),
                body: Stream { stream: 10 },
            }),
        ]
    }
}

impl Answer for Unserved<'_> {
    #[cfg(test)]
    fn samples() -> Vec<Said> {
        use crate::storage::NotServed;
        [NotServed::NotModified, NotServed::PreconditionFailed]
            .into_iter()
            .map(|not_served| {
                Said::ok(&Unserved {
                    info: sample_info(),
                    not_served,
                })
            })
            .collect()
    }
}

impl Answer for Listed<'_> {
    #[cfg(test)]
    fn samples() -> Vec<Said> {
        let folders = vec!["reports/old/".to_owned()];
        vec![
            Said::ok(&Listed {
                files: vec![sample_info()],
                folders: &folders,
                cursor: Some("sealed-cursor"),
            }),
            Said::ok(&Listed {
                files: Vec::new(),
                folders: &[],
                cursor: None,
            }),
        ]
    }
}

impl Answer for Fetched<'_> {
    #[cfg(test)]
    fn samples() -> Vec<Said> {
        let header = |name, value: &str| FetchedHeader {
            name,
            value: value.to_owned(),
        };
        let head = |headers: Vec<FetchedHeader<'static>>, redirected, body| Fetched {
            status: 200,
            status_text: "OK",
            headers,
            url: "https://example.com/",
            redirected,
            body,
        };
        vec![
            Said::ok(&head(
                vec![header("content-type", "text/plain")],
                false,
                Some(Stream { stream: 9 }),
            )),
            // No body (a `HEAD`, a `204`), and a redirect that was followed.
            Said::ok(&head(Vec::new(), false, None)),
            Said::ok(&head(
                vec![
                    header("content-type", "text/plain"),
                    header("set-cookie", "a=1"),
                    header("set-cookie", "b=2"),
                ],
                true,
                Some(Stream { stream: 11 }),
            )),
        ]
    }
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
        message: &'static str,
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
        rule: crate::storage::key::Rule,
        message: &'static str,
    },
    NotReachable {
        reason: crate::storage::Unreachable,
    },
    Unreachable {
        why: ReachWord,
    },
    /// A range past the end: the file's whole size.
    Size {
        size: u64,
        message: &'static str,
    },
}

/// What the reader of an answer takes of a `limit` failure: `{ error: {
/// kind, limit } }`, all a `limit` failure has ([`Failed::limit`]); an answer
/// with any other member is no limit's and reads as none.
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct AnsweredFailure {
    error: FailureRead,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct FailureRead {
    kind: FailureKind,
    limit: Option<LimitWord>,
}

/// The limit an answer to Application code names, when it is `{ error: {
/// kind: "limit", limit } }`: read as a type; any other answer (rows
/// included) is refused at its first member, not copied.
#[must_use]
pub fn limit_answered(answer: &Open) -> Option<LimitWord> {
    let read = answer.to::<AnsweredFailure>().ok()?;
    if read.error.kind == FailureKind::Limit {
        read.error.limit
    } else {
        None
    }
}

/// Why a `fetch` could not reach the host.
pub use super::vocabulary::ReachWord as Why;

impl Failed {
    fn bare(kind: FailureKind) -> Self {
        Self {
            kind,
            detail: Detail::Bare {},
        }
    }

    fn message(kind: FailureKind, message: &'static str) -> Self {
        Self {
            kind,
            detail: Detail::Message { message },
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
    pub fn malformed(problem: &'static str) -> Self {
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
    pub fn invalid_key(rule: crate::storage::key::Rule) -> Self {
        Self {
            kind: FailureKind::InvalidKey,
            detail: Detail::InvalidKey {
                rule,
                message: rule.message(),
            },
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
    pub fn not_reachable(why: crate::storage::Unreachable) -> Self {
        Self {
            kind: FailureKind::NotReachable,
            detail: Detail::NotReachable { reason: why },
        }
    }

    /// A `get`'s range starts past the end of a file of `size` bytes.
    #[must_use]
    pub fn range_not_satisfiable(size: u64) -> Self {
        Self {
            kind: FailureKind::RangeNotSatisfiable,
            detail: Detail::Size {
                size,
                message: "the range starts at or past the end of the file: `size` says how many bytes it has",
            },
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
        kind: ResourceKind,
        #[serde(skip_serializing_if = "Option::is_none")]
        declared_kind: Option<ResourceKind>,
    },
    RegisteredElsewhere {
        resource: String,
        kind: ResourceKind,
        #[serde(skip_serializing_if = "Option::is_none")]
        registered_kind: Option<ResourceKind>,
    },
    DeclaredLower {
        resource: String,
        declared: AccessLevel,
        needed: AccessLevel,
    },
    NoGrant {
        resource: String,
        user: crate::user::UserId,
        needed: AccessLevel,
        held: Option<AccessLevel>,
        /// The Grant that gives `held`; null when `held` is.
        through: Option<NamedView<'static>>,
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

/// Whom a `no-grant` refusal is about: the Resource, the User, and whom to
/// ask. A struct, so that two names are never in the wrong order.
pub(super) struct Asked<'a> {
    pub(super) resource: &'a str,
    pub(super) user: &'a crate::user::UserId,
    pub(super) contact: &'a str,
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
        asked: ResourceKind,
        other: Option<ResourceKind>,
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
        asked: ResourceKind,
        other: Option<ResourceKind>,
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
        declared: AccessLevel,
        needed: AccessLevel,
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
        asked: &Asked<'_>,
        needed: AccessLevel,
        held: Option<AccessLevel>,
        through: Option<authz::Holder<'_>>,
        fix: String,
    ) -> Self {
        Self::new(
            Reason::NoGrant,
            Extras::NoGrant {
                resource: asked.resource.to_owned(),
                // Copied once, into the refusal Application code receives.
                user: asked.user.clone(),
                needed,
                held,
                // Copied once, as the user.
                through: through.map(|holder| NamedView::of_holder(holder).into_owned()),
                contact: asked.contact.to_owned(),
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
    pub fn to_wire(&self) -> Open {
        Said::refusal(self).into_boundary().answer
    }
}
