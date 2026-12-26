//! What Application code passes an operation, read as types (docs/adr/0029,
//! Rust rule 15): each operation's arguments are a type that derives
//! `Deserialize` with `deny_unknown_fields` (a member the operation does not
//! take is refused, and so is one given twice), read once, and then checked
//! for what the contract says beyond the shape.
//!
//! A refusal to read is `malformed`: the answer's `message` is one fixed
//! sentence ([`Problem::words`]) that never names what was sent. A member
//! whose value is not what the contract takes says its own sentence; a
//! shape that is wrong as a whole (not an object, a member the operation
//! does not take) says the operation's. The sentence travels through serde's
//! value: a member reader never fails, it gives the member's [`Problem`] as
//! the member's value (a [`Given`]), and the one reader of each operation says
//! the first one in the order of its members; what serde says on its own
//! (it names fields, it quotes values) is never passed on, and nothing is
//! compared as text.
//!
//! An absent member and a `null` one are different things here, as they
//! always were: `null` is a value of the wrong kind unless the contract
//! says it is taken (a `params` of `null` is none; a `body` of `null` is an
//! empty file).
//!
//! A history's `key` is read into `own_db::HistoryKey`, the type
//! `own_db::HistoryRead` holds.

use serde::Deserialize;
use serde::de::{Deserializer, IntoDeserializer};
use serde_json::Number;

use crate::calendar::Timestamp;
use crate::executor::{Isolation, Param, Values};
use crate::http_read::{Conditions, HeaderTexts, Members, RangeAsk};
use crate::open::{ObjectOnly, Open};
use crate::own_db::{HistoryKey, HistoryRead};
use crate::platform_db::IDENTIFIER_BYTES;
use crate::storage::cursor::Sealer;
use crate::storage::{DEFAULT_PAGE, Delimiter, PAGE, Position, Reading, is_content_type};

/// What Application code passed an operation, as the engine's boundary hands
/// it over (an [`Open`]): the one type the readers below take, each reading
/// it as its type through `into_deserializer`.
pub struct Args(Open);

impl Args {
    /// The arguments as the boundary gave them.
    #[must_use]
    pub fn of(args: impl Into<Open>) -> Self {
        Self(args.into())
    }

    /// Move the payload into the queue request. This shape cannot supply
    /// an interval, credentials, an Application, or a User.
    pub(super) fn enqueue(self) -> Option<crate::jobs::OneOff> {
        object(self.0)
    }
}

// ------------------------------------------------------------------- problems

listed! {
    /// Why the arguments of an operation cannot be read: one fixed sentence
    /// for each (`words()`), never naming what was sent. `ALL` lists every
    /// problem in the order of the variants, made with them.
    pub Problem {
        Actor,
        Own,
        Resource,
        Target,
        TxType,
        TxWithTarget,
        Values,
        Sql,
        SqlNul,
        Params,
        Param,
        CallShape,
        BeginShape,
        Access,
        Isolation,
        HistoryShape,
        HistoryOwn,
        Table,
        Schema,
        Names,
        Key,
        HistoryLimit,
        Before,
        EndShape,
        StorageShape,
        StorageResource,
        StorageOwn,
        FileKey,
        BodyMissing,
        BodyKinds,
        BodyLocked,
        BodyRead,
        ContentType,
        Prefix,
        Delimiter,
        StorageLimit,
        CursorType,
        CursorBad,
        Range,
        OnlyIf,
    }
}

impl Problem {
    /// The sentence the answer's `message` carries.
    #[must_use]
    pub const fn words(self) -> &'static str {
        match self {
            Self::Actor => "`as` must be \"user\" (the default) or \"application\"",
            Self::Own => "`own` must be exactly true, and then no `resource` is given",
            Self::Resource => "`resource` must be the name of a Resource, as a string",
            Self::Target => {
                "name exactly one target: `own: true` for the Application's own database, or `resource` with the name of a Resource"
            }
            Self::TxType | Self::EndShape => "`tx` must be the id of a transaction, as a string",
            Self::TxWithTarget => {
                "`tx` names the transaction, and with it the target and the actor: give no `resource`, `own` or `as` beside it"
            }
            Self::Values => "`values` must be \"text\", or not given",
            Self::Sql => "`sql` must be one statement, as a string",
            Self::SqlNul => "`sql` must not hold a NUL character",
            Self::Params => "`params` must be an array",
            Self::Param => "each of `params` must be null, a string, a number or a boolean",
            Self::CallShape => {
                "the arguments must be an object: { own: true, as, sql, params }, { resource, as, sql, params } or { tx, sql, params }, with no other member"
            }
            Self::BeginShape => {
                "the arguments must be an object: { own: true, as, access, isolation } or { resource, as, access, isolation }, with no other member"
            }
            Self::Access => "`access` must be \"read\" or \"write\"",
            Self::Isolation => {
                "`isolation` must be \"read committed\", \"repeatable read\" or \"serializable\", or not given"
            }
            Self::HistoryShape => {
                "the arguments must be an object: { own: true, as, schema, table, key, limit, before, values }, with no other member"
            }
            Self::HistoryOwn => {
                "`own` must be exactly true: the Change history is kept only for the own database"
            }
            Self::Table => "`table` must be the table's name, as a string",
            Self::Schema => {
                "`schema` must be the schema's name, as a string (public when not given)"
            }
            Self::Names => "`schema` and `table` are names of at most 63 bytes",
            Self::Key => {
                "`key` must be an object naming the row by its primary key's columns, each value null, a string, a number or a boolean"
            }
            Self::HistoryLimit | Self::StorageLimit => {
                "`limit` must be an integer from 1 to 1000 (100 when not given)"
            }
            Self::Before => "`before` must be a change's id: a string of decimal digits",
            Self::StorageShape => {
                "use `own: true` instead of `resource` for private files; the arguments must be an object: { resource, as, key, body, content_type } or, for storage.get, { resource, as, key, range, only_if } or, for storage.list, { resource, as, prefix, delimiter, limit, cursor }, with no other member"
            }
            Self::StorageResource => {
                "`resource` must be the name of a Storage Resource, as a string"
            }
            Self::StorageOwn => {
                "`own` must be exactly true for private files, requires `as` \"application\", and takes no `resource`: private Storage belongs to the Application"
            }
            Self::FileKey => "`key` must be the file's key, as a string",
            Self::BodyMissing => "`body` must be given, or `null` for an empty file",
            Self::BodyKinds => {
                "`body` must be a ReadableStream, a string, an ArrayBuffer, an ArrayBufferView, or null (an empty file)"
            }
            Self::BodyLocked => {
                "`body` is a ReadableStream that is locked: a put takes the stream itself, not a stream another reader holds"
            }
            Self::BodyRead => {
                "`body` is a ReadableStream that has already been read: a put takes a stream nobody has read from"
            }
            Self::ContentType => {
                "`content_type` must be 1 to 255 bytes of printable ASCII holding a /, or not given"
            }
            Self::Prefix => "`prefix` must be a string, or not given",
            Self::Delimiter => "`delimiter` must be \"/\", or not given",
            Self::Range => {
                "`range` must be exactly one of { offset, length } (at least one), { suffix } or { header }: whole non-negative integers a JavaScript number holds exactly, and a header's text of at most 4 KiB"
            }
            Self::OnlyIf => {
                "`only_if` must be some of { etag_matches, etag_does_not_match, uploaded_before, uploaded_after } (the times as RFC 3339) or { headers } with some of { if_match, if_none_match, if_modified_since, if_unmodified_since, if_range }, each a header's text of at most 4 KiB"
            }
            Self::CursorType => "`cursor` must be a cursor a list answered, as a string",
            Self::CursorBad => {
                "`cursor` must be a cursor a list of this Storage namespace with this prefix and delimiter answered"
            }
        }
    }
}

/// Why the arguments cannot be read: a fixed sentence that never names what
/// was sent (the answer's `message`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{}", self.words())]
pub struct Malformed(pub Problem);

impl Malformed {
    /// The sentence the answer's `message` carries.
    #[must_use]
    pub fn words(self) -> &'static str {
        self.0.words()
    }
}

/// A member of the arguments, when given: what it is, or the problem with it.
/// A member reader never fails the read of the whole, so that the problem
/// that is said is chosen by the operation's reader, in its order, and is
/// never read back out of an error's text.
type Given<T> = Option<Result<T, Problem>>;

/// The member as the operation's reader takes it: absent, or its value, or
/// the problem it has.
fn got<T>(given: Given<T>) -> Result<Option<T>, Malformed> {
    given.transpose().map_err(Malformed)
}

/// `T` from `args`, which must be an object (a sequence is refused, as a
/// derived reader would take its members in order); anything else wrong as a
/// whole is `shape`. `args` is the [`Open`] itself (a string moved out, never copied) or a
/// reference to it (a string lent).
fn read<'de, T, I>(args: I, shape: Problem) -> Result<T, Malformed>
where
    T: Deserialize<'de>,
    I: IntoDeserializer<'de, serde_json::Error>,
{
    object(args).ok_or(Malformed(shape))
}

fn object<'de, T, I>(args: I) -> Option<T>
where
    T: Deserialize<'de>,
    I: IntoDeserializer<'de, serde_json::Error>,
{
    let args = args.into_deserializer();
    ObjectOnly::<T>::deserialize(args).ok().map(|only| only.0)
}

// ------------------------------------------------------------ member readers

/// A member that, when given, must be a `$t`; anything else, `null` too, is
/// `$problem`.
macro_rules! member {
    ($name:ident, $t:ty, $problem:expr) => {
        fn $name<'de, D: Deserializer<'de>>(d: D) -> Result<Given<$t>, D::Error> {
            Ok(Some(<$t>::deserialize(d).map_err(|_| $problem)))
        }
    };
}

/// The same, borrowed from the arguments it is read from.
macro_rules! member_ref {
    ($name:ident, $problem:expr) => {
        fn $name<'de, D: Deserializer<'de>>(d: D) -> Result<Given<&'de str>, D::Error> {
            Ok(Some(<&'de str>::deserialize(d).map_err(|_| $problem)))
        }
    };
}

member_ref!(text, Problem::Resource);
member_ref!(tx_member, Problem::TxType);
member_ref!(sql_member, Problem::Sql);
member!(table_member, String, Problem::Table);
member!(schema_member, String, Problem::Schema);
member!(before_member, String, Problem::Before);
member!(key_member, String, Problem::FileKey);
member!(prefix_member, String, Problem::Prefix);
member!(content_type_member, String, Problem::ContentType);
member!(storage_resource, String, Problem::StorageResource);

/// `own`, which is exactly `true` when given.
#[derive(Clone, Copy, Debug)]
struct Own;

/// `own` as `problem` says when it is not exactly `true`.
fn own_as<'de, D: Deserializer<'de>>(d: D, problem: Problem) -> Result<Given<Own>, D::Error> {
    Ok(Some(match bool::deserialize(d) {
        Ok(true) => Ok(Own),
        _ => Err(problem),
    }))
}

fn own_member<'de, D: Deserializer<'de>>(d: D) -> Result<Given<Own>, D::Error> {
    own_as(d, Problem::Own)
}

/// `own` of a history, whose sentence is its own.
fn history_own<'de, D: Deserializer<'de>>(d: D) -> Result<Given<Own>, D::Error> {
    own_as(d, Problem::HistoryOwn)
}

/// Private files require the literal `true`.
fn storage_own<'de, D: Deserializer<'de>>(d: D) -> Result<Given<Own>, D::Error> {
    own_as(d, Problem::StorageOwn)
}

/// Who a statement runs as: the words of [`authz::Actor`].
fn actor_member<'de, D: Deserializer<'de>>(d: D) -> Result<Given<authz::Actor>, D::Error> {
    Ok(Some(
        authz::Actor::deserialize(d).map_err(|_| Problem::Actor),
    ))
}

/// How the values of a result come: `"text"`.
#[derive(Deserialize)]
enum ValuesWord {
    #[serde(rename = "text")]
    Text,
}

fn values_member<'de, D: Deserializer<'de>>(d: D) -> Result<Given<Values>, D::Error> {
    Ok(Some(match ValuesWord::deserialize(d) {
        Ok(ValuesWord::Text) => Ok(Values::Text),
        Err(_) => Err(Problem::Values),
    }))
}

/// A parameter as the raw interface takes it.
///
/// `Text` is tried first, and the order matters: an untagged reader tries
/// the variants in turn, and each that refuses a string writes the string
/// into its error (`invalid type: string "..."`, escaped character by
/// character). Tried after three others, a parameter of 8 MiB cost about
/// 200 ms of the request's CPU time for errors nobody reads, and ten such
/// calls ended a request that may make any number of them
/// (`blackbox/tests/host_call_held.rs`). A string matches only `Text`, so
/// what is taken is the same in either order.
#[derive(Deserialize)]
#[serde(untagged)]
enum ParamWire {
    Text(String),
    Null(()),
    Bool(bool),
    Number(Number),
}

fn param_of(wire: ParamWire) -> Param {
    match wire {
        ParamWire::Null(()) => Param::Null,
        ParamWire::Bool(true) => Param::Text("true".into()),
        ParamWire::Bool(false) => Param::Text("false".into()),
        ParamWire::Number(number) => Param::Text(number.to_string()),
        ParamWire::Text(text) => Param::Text(text),
    }
}

/// A parameter or the problem with it: a parameter that is none of the kinds
/// does not fail the read of the list.
struct OneParam(Result<Param, Problem>);

impl<'de> Deserialize<'de> for OneParam {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        Ok(Self(
            ParamWire::deserialize(d)
                .map(param_of)
                .map_err(|_| Problem::Param),
        ))
    }
}

/// `params`: an array of parameters, or `null`, which is none.
fn params_member<'de, D: Deserializer<'de>>(d: D) -> Result<Given<Vec<Param>>, D::Error> {
    Ok(Some(match Option::<Vec<OneParam>>::deserialize(d) {
        Ok(params) => params
            .unwrap_or_default()
            .into_iter()
            .map(|one| one.0)
            .collect(),
        Err(_) => Err(Problem::Params),
    }))
}

// ---------------------------------------------------------------- call, begin

/// Which target an operation is on, and as whom.
#[derive(Clone, Copy, Debug)]
pub enum Target<'a> {
    /// The Application's own database.
    Own,
    /// A Resource, by name.
    Resource(&'a str),
    /// A transaction of the request in flight, by its id: its target and
    /// actor are the transaction's.
    Tx(&'a str),
}

/// A transaction id must first be resolved against this request's open
/// transactions before an operation can ask for a Grant.
#[derive(Clone, Copy, Debug)]
pub(super) enum Resolved<'a> {
    Own,
    Resource(&'a str),
}

impl<'a> From<Resolved<'a>> for Target<'a> {
    fn from(target: Resolved<'a>) -> Self {
        match target {
            Resolved::Own => Self::Own,
            Resolved::Resource(name) => Self::Resource(name),
        }
    }
}

/// The target of arguments that name `own` or `resource`.
fn target_of<'a>(own: Option<Own>, resource: Option<&'a str>) -> Result<Resolved<'a>, Malformed> {
    match (own, resource) {
        (Some(Own), None) => Ok(Resolved::Own),
        (None, Some(name)) => Ok(Resolved::Resource(name)),
        (Some(Own), Some(_)) | (None, None) => Err(Malformed(Problem::Target)),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CallWire<'a> {
    #[serde(default, deserialize_with = "tx_member", borrow)]
    tx: Given<&'a str>,
    #[serde(default, deserialize_with = "own_member")]
    own: Given<Own>,
    #[serde(default, deserialize_with = "text", borrow)]
    resource: Given<&'a str>,
    #[serde(rename = "as", default, deserialize_with = "actor_member")]
    actor: Given<authz::Actor>,
    #[serde(default, deserialize_with = "values_member")]
    values: Given<Values>,
    #[serde(default, deserialize_with = "sql_member", borrow)]
    sql: Given<&'a str>,
    #[serde(default, deserialize_with = "params_member")]
    params: Given<Vec<Param>>,
}

/// The arguments of `query`, `execute` and `sql` (blackbox/CONTRACT.md,
/// "Operations on a shared database" and "Operations on the own database"):
/// exactly one of `own: true` and `resource`; `as` absent, `"user"` or
/// `"application"`; or instead of all three `tx`, a transaction's id
/// ("Transactions"); `values` absent or `"text"` ("The SDK: Values").
pub struct Call<'a> {
    pub target: Target<'a>,
    pub actor: authz::Actor,
    pub sql: &'a str,
    pub params: Vec<Param>,
    pub values: Values,
}

impl<'a> Call<'a> {
    /// The arguments, read.
    pub fn read(args: &'a Args) -> Result<Self, Malformed> {
        let wire: CallWire<'a> = read(&args.0, Problem::CallShape)?;
        let tx = got(wire.tx)?;
        let own = got(wire.own)?;
        let resource = got(wire.resource)?;
        let actor = got(wire.actor)?;
        let values = got(wire.values)?;
        let sql = got(wire.sql)?;
        let params = got(wire.params)?;
        let (target, actor) = match tx {
            Some(id) => {
                if own.is_some() || resource.is_some() || actor.is_some() {
                    return Err(Malformed(Problem::TxWithTarget));
                }
                // The transaction's own actor is used, not this.
                (Target::Tx(id), authz::Actor::User)
            }
            None => (
                target_of(own, resource)?.into(),
                actor.unwrap_or(authz::Actor::User),
            ),
        };
        let sql = sql.ok_or(Malformed(Problem::Sql))?;
        if sql.contains('\0') {
            return Err(Malformed(Problem::SqlNul));
        }
        Ok(Self {
            target,
            actor,
            sql,
            params: params.unwrap_or_default(),
            values: values.unwrap_or_default(),
        })
    }
}

/// The level a transaction asks for: `read` or `write`; `structure` is a
/// level, but a transaction cannot ask for it.
fn access_member<'de, D: Deserializer<'de>>(d: D) -> Result<Given<authz::AccessLevel>, D::Error> {
    Ok(Some(match authz::AccessLevel::deserialize(d) {
        Ok(level @ (authz::AccessLevel::Read | authz::AccessLevel::Write)) => Ok(level),
        Ok(authz::AccessLevel::Structure) | Err(_) => Err(Problem::Access),
    }))
}

fn isolation_member<'de, D: Deserializer<'de>>(d: D) -> Result<Given<Isolation>, D::Error> {
    Ok(Some(
        String::deserialize(d)
            .ok()
            .and_then(|name| Isolation::of(&name))
            .ok_or(Problem::Isolation),
    ))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BeginWire<'a> {
    #[serde(default, deserialize_with = "own_member")]
    own: Given<Own>,
    #[serde(default, deserialize_with = "text", borrow)]
    resource: Given<&'a str>,
    #[serde(rename = "as", default, deserialize_with = "actor_member")]
    actor: Given<authz::Actor>,
    #[serde(default, deserialize_with = "access_member")]
    access: Given<authz::AccessLevel>,
    #[serde(default, deserialize_with = "isolation_member")]
    isolation: Given<Isolation>,
}

/// The arguments of `tx.begin` (blackbox/CONTRACT.md, "Transactions: Through
/// the raw interface"): a target and actor as for `query`, `access`
/// (`"read"` or `"write"`) and, optionally, `isolation`.
#[derive(Debug)]
pub struct Begin<'a> {
    pub target: Resolved<'a>,
    pub actor: authz::Actor,
    pub access: authz::AccessLevel,
    pub isolation: Option<Isolation>,
}

impl<'a> Begin<'a> {
    /// The arguments, read.
    pub fn read(args: &'a Args) -> Result<Self, Malformed> {
        let wire: BeginWire<'a> = read(&args.0, Problem::BeginShape)?;
        let own = got(wire.own)?;
        let resource = got(wire.resource)?;
        let actor = got(wire.actor)?;
        let access = got(wire.access)?;
        let isolation = got(wire.isolation)?;
        Ok(Self {
            target: target_of(own, resource)?,
            actor: actor.unwrap_or(authz::Actor::User),
            access: access.ok_or(Malformed(Problem::Access))?,
            isolation,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EndWire<'a> {
    #[serde(default, deserialize_with = "tx_member", borrow)]
    tx: Given<&'a str>,
}

/// The id of the transaction `tx.commit` and `tx.rollback` name.
pub fn read_end(args: &Args) -> Result<&str, Malformed> {
    let wire: EndWire<'_> = read(&args.0, Problem::EndShape)?;
    got(wire.tx)?.ok_or(Malformed(Problem::TxType))
}

// -------------------------------------------------------------------- history

/// A history's `key`: an object of null, string, number or boolean values.
struct KeyWire(HistoryKey);

fn key_columns<'de, D: Deserializer<'de>>(d: D) -> Result<Given<KeyWire>, D::Error> {
    Ok(Some(
        ObjectOnly::<HistoryKey>::deserialize(d)
            .map(|only| KeyWire(only.0))
            .map_err(|_| Problem::Key),
    ))
}

/// The most changes one `history` answers; and how many when `limit` is
/// not given (blackbox/CONTRACT.md, "Reading: the operation `history`").
const HISTORY_LIMIT: i64 = 1000;
const HISTORY_DEFAULT_LIMIT: i64 = 100;

/// The longest name of a schema or table `history` takes, in bytes.
const HISTORY_NAME_BYTES: usize = IDENTIFIER_BYTES;

fn history_limit<'de, D: Deserializer<'de>>(d: D) -> Result<Given<i64>, D::Error> {
    Ok(Some(match i64::deserialize(d) {
        Ok(limit) if (1..=HISTORY_LIMIT).contains(&limit) => Ok(limit),
        _ => Err(Problem::HistoryLimit),
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryWire {
    #[serde(default, deserialize_with = "history_own")]
    own: Given<Own>,
    #[serde(rename = "as", default, deserialize_with = "actor_member")]
    actor: Given<authz::Actor>,
    #[serde(default, deserialize_with = "table_member")]
    table: Given<String>,
    #[serde(default, deserialize_with = "schema_member")]
    schema: Given<String>,
    #[serde(default, deserialize_with = "key_columns")]
    key: Given<KeyWire>,
    #[serde(default, deserialize_with = "history_limit")]
    limit: Given<i64>,
    #[serde(default, deserialize_with = "before_member")]
    before: Given<String>,
    #[serde(default, deserialize_with = "values_member")]
    values: Given<Values>,
}

/// The arguments of `history`, read strictly: `own` exactly `true`; `as`
/// as for `query`; `table` a string; `schema` a string, `public` when not
/// given, neither longer than 63 bytes; `key` an object whose values are
/// each null, a string, a number or a boolean; `limit` an integer from 1 to
/// 1000; `before` a string of decimal digits; `values` as for `query`.
pub fn read_history(args: &Args) -> Result<HistoryAsked, Malformed> {
    let wire: HistoryWire = read(&args.0, Problem::HistoryShape)?;
    let own = got(wire.own)?;
    let actor = got(wire.actor)?;
    let table = got(wire.table)?;
    let schema = got(wire.schema)?;
    let key = got(wire.key)?;
    let limit = got(wire.limit)?;
    let before = got(wire.before)?;
    let values = got(wire.values)?;
    if own.is_none() {
        return Err(Malformed(Problem::HistoryOwn));
    }
    let table = table.ok_or(Malformed(Problem::Table))?;
    let schema = schema.unwrap_or_else(|| "public".to_owned());
    // No name in Postgres is longer (NAMEDATALEN - 1); this also bounds
    // what of the caller's goes into the entry's `statement`.
    if table.len() > HISTORY_NAME_BYTES || schema.len() > HISTORY_NAME_BYTES {
        return Err(Malformed(Problem::Names));
    }
    let before = match before {
        None => i64::MAX,
        Some(id) if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) => {
            // An id past the greatest there can be leaves nothing out.
            id.parse::<i64>().unwrap_or(i64::MAX)
        }
        Some(_) => return Err(Malformed(Problem::Before)),
    };
    Ok(HistoryAsked {
        actor: actor.unwrap_or(authz::Actor::User),
        read: HistoryRead {
            schema,
            table,
            key: key.map(|key| key.0),
            limit: limit.unwrap_or(HISTORY_DEFAULT_LIMIT),
            before,
            values: values.unwrap_or_default(),
        },
    })
}

/// A `history` call read: who it is as, and what it asks for.
pub struct HistoryAsked {
    pub actor: authz::Actor,
    pub read: HistoryRead,
}

// -------------------------------------------------------------------- storage

/// A put's body as the raw interface's arguments carry it: what the
/// platform's glue (the engine's `prelude.js`) made of what the code
/// passed.
pub enum PutBody {
    /// `null`: an empty file.
    Empty,
    /// A string, written as UTF-8.
    Text(String),
    /// A stream the host itself feeds (the request's own body, another
    /// file's), named by its native id.
    Native(u64),
    /// A stream the glue pumps into (the code's own stream, or the bytes
    /// of an `ArrayBuffer` or view it held at once), named by the id of
    /// the stream it made; the body's length when the glue knew it.
    Pumped { id: u64, length: Option<u64> },
    /// No stream of the code's own was free to pump into: the put fails
    /// `unavailable` in its place in the order.
    Busy,
}

/// What the glue hands over in place of what JSON cannot carry. Application
/// arguments cannot create a private marker for an unmapped engine stream.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Marker {
    #[serde(rename = "$native")]
    native: Option<u64>,
    #[serde(rename = "$pumped")]
    pumped: Option<u64>,
    #[serde(rename = "$length")]
    length: Option<u64>,
    #[serde(rename = "$locked")]
    locked: Option<bool>,
    #[serde(rename = "$closed")]
    closed: Option<bool>,
    #[serde(rename = "$busy")]
    busy: Option<bool>,
}

/// Reads a put's `body` in one pass, taking the text by ownership (no copy
/// of a string the code passed) and a marker as a map only: a sequence is
/// no marker.
struct BodyReader;

impl<'de> serde::de::Visitor<'de> for BodyReader {
    type Value = Result<PutBody, Problem>;

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a body")
    }

    fn visit_unit<E: serde::de::Error>(self) -> Result<Self::Value, E> {
        Ok(Ok(PutBody::Empty))
    }

    fn visit_string<E: serde::de::Error>(self, text: String) -> Result<Self::Value, E> {
        Ok(Ok(PutBody::Text(text)))
    }

    fn visit_str<E: serde::de::Error>(self, text: &str) -> Result<Self::Value, E> {
        // Only a deserializer that cannot hand the text over owned comes here
        // (the engine's arguments are a `Value`, which does): the copy is
        // the text's own, at most the arguments' 8 MiB bound.
        Ok(Ok(PutBody::Text(text.to_owned())))
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        Ok(
            match Marker::deserialize(serde::de::value::MapAccessDeserializer::new(map)) {
                Ok(marker) => marker.body(),
                Err(_) => Err(Problem::BodyKinds),
            },
        )
    }
}

impl Marker {
    /// What the marker says the body is.
    fn body(self) -> Result<PutBody, Problem> {
        match self {
            Self {
                native: Some(id),
                pumped: None,
                length: None,
                locked: None,
                closed: None,
                busy: None,
            } => Ok(PutBody::Native(id)),
            Self {
                native: None,
                pumped: Some(id),
                length,
                locked: None,
                closed: None,
                busy: None,
            } => Ok(PutBody::Pumped { id, length }),
            Self {
                native: None,
                pumped: None,
                length: None,
                locked: Some(true),
                closed: None,
                busy: None,
            } => Err(Problem::BodyLocked),
            Self {
                native: None,
                pumped: None,
                length: None,
                locked: None,
                closed: Some(true),
                busy: None,
            } => Err(Problem::BodyRead),
            Self {
                native: None,
                pumped: None,
                length: None,
                locked: None,
                closed: None,
                busy: Some(true),
            } => Ok(PutBody::Busy),
            _ => Err(Problem::BodyKinds),
        }
    }
}

fn body_member<'de, D: Deserializer<'de>>(d: D) -> Result<Given<PutBody>, D::Error> {
    Ok(Some(
        d.deserialize_any(BodyReader)
            .unwrap_or(Err(Problem::BodyKinds)),
    ))
}

fn content_type_checked<'de, D: Deserializer<'de>>(d: D) -> Result<Given<String>, D::Error> {
    Ok(Some(match content_type_member(d)? {
        Some(Ok(given)) if is_content_type(&given) => Ok(given),
        _ => Err(Problem::ContentType),
    }))
}

fn delimiter_member<'de, D: Deserializer<'de>>(d: D) -> Result<Given<Delimiter>, D::Error> {
    Ok(Some(match String::deserialize(d) {
        Ok(d) if d == "/" => Ok(Delimiter::Slash),
        _ => Err(Problem::Delimiter),
    }))
}

fn page_member<'de, D: Deserializer<'de>>(d: D) -> Result<Given<usize>, D::Error> {
    Ok(Some(
        match u64::deserialize(d)
            .ok()
            .and_then(|n| usize::try_from(n).ok())
        {
            Some(limit) if (1..=PAGE).contains(&limit) => Ok(limit),
            _ => Err(Problem::StorageLimit),
        },
    ))
}

member!(cursor_member, String, Problem::CursorType);

/// `head`, `get` and `delete`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyWireArgs {
    #[serde(default, deserialize_with = "storage_resource")]
    resource: Given<String>,
    #[serde(default, deserialize_with = "storage_own")]
    own: Given<Own>,
    #[serde(rename = "as", default, deserialize_with = "actor_member")]
    actor: Given<authz::Actor>,
    #[serde(default, deserialize_with = "key_member")]
    key: Given<String>,
}

/// The most a header's text is: 4 KiB.
const HEADER_BYTES: usize = 4096;

/// The most a JavaScript number holds as a whole number exactly: 2^53 - 1.
const MOST_EXACT: u64 = (1 << 53) - 1;

/// A whole non-negative integer a JavaScript number holds exactly.
#[derive(Deserialize)]
#[serde(try_from = "u64")]
struct Exact(u64);

/// A number past what a JavaScript number holds exactly.
#[derive(Debug, thiserror::Error)]
#[error("more than a JavaScript number holds exactly")]
struct TooLarge;

impl TryFrom<u64> for Exact {
    type Error = TooLarge;

    fn try_from(n: u64) -> Result<Self, TooLarge> {
        if n > MOST_EXACT {
            return Err(TooLarge);
        }
        Ok(Self(n))
    }
}

/// A header's text, of at most [`HEADER_BYTES`].
#[derive(Deserialize)]
#[serde(try_from = "String")]
struct HeaderText(String);

/// A header's text of more than [`HEADER_BYTES`].
#[derive(Debug, thiserror::Error)]
#[error("a header's text is at most 4 KiB")]
struct TooLong;

impl TryFrom<String> for HeaderText {
    type Error = TooLong;

    fn try_from(text: String) -> Result<Self, TooLong> {
        if text.len() > HEADER_BYTES {
            return Err(TooLong);
        }
        Ok(Self(text))
    }
}

/// A time as RFC 3339 text.
#[derive(Deserialize)]
#[serde(try_from = "String")]
struct RfcTime(Timestamp);

/// A text that is no time.
#[derive(Debug, thiserror::Error)]
#[error("not a time as RFC 3339 text")]
struct NotATime;

impl TryFrom<String> for RfcTime {
    type Error = NotATime;

    fn try_from(text: String) -> Result<Self, NotATime> {
        Timestamp::parse(&text).map(Self).ok_or(NotATime)
    }
}

member!(exact_member, Exact, Problem::Range);
member!(range_header_member, HeaderText, Problem::Range);
member!(range_wire_member, ObjectOnly<RangeWire>, Problem::Range);
member!(etag_member, String, Problem::OnlyIf);
member!(rfc_member, RfcTime, Problem::OnlyIf);
member!(header_member, HeaderText, Problem::OnlyIf);
member!(only_if_wire_member, ObjectOnly<OnlyIfWire>, Problem::OnlyIf);
member!(
    headers_wire_member,
    ObjectOnly<HeadersWire>,
    Problem::OnlyIf
);

/// `range`: one of its three forms.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RangeWire {
    #[serde(default, deserialize_with = "exact_member")]
    offset: Given<Exact>,
    #[serde(default, deserialize_with = "exact_member")]
    length: Given<Exact>,
    #[serde(default, deserialize_with = "exact_member")]
    suffix: Given<Exact>,
    #[serde(default, deserialize_with = "range_header_member")]
    header: Given<HeaderText>,
}

impl RangeWire {
    fn ask(self) -> Result<RangeAsk, Problem> {
        let offset = got(self.offset).map_err(|m| m.0)?.map(|n| n.0);
        let length = got(self.length).map_err(|m| m.0)?.map(|n| n.0);
        let suffix = got(self.suffix).map_err(|m| m.0)?.map(|n| n.0);
        let header = got(self.header).map_err(|m| m.0)?.map(|text| text.0);
        match (offset, length, suffix, header) {
            (offset, length, None, None) if offset.is_some() || length.is_some() => {
                Ok(RangeAsk::Explicit { offset, length })
            }
            (None, None, Some(suffix), None) => Ok(RangeAsk::Suffix(suffix)),
            (None, None, None, Some(header)) => Ok(RangeAsk::of_header(Some(&header))),
            _ => Err(Problem::Range),
        }
    }
}

fn range_member<'de, D: Deserializer<'de>>(d: D) -> Result<Given<RangeAsk>, D::Error> {
    Ok(Some(match range_wire_member(d)? {
        Some(Ok(wire)) => wire.0.ask(),
        Some(Err(problem)) => Err(problem),
        None => Err(Problem::Range),
    }))
}

/// `only_if` as the four members, or `headers`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct OnlyIfWire {
    #[serde(default, deserialize_with = "etag_member")]
    etag_matches: Given<String>,
    #[serde(default, deserialize_with = "etag_member")]
    etag_does_not_match: Given<String>,
    #[serde(default, deserialize_with = "rfc_member")]
    uploaded_before: Given<RfcTime>,
    #[serde(default, deserialize_with = "rfc_member")]
    uploaded_after: Given<RfcTime>,
    #[serde(default, deserialize_with = "headers_wire_member")]
    headers: Given<ObjectOnly<HeadersWire>>,
}

/// `only_if.headers`: the five header texts. The members are named as the
/// raw interface names them; the Rust names say what each is a text of.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HeadersWire {
    #[serde(default, deserialize_with = "header_member")]
    if_match: Given<HeaderText>,
    #[serde(default, deserialize_with = "header_member")]
    if_none_match: Given<HeaderText>,
    #[serde(
        rename = "if_modified_since",
        default,
        deserialize_with = "header_member"
    )]
    if_modified: Given<HeaderText>,
    #[serde(
        rename = "if_unmodified_since",
        default,
        deserialize_with = "header_member"
    )]
    if_unmodified: Given<HeaderText>,
    #[serde(default, deserialize_with = "header_member")]
    if_range: Given<HeaderText>,
}

impl HeadersWire {
    fn conditions(self) -> Result<Conditions, Problem> {
        let text = |given: Given<HeaderText>| {
            got(given)
                .map_err(|malformed| malformed.0)
                .map(|text| text.map(|text| text.0))
        };
        let (if_match, if_none_match) = (text(self.if_match)?, text(self.if_none_match)?);
        let (if_modified, if_unmodified) = (text(self.if_modified)?, text(self.if_unmodified)?);
        let if_range = text(self.if_range)?;
        let texts = [
            &if_match,
            &if_none_match,
            &if_modified,
            &if_unmodified,
            &if_range,
        ];
        if texts.iter().all(|text| text.is_none()) {
            return Err(Problem::OnlyIf);
        }
        Ok(Conditions::of_headers(&HeaderTexts {
            if_match: if_match.as_deref(),
            if_none_match: if_none_match.as_deref(),
            if_changed: if_modified.as_deref(),
            if_unchanged: if_unmodified.as_deref(),
            if_range: if_range.as_deref(),
        }))
    }
}

impl OnlyIfWire {
    fn conditions(self) -> Result<Conditions, Problem> {
        let problem = |malformed: Malformed| malformed.0;
        let etag_matches = got(self.etag_matches).map_err(problem)?;
        let etag_does_not_match = got(self.etag_does_not_match).map_err(problem)?;
        let uploaded_before = got(self.uploaded_before).map_err(problem)?.map(|t| t.0);
        let uploaded_after = got(self.uploaded_after).map_err(problem)?.map(|t| t.0);
        let headers = got(self.headers).map_err(problem)?;
        match headers {
            Some(headers)
                if etag_matches.is_none()
                    && etag_does_not_match.is_none()
                    && uploaded_before.is_none()
                    && uploaded_after.is_none() =>
            {
                headers.0.conditions()
            }
            None if etag_matches.is_some()
                || etag_does_not_match.is_some()
                || uploaded_before.is_some()
                || uploaded_after.is_some() =>
            {
                Ok(Conditions::of_members(&Members {
                    etag_matches: etag_matches.as_deref(),
                    etag_does_not_match: etag_does_not_match.as_deref(),
                    uploaded_before,
                    uploaded_after,
                }))
            }
            _ => Err(Problem::OnlyIf),
        }
    }
}

fn only_if_member<'de, D: Deserializer<'de>>(d: D) -> Result<Given<Conditions>, D::Error> {
    Ok(Some(match only_if_wire_member(d)? {
        Some(Ok(wire)) => wire.0.conditions(),
        Some(Err(problem)) => Err(problem),
        None => Err(Problem::OnlyIf),
    }))
}

/// `get`: a key, and what of it to read, on what condition.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetWireArgs {
    #[serde(default, deserialize_with = "storage_resource")]
    resource: Given<String>,
    #[serde(default, deserialize_with = "storage_own")]
    own: Given<Own>,
    #[serde(rename = "as", default, deserialize_with = "actor_member")]
    actor: Given<authz::Actor>,
    #[serde(rename = "key", default, deserialize_with = "key_member")]
    file: Given<String>,
    #[serde(default, deserialize_with = "range_member")]
    range: Given<RangeAsk>,
    #[serde(default, deserialize_with = "only_if_member")]
    only_if: Given<Conditions>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PutWireArgs {
    #[serde(default, deserialize_with = "storage_resource")]
    resource: Given<String>,
    #[serde(default, deserialize_with = "storage_own")]
    own: Given<Own>,
    #[serde(rename = "as", default, deserialize_with = "actor_member")]
    actor: Given<authz::Actor>,
    #[serde(default, deserialize_with = "key_member")]
    key: Given<String>,
    #[serde(default, deserialize_with = "body_member")]
    body: Given<PutBody>,
    #[serde(default, deserialize_with = "content_type_checked")]
    content_type: Given<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListWireArgs {
    #[serde(default, deserialize_with = "storage_resource")]
    resource: Given<String>,
    #[serde(default, deserialize_with = "storage_own")]
    own: Given<Own>,
    #[serde(rename = "as", default, deserialize_with = "actor_member")]
    actor: Given<authz::Actor>,
    #[serde(default, deserialize_with = "prefix_member")]
    prefix: Given<String>,
    #[serde(default, deserialize_with = "delimiter_member")]
    delimiter: Given<Delimiter>,
    #[serde(default, deserialize_with = "page_member")]
    limit: Given<usize>,
    #[serde(default, deserialize_with = "cursor_member")]
    cursor: Given<String>,
}

/// Which of the five Storage operations is asked, for what its arguments
/// are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// head.
    Key,
    /// delete uses the same wire shape as head.
    Delete,
    /// get: a key, a range, a condition.
    Get,
    Put,
    List,
}

/// What a Storage operation asks, its arguments read.
pub enum Asked {
    Head(String),
    Delete(String),
    /// get.
    Get {
        file: String,
        reading: Reading,
    },
    Put {
        key: String,
        body: PutBody,
        content_type: Option<String>,
    },
    List {
        prefix: String,
        delimiter: Delimiter,
        limit: usize,
        after: Option<Position>,
    },
}

/// The Storage arguments read.
pub struct StorageArgs {
    pub(super) target: FileTarget,
    pub actor: authz::Actor,
    pub asked: Asked,
}

pub(super) enum FileTarget {
    Private,
    Shared(String),
}

impl FileTarget {
    fn read(
        resource: Given<String>,
        own: Given<Own>,
        actor: Given<authz::Actor>,
    ) -> Result<(Self, authz::Actor), Malformed> {
        let target = match (got(resource)?, got(own)?) {
            (None, Some(Own)) => Self::Private,
            (Some(name), None) => Self::Shared(name),
            (Some(_), Some(_)) => return Err(Malformed(Problem::StorageOwn)),
            (None, None) => return Err(Malformed(Problem::StorageResource)),
        };
        let actor = got(actor)?.unwrap_or(authz::Actor::User);
        if matches!(target, Self::Private) && actor != authz::Actor::Application {
            return Err(Malformed(Problem::StorageOwn));
        }
        Ok((target, actor))
    }

    pub(super) fn resolved(&self) -> Resolved<'_> {
        match self {
            Self::Private => Resolved::Own,
            Self::Shared(name) => Resolved::Resource(name),
        }
    }
}

#[cfg(test)]
pub fn read_storage(shape: Shape, args: Args, cursors: &Sealer) -> Result<StorageArgs, Malformed> {
    read_storage_for(shape, args, cursors, None)
}

/// Reads the arguments of a Storage operation of `shape`, strictly. `args`
/// is moved in, and a put's text is moved on from it, never copied.
pub(super) fn read_storage_for(
    shape: Shape,
    args: Args,
    cursors: &Sealer,
    facts: Option<&super::request::Facts>,
) -> Result<StorageArgs, Malformed> {
    match shape {
        Shape::Key | Shape::Delete => {
            let wire: KeyWireArgs = read(args.0, Problem::StorageShape)?;
            let (target, actor) = FileTarget::read(wire.resource, wire.own, wire.actor)?;
            let key = got(wire.key)?;
            let operation = if shape == Shape::Delete {
                Asked::Delete
            } else {
                Asked::Head
            };
            Ok(StorageArgs {
                target,
                actor,
                asked: operation(key.ok_or(Malformed(Problem::FileKey))?),
            })
        }
        Shape::Get => {
            let wire: GetWireArgs = read(args.0, Problem::StorageShape)?;
            let (target, actor) = FileTarget::read(wire.resource, wire.own, wire.actor)?;
            let file = got(wire.file)?;
            let range = got(wire.range)?;
            let conditions = got(wire.only_if)?;
            Ok(StorageArgs {
                target,
                actor,
                asked: Asked::Get {
                    file: file.ok_or(Malformed(Problem::FileKey))?,
                    reading: Reading {
                        range,
                        conditions: conditions.unwrap_or_default(),
                    },
                },
            })
        }
        Shape::Put => {
            let wire: PutWireArgs = read(args.0, Problem::StorageShape)?;
            let (target, actor) = FileTarget::read(wire.resource, wire.own, wire.actor)?;
            let key = got(wire.key)?;
            let body = got(wire.body)?;
            let content_type = got(wire.content_type)?;
            let key = key.ok_or(Malformed(Problem::FileKey))?;
            let body = body.ok_or(Malformed(Problem::BodyMissing))?;
            Ok(StorageArgs {
                target,
                actor,
                asked: Asked::Put {
                    key,
                    body,
                    content_type,
                },
            })
        }
        Shape::List => {
            let wire: ListWireArgs = read(args.0, Problem::StorageShape)?;
            let (target, actor) = FileTarget::read(wire.resource, wire.own, wire.actor)?;
            let prefix = got(wire.prefix)?;
            let delimiter = got(wire.delimiter)?;
            let limit = got(wire.limit)?;
            let cursor = got(wire.cursor)?;
            let prefix = prefix.unwrap_or_default();
            let delimiter = delimiter.unwrap_or(Delimiter::Unset);
            let after = match cursor {
                None => None,
                Some(cursor) => {
                    use crate::storage::cursor::Binding;
                    let private;
                    let binding = match &target {
                        FileTarget::Shared(name) => Binding::Shared(name),
                        FileTarget::Private => {
                            private = facts.ok_or(Malformed(Problem::CursorBad))?.private_files();
                            Binding::Private(&private)
                        }
                    };
                    Some(
                        cursors
                            .open(binding, &prefix, delimiter, &cursor)
                            .ok_or(Malformed(Problem::CursorBad))?,
                    )
                }
            };
            Ok(StorageArgs {
                target,
                actor,
                asked: Asked::List {
                    prefix,
                    delimiter,
                    limit: limit.unwrap_or(DEFAULT_PAGE),
                    after,
                },
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::*;

    /// The problem the arguments are refused with.
    fn problem<T>(result: Result<T, Malformed>) -> Option<Problem> {
        result.err().map(|Malformed(problem)| problem)
    }

    fn call(args: &Value) -> Option<Problem> {
        problem(Call::read(&Args::of(args.clone())))
    }

    fn history(args: &Value) -> Option<Problem> {
        problem(read_history(&Args::of(args.clone())))
    }

    fn begin(args: &Value) -> Option<Problem> {
        problem(Begin::read(&Args::of(args.clone())))
    }

    #[test]
    fn every_problem_is_listed_once_and_says_its_own_sentence() {
        // Exhaustive: a problem added without being listed does not compile.
        for problem in Problem::ALL {
            let _: () = match problem {
                Problem::Actor
                | Problem::Own
                | Problem::Resource
                | Problem::Target
                | Problem::TxType
                | Problem::TxWithTarget
                | Problem::Values
                | Problem::Sql
                | Problem::SqlNul
                | Problem::Params
                | Problem::Param
                | Problem::CallShape
                | Problem::BeginShape
                | Problem::Access
                | Problem::Isolation
                | Problem::HistoryShape
                | Problem::HistoryOwn
                | Problem::Table
                | Problem::Schema
                | Problem::Names
                | Problem::Key
                | Problem::HistoryLimit
                | Problem::Before
                | Problem::EndShape
                | Problem::StorageShape
                | Problem::StorageResource
                | Problem::StorageOwn
                | Problem::FileKey
                | Problem::BodyMissing
                | Problem::BodyKinds
                | Problem::BodyLocked
                | Problem::BodyRead
                | Problem::ContentType
                | Problem::Prefix
                | Problem::Delimiter
                | Problem::StorageLimit
                | Problem::CursorType
                | Problem::CursorBad
                | Problem::Range
                | Problem::OnlyIf => (),
            };
        }
        let mut sentences: Vec<&str> = Problem::ALL.iter().map(|p| p.words()).collect();
        sentences.sort_unstable();
        sentences.dedup();
        // `TxType` and `EndShape`, `HistoryLimit` and `StorageLimit` say one sentence.
        assert_eq!(sentences.len(), Problem::ALL.len() - 2);
    }

    #[test]
    fn a_sequence_is_never_the_arguments_object() {
        // A derived reader would take these in the order of its members.
        assert_eq!(
            history(&json!([true, "user", "t"])),
            Some(Problem::HistoryShape)
        );
        assert_eq!(
            problem(read_end(&Args::of(json!(["t1"])))),
            Some(Problem::EndShape)
        );
        assert_eq!(
            storage(Shape::List, json!(["res"])),
            Some(Problem::StorageShape)
        );
        assert_eq!(
            storage(
                Shape::Put,
                json!({"resource": "r", "key": "k", "body": [7]})
            ),
            Some(Problem::BodyKinds)
        );
        assert_eq!(call(&json!(["x"])), Some(Problem::CallShape));
        assert_eq!(begin(&json!([true])), Some(Problem::BeginShape));
        assert_eq!(
            history(&json!({"own": true, "table": "t", "key": [1]})),
            Some(Problem::Key)
        );
    }

    #[test]
    fn the_arguments_of_a_statement_are_read_strictly() {
        assert_eq!(call(&json!(1)), Some(Problem::CallShape));
        assert_eq!(
            call(&json!({"own": true, "sql": "a", "x": 1})),
            Some(Problem::CallShape)
        );
        assert_eq!(call(&json!({"own": 1})), Some(Problem::Own));
        assert_eq!(call(&json!({"own": false, "sql": "a"})), Some(Problem::Own));
        assert_eq!(call(&json!({"resource": 1})), Some(Problem::Resource));
        assert_eq!(
            call(&json!({"own": true, "sql": "a", "as": 1})),
            Some(Problem::Actor)
        );
        assert_eq!(call(&json!({"sql": "a"})), Some(Problem::Target));
        assert_eq!(
            call(&json!({"own": true, "resource": "r", "sql": "a"})),
            Some(Problem::Target)
        );
        assert_eq!(
            call(&json!({"tx": "t", "own": true, "sql": "a"})),
            Some(Problem::TxWithTarget)
        );
        assert_eq!(call(&json!({"tx": 1})), Some(Problem::TxType));
        assert_eq!(
            call(&json!({"tx": null, "sql": "a"})),
            Some(Problem::TxType)
        );
        assert_eq!(
            call(&json!({"own": true, "values": 1})),
            Some(Problem::Values)
        );
        assert_eq!(call(&json!({"own": true})), Some(Problem::Sql));
        assert_eq!(call(&json!({"own": true, "sql": null})), Some(Problem::Sql));
        assert_eq!(
            call(&json!({"own": true, "sql": "a\u{0}"})),
            Some(Problem::SqlNul)
        );
        assert_eq!(
            call(&json!({"own": true, "sql": "a", "params": [[]]})),
            Some(Problem::Param)
        );
        assert_eq!(
            call(&json!({"own": true, "sql": "a", "params": 1})),
            Some(Problem::Params)
        );
        // Read: each way a target, an actor, params and values are given.
        let args = json!({
            "resource": "r", "as": "application", "sql": "select $1, $2, $3, $4",
            "params": [null, "x", 1.5, true], "values": "text"
        });
        let args = Args::of(args);
        let read = Call::read(&args).expect("read");
        assert!(matches!(read.target, Target::Resource("r")));
        assert!(matches!(read.actor, authz::Actor::Application));
        assert_eq!(read.sql, "select $1, $2, $3, $4");
        assert_eq!(read.values, Values::Text);
        assert_eq!(read.params.len(), 4);
        let given = Args::of(json!({"own": true, "sql": "a", "params": null}));
        let none = Call::read(&given).expect("read");
        assert!(none.params.is_empty());
        assert!(matches!(none.target, Target::Own));
        let given = Args::of(json!({"tx": "t1", "sql": "a"}));
        let in_tx = Call::read(&given).expect("read");
        assert!(matches!(in_tx.target, Target::Tx("t1")));
    }

    #[test]
    fn the_arguments_of_a_begin_are_read_strictly() {
        assert_eq!(begin(&json!(1)), Some(Problem::BeginShape));
        assert_eq!(
            begin(&json!({"own": true, "access": "read", "sql": "x"})),
            Some(Problem::BeginShape)
        );
        assert_eq!(
            begin(&json!({"own": true, "access": "x"})),
            Some(Problem::Access)
        );
        assert_eq!(begin(&json!({"own": true})), Some(Problem::Access));
        assert_eq!(
            begin(&json!({"own": true, "access": "read", "isolation": "x"})),
            Some(Problem::Isolation)
        );
        assert_eq!(
            begin(&json!({"own": true, "access": "read", "isolation": 1})),
            Some(Problem::Isolation)
        );
        assert_eq!(begin(&json!({"access": "read"})), Some(Problem::Target));
        let given =
            Args::of(json!({"resource": "r", "access": "write", "isolation": "serializable"}));
        let read = Begin::read(&given).expect("read");
        assert_eq!(read.access, authz::AccessLevel::Write);
        assert!(read.isolation.is_some());
    }

    #[test]
    fn the_id_a_transaction_ends_with_is_a_string_and_nothing_else_is_given() {
        assert_eq!(read_end(&Args::of(json!({"tx": "t"}))).ok(), Some("t"));
        assert_eq!(
            problem(read_end(&Args::of(json!({"tx": 1})))),
            Some(Problem::TxType)
        );
        assert_eq!(
            problem(read_end(&Args::of(json!({})))),
            Some(Problem::TxType)
        );
        assert_eq!(
            problem(read_end(&Args::of(json!({"tx": "t", "x": 1})))),
            Some(Problem::EndShape)
        );
        assert_eq!(
            problem(read_end(&Args::of(json!(1)))),
            Some(Problem::EndShape)
        );
    }

    #[test]
    fn the_arguments_of_a_history_are_read_strictly() {
        assert_eq!(history(&json!(1)), Some(Problem::HistoryShape));
        assert_eq!(history(&json!({})), Some(Problem::HistoryOwn));
        assert_eq!(history(&json!({"own": false})), Some(Problem::HistoryOwn));
        assert_eq!(history(&json!({"own": true})), Some(Problem::Table));
        assert_eq!(
            history(&json!({"own": true, "table": "t", "resource": "r"})),
            Some(Problem::HistoryShape)
        );
        assert_eq!(
            history(&json!({"own": true, "table": "t", "schema": 1})),
            Some(Problem::Schema)
        );
        let long = "a".repeat(64);
        assert_eq!(
            history(&json!({"own": true, "table": long})),
            Some(Problem::Names)
        );
        assert_eq!(
            history(&json!({"own": true, "table": "t", "key": 1})),
            Some(Problem::Key)
        );
        assert_eq!(
            history(&json!({"own": true, "table": "t", "key": {"a": []}})),
            Some(Problem::Key)
        );
        for limit in [json!(0), json!("1"), json!(1001), json!(1.5), json!(null)] {
            assert_eq!(
                history(&json!({"own": true, "table": "t", "limit": limit})),
                Some(Problem::HistoryLimit),
                "{limit}"
            );
        }
        assert_eq!(
            history(&json!({"own": true, "table": "t", "before": "x"})),
            Some(Problem::Before)
        );
        assert_eq!(
            history(&json!({"own": true, "table": "t", "values": 1})),
            Some(Problem::Values)
        );
        let HistoryAsked { actor, read } = read_history(&Args::of(json!({
            "own": true, "as": "application", "table": "t", "key": {"id": 1, "n": null},
            "limit": 5, "before": "99999999999999999999", "values": "text"
        })))
        .expect("read");
        assert!(matches!(actor, authz::Actor::Application));
        assert_eq!(read.schema, "public");
        assert_eq!(read.limit, 5);
        assert_eq!(read.before, i64::MAX);
        assert_eq!(read.values, Values::Text);
        assert_eq!(read.key.map(|key| key.len()), Some(2));
    }

    fn storage(shape: Shape, args: Value) -> Option<Problem> {
        problem(read_storage(shape, Args::of(args), &Sealer::new(&[0; 32])))
    }

    #[test]
    fn a_get_takes_a_range_and_a_condition_strictly() {
        let get = |more: Value| {
            let mut args = json!({ "resource": "r", "key": "k" });
            if let (Some(args), Some(more)) = (args.as_object_mut(), more.as_object()) {
                args.extend(more.clone());
            }
            storage(Shape::Get, args)
        };
        for good in [
            json!({}),
            json!({ "range": { "offset": 1, "length": 2 } }),
            json!({ "range": { "offset": 1 } }),
            json!({ "range": { "length": 2 } }),
            json!({ "range": { "suffix": 0 } }),
            json!({ "range": { "header": "bytes=0-1" } }),
            json!({ "range": { "header": "" } }),
            json!({ "range": { "offset": 9_007_199_254_740_991_u64 } }),
            json!({ "only_if": { "etag_matches": "e" } }),
            json!({ "only_if": { "uploaded_before": "2026-12-04T10:15:30Z", "uploaded_after": "2026-12-01T00:00:00Z" } }),
            json!({ "only_if": { "headers": { "if_range": "\"e\"" } } }),
            json!({ "range": { "header": "bytes=0-1" }, "only_if": { "headers": { "if_none_match": "*" } } }),
        ] {
            assert_eq!(get(good.clone()), None, "{good}");
        }
        let long = "a".repeat(4097);
        for (bad, problem) in [
            (json!({ "range": {} }), Problem::Range),
            (json!({ "range": null }), Problem::Range),
            (json!({ "range": "bytes=0-1" }), Problem::Range),
            (json!({ "range": [1, 2] }), Problem::Range),
            (json!({ "range": { "offset": -1 } }), Problem::Range),
            (json!({ "range": { "offset": 1.5 } }), Problem::Range),
            (json!({ "range": { "offset": "1" } }), Problem::Range),
            (
                json!({ "range": { "offset": 9_007_199_254_740_992_u64 } }),
                Problem::Range,
            ),
            (
                json!({ "range": { "suffix": 1, "offset": 1 } }),
                Problem::Range,
            ),
            (
                json!({ "range": { "suffix": 1, "header": "x" } }),
                Problem::Range,
            ),
            (
                json!({ "range": { "offset": 1, "whence": 1 } }),
                Problem::Range,
            ),
            (json!({ "range": { "header": &long } }), Problem::Range),
            (json!({ "range": { "header": 5 } }), Problem::Range),
            (json!({ "only_if": {} }), Problem::OnlyIf),
            (json!({ "only_if": null }), Problem::OnlyIf),
            (json!({ "only_if": { "etag_matches": 1 } }), Problem::OnlyIf),
            (
                json!({ "only_if": { "etag_matches": null } }),
                Problem::OnlyIf,
            ),
            (
                json!({ "only_if": { "uploaded_before": "yesterday" } }),
                Problem::OnlyIf,
            ),
            (json!({ "only_if": { "headers": {} } }), Problem::OnlyIf),
            (
                json!({ "only_if": { "headers": { "if_match": long } } }),
                Problem::OnlyIf,
            ),
            (
                json!({ "only_if": { "headers": { "if_match": "x" }, "etag_matches": "e" } }),
                Problem::OnlyIf,
            ),
            (
                json!({ "only_if": { "headers": { "range": "x" } } }),
                Problem::OnlyIf,
            ),
            (json!({ "only_if": { "ifMatch": "x" } }), Problem::OnlyIf),
        ] {
            assert_eq!(get(bad.clone()), Some(problem), "{bad}");
        }
        // Only a get takes them.
        for shape in [Shape::Key, Shape::List] {
            assert_eq!(
                storage(
                    shape,
                    json!({ "resource": "r", "key": "k", "range": { "offset": 1 } })
                ),
                Some(Problem::StorageShape)
            );
        }
    }

    #[test]
    fn the_arguments_of_a_storage_operation_are_read_strictly() {
        let r = json!("r");
        assert_eq!(storage(Shape::Key, json!(1)), Some(Problem::StorageShape));
        assert_eq!(
            storage(Shape::Key, json!({})),
            Some(Problem::StorageResource)
        );
        assert_eq!(
            storage(Shape::Key, json!({"resource": r, "own": true})),
            Some(Problem::StorageOwn)
        );
        assert_eq!(
            storage(Shape::Key, json!({"resource": r})),
            Some(Problem::FileKey)
        );
        assert_eq!(
            storage(Shape::Key, json!({"resource": r, "key": "k", "body": null})),
            Some(Problem::StorageShape)
        );
        assert_eq!(
            storage(Shape::Put, json!({"resource": r, "key": "k"})),
            Some(Problem::BodyMissing)
        );
        assert_eq!(
            storage(Shape::Put, json!({"resource": r, "key": "k", "body": 1})),
            Some(Problem::BodyKinds)
        );
        assert_eq!(
            storage(
                Shape::Put,
                json!({"resource": r, "key": "k", "body": {"$locked": true}})
            ),
            Some(Problem::BodyLocked)
        );
        assert_eq!(
            storage(
                Shape::Put,
                json!({"resource": r, "key": "k", "body": {"$closed": true}})
            ),
            Some(Problem::BodyRead)
        );
        assert_eq!(
            storage(
                Shape::Put,
                json!({"resource": r, "key": "k", "body": {"$locked": true, "x": 1}})
            ),
            Some(Problem::BodyKinds)
        );
        assert_eq!(
            storage(
                Shape::Put,
                json!({"resource": r, "key": "k", "body": null, "content_type": 1})
            ),
            Some(Problem::ContentType)
        );
        assert_eq!(
            storage(Shape::List, json!({"resource": r, "prefix": 1})),
            Some(Problem::Prefix)
        );
        assert_eq!(
            storage(Shape::List, json!({"resource": r, "delimiter": "x"})),
            Some(Problem::Delimiter)
        );
        assert_eq!(
            storage(Shape::List, json!({"resource": r, "limit": 0})),
            Some(Problem::StorageLimit)
        );
        assert_eq!(
            storage(Shape::List, json!({"resource": r, "cursor": 1})),
            Some(Problem::CursorType)
        );
        assert_eq!(
            storage(Shape::List, json!({"resource": r, "cursor": "nope"})),
            Some(Problem::CursorBad)
        );
        let put = read_storage(
            Shape::Put,
            Args::of(json!({"resource": "r", "key": "k", "body": {"$pumped": 4, "$length": 9}})),
            &Sealer::new(&[0; 32]),
        )
        .expect("read");
        assert!(matches!(
            put.asked,
            Asked::Put {
                body: PutBody::Pumped {
                    id: 4,
                    length: Some(9)
                },
                ..
            }
        ));
    }
}
