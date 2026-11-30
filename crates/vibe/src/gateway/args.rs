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
//! error as the index of its [`Problem`]; what serde says on its own (it
//! names fields, it quotes values) is never passed on.
//!
//! An absent member and a `null` one are different things here, as they
//! always were: `null` is a value of the wrong kind unless the contract
//! says it is taken (a `params` of `null` is none; a `body` of `null` is an
//! empty file).
//!
//! Exception of rule 15, counted in `blackbox/tests/structure_json.rs`: a
//! history's `key` goes to `own_db::HistoryRead`, whose `key` is a
//! `serde_json::Map`; it is made here, from a typed key, at one place
//! ([`key_map`]).

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{Deserializer, IgnoredAny};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

use crate::executor::{Isolation, Param, Values};
use crate::own_db::HistoryRead;
use crate::platform_db::IDENTIFIER_BYTES;
use crate::storage::cursor::Sealer;
use crate::storage::{DEFAULT_PAGE, PAGE, Position, is_content_type};

/// What Application code passed an operation, as the engine's boundary hands
/// it over (`crate::boundary` keeps a `serde_json::Value`): the one type the
/// readers below take, so that no other part of the gateway holds a `Value`
/// of arguments.
#[derive(Debug)]
pub struct Args(Value);

impl Args {
    /// The arguments as the boundary gave them.
    #[must_use]
    pub fn of(value: Value) -> Self {
        Self(value)
    }
}

// ------------------------------------------------------------------- problems

/// Why the arguments of an operation cannot be read: one fixed sentence for
/// each, never naming what was sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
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
}

impl Problem {
    /// Every problem, in the order of the variants: the index is what
    /// travels through serde's error.
    pub const ALL: &'static [Self] = &[
        Self::Actor,
        Self::Own,
        Self::Resource,
        Self::Target,
        Self::TxType,
        Self::TxWithTarget,
        Self::Values,
        Self::Sql,
        Self::SqlNul,
        Self::Params,
        Self::Param,
        Self::CallShape,
        Self::BeginShape,
        Self::Access,
        Self::Isolation,
        Self::HistoryShape,
        Self::HistoryOwn,
        Self::Table,
        Self::Schema,
        Self::Names,
        Self::Key,
        Self::HistoryLimit,
        Self::Before,
        Self::EndShape,
        Self::StorageShape,
        Self::StorageResource,
        Self::StorageOwn,
        Self::FileKey,
        Self::BodyMissing,
        Self::BodyKinds,
        Self::BodyLocked,
        Self::BodyRead,
        Self::ContentType,
        Self::Prefix,
        Self::Delimiter,
        Self::StorageLimit,
        Self::CursorType,
        Self::CursorBad,
    ];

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
                "the arguments must be an object: { resource, as, key, body, content_type } or, for storage.list, { resource, as, prefix, delimiter, limit, cursor }, with no other member"
            }
            Self::StorageResource => {
                "`resource` must be the name of a Storage Resource, as a string"
            }
            Self::StorageOwn => {
                "`own` is not taken here: Storage is a Resource, named by `resource`"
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
            Self::CursorType => "`cursor` must be a cursor a list answered, as a string",
            Self::CursorBad => {
                "`cursor` must be a cursor a list of this Resource with this prefix and delimiter answered"
            }
        }
    }
}

/// What a problem travels as through serde's error.
struct Carried(Problem);

const MARK: &str = "\u{1}problem:";

impl fmt::Display for Carried {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let index = Problem::ALL.iter().position(|p| *p == self.0).unwrap_or(0);
        write!(f, "{MARK}{index}")
    }
}

/// The problem a serde error carries, if it is one of ours.
fn carried(error: &impl fmt::Display) -> Option<Problem> {
    let text = error.to_string();
    let index = text.strip_prefix(MARK)?.parse::<usize>().ok()?;
    Problem::ALL.get(index).copied()
}

fn fail<E: serde::de::Error>(problem: Problem) -> E {
    E::custom(Carried(problem))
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

/// `T` from `args`, its problem the one a member says, or `shape` when the
/// arguments are wrong as a whole.
fn read<'de, T, D>(args: D, shape: Problem) -> Result<T, Malformed>
where
    T: Deserialize<'de>,
    D: Deserializer<'de, Error = serde_json::Error>,
{
    T::deserialize(args).map_err(|error| Malformed(carried(&error).unwrap_or(shape)))
}

// ------------------------------------------------------------ member readers

/// A member that, when given, must be a `$t`; anything else, `null` too, is
/// `$problem`.
macro_rules! member {
    ($name:ident, $t:ty, $problem:expr) => {
        fn $name<'de, D: Deserializer<'de>>(d: D) -> Result<Option<$t>, D::Error> {
            <$t>::deserialize(d).map(Some).map_err(|_| fail($problem))
        }
    };
}

/// The same, borrowed from the arguments it is read from.
macro_rules! member_ref {
    ($name:ident, $problem:expr) => {
        fn $name<'de, D: Deserializer<'de>>(d: D) -> Result<Option<&'de str>, D::Error> {
            <&'de str>::deserialize(d)
                .map(Some)
                .map_err(|_| fail($problem))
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

impl<'de> Deserialize<'de> for Own {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        match bool::deserialize(d) {
            Ok(true) => Ok(Self),
            _ => Err(fail(Problem::Own)),
        }
    }
}

fn own_member<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Own>, D::Error> {
    Own::deserialize(d).map(Some)
}

/// `own` of a history, whose sentence is its own.
fn history_own<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Own>, D::Error> {
    match bool::deserialize(d) {
        Ok(true) => Ok(Some(Own)),
        _ => Err(fail(Problem::HistoryOwn)),
    }
}

/// `own` of Storage: never taken.
fn storage_own<'de, D: Deserializer<'de>>(d: D) -> Result<Option<IgnoredAny>, D::Error> {
    IgnoredAny::deserialize(d)?;
    Err(fail(Problem::StorageOwn))
}

/// Who a statement runs as: the words of [`crate::gateway::vocabulary::OperationActor`].
fn actor_member<'de, D: Deserializer<'de>>(d: D) -> Result<Option<authz::Actor>, D::Error> {
    use super::vocabulary::OperationActor;
    match OperationActor::deserialize(d) {
        Ok(OperationActor::User) => Ok(Some(authz::Actor::User)),
        Ok(OperationActor::Application) => Ok(Some(authz::Actor::Application)),
        Err(_) => Err(fail(Problem::Actor)),
    }
}

/// How the values of a result come: `"text"`.
#[derive(Deserialize)]
enum ValuesWord {
    #[serde(rename = "text")]
    Text,
}

fn values_member<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Values>, D::Error> {
    match ValuesWord::deserialize(d) {
        Ok(ValuesWord::Text) => Ok(Some(Values::Text)),
        Err(_) => Err(fail(Problem::Values)),
    }
}

/// A parameter as the raw interface takes it.
#[derive(Deserialize)]
#[serde(untagged)]
enum ParamWire {
    Null(()),
    Bool(bool),
    Number(Number),
    Text(String),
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

/// A parameter or a problem with it.
struct OneParam(Param);

impl<'de> Deserialize<'de> for OneParam {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        ParamWire::deserialize(d)
            .map(|wire| Self(param_of(wire)))
            .map_err(|_| fail(Problem::Param))
    }
}

/// `params`: an array of parameters, or `null`, which is none.
fn params_member<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Vec<Param>>, D::Error> {
    match Option::<Vec<OneParam>>::deserialize(d) {
        Ok(params) => Ok(Some(
            params
                .unwrap_or_default()
                .into_iter()
                .map(|p| p.0)
                .collect(),
        )),
        Err(error) if carried(&error).is_some() => Err(error),
        Err(_) => Err(fail(Problem::Params)),
    }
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

/// The target of arguments that name `own` or `resource`.
fn target_of<'a>(own: Option<Own>, resource: Option<&'a str>) -> Result<Target<'a>, Malformed> {
    match (own, resource) {
        (Some(Own), None) => Ok(Target::Own),
        (None, Some(name)) => Ok(Target::Resource(name)),
        (Some(Own), Some(_)) | (None, None) => Err(Malformed(Problem::Target)),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CallWire<'a> {
    #[serde(default, deserialize_with = "tx_member", borrow)]
    tx: Option<&'a str>,
    #[serde(default, deserialize_with = "own_member")]
    own: Option<Own>,
    #[serde(default, deserialize_with = "text", borrow)]
    resource: Option<&'a str>,
    #[serde(rename = "as", default, deserialize_with = "actor_member")]
    actor: Option<authz::Actor>,
    #[serde(default, deserialize_with = "values_member")]
    values: Option<Values>,
    #[serde(default, deserialize_with = "sql_member", borrow)]
    sql: Option<&'a str>,
    #[serde(default, deserialize_with = "params_member")]
    params: Option<Vec<Param>>,
}

/// The arguments of `query`, `execute` and `sql` (blackbox/CONTRACT.md,
/// "Operations on a shared database" and "Operations on the own database"):
/// exactly one of `own: true` and `resource`; `as` absent, `"user"` or
/// `"application"`; or instead of all three `tx`, a transaction's id
/// ("Transactions"); `values` absent or `"text"` ("The SDK: Values").
#[derive(Debug)]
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
        let (target, actor) = match wire.tx {
            Some(id) => {
                if wire.own.is_some() || wire.resource.is_some() || wire.actor.is_some() {
                    return Err(Malformed(Problem::TxWithTarget));
                }
                // The transaction's own actor is used, not this.
                (Target::Tx(id), authz::Actor::User)
            }
            None => (
                target_of(wire.own, wire.resource)?,
                wire.actor.unwrap_or(authz::Actor::User),
            ),
        };
        let sql = wire.sql.ok_or(Malformed(Problem::Sql))?;
        if sql.contains('\0') {
            return Err(Malformed(Problem::SqlNul));
        }
        Ok(Self {
            target,
            actor,
            sql,
            params: wire.params.unwrap_or_default(),
            values: wire.values.unwrap_or_default(),
        })
    }
}

#[derive(Deserialize)]
enum AccessWord {
    #[serde(rename = "read")]
    Read,
    #[serde(rename = "write")]
    Write,
}

fn access_member<'de, D: Deserializer<'de>>(d: D) -> Result<Option<authz::AccessLevel>, D::Error> {
    match AccessWord::deserialize(d) {
        Ok(AccessWord::Read) => Ok(Some(authz::AccessLevel::Read)),
        Ok(AccessWord::Write) => Ok(Some(authz::AccessLevel::Write)),
        Err(_) => Err(fail(Problem::Access)),
    }
}

fn isolation_member<'de, D: Deserializer<'de>>(d: D) -> Result<Option<Isolation>, D::Error> {
    let name = String::deserialize(d).map_err(|_| fail::<D::Error>(Problem::Isolation))?;
    Isolation::of(&name)
        .map(Some)
        .ok_or_else(|| fail(Problem::Isolation))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BeginWire<'a> {
    #[serde(default, deserialize_with = "own_member")]
    own: Option<Own>,
    #[serde(default, deserialize_with = "text", borrow)]
    resource: Option<&'a str>,
    #[serde(rename = "as", default, deserialize_with = "actor_member")]
    actor: Option<authz::Actor>,
    #[serde(default, deserialize_with = "access_member")]
    access: Option<authz::AccessLevel>,
    #[serde(default, deserialize_with = "isolation_member")]
    isolation: Option<Isolation>,
}

/// The arguments of `tx.begin` (blackbox/CONTRACT.md, "Transactions: Through
/// the raw interface"): a target and actor as for `query`, `access`
/// (`"read"` or `"write"`) and, optionally, `isolation`.
#[derive(Debug)]
pub struct Begin<'a> {
    pub target: Target<'a>,
    pub actor: authz::Actor,
    pub access: authz::AccessLevel,
    pub isolation: Option<Isolation>,
}

impl<'a> Begin<'a> {
    /// The arguments, read.
    pub fn read(args: &'a Args) -> Result<Self, Malformed> {
        let wire: BeginWire<'a> = read(&args.0, Problem::BeginShape)?;
        Ok(Self {
            target: target_of(wire.own, wire.resource)?,
            actor: wire.actor.unwrap_or(authz::Actor::User),
            access: wire.access.ok_or(Malformed(Problem::Access))?,
            isolation: wire.isolation,
        })
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EndWire<'a> {
    #[serde(default, deserialize_with = "tx_member", borrow)]
    tx: Option<&'a str>,
}

/// The id of the transaction `tx.commit` and `tx.rollback` name.
pub fn read_end(args: &Args) -> Result<&str, Malformed> {
    let wire: EndWire<'_> = read(&args.0, Problem::EndShape)?;
    wire.tx.ok_or(Malformed(Problem::TxType))
}

// -------------------------------------------------------------------- history

/// One value of a history's `key`: null, a string, a number or a boolean.
#[derive(Deserialize, Serialize)]
#[serde(untagged)]
enum KeyValue {
    Null(()),
    Bool(bool),
    Number(Number),
    Text(String),
}

/// A history's `key`: an object of such values.
struct KeyWire(BTreeMap<String, KeyValue>);

impl<'de> Deserialize<'de> for KeyWire {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        BTreeMap::<String, KeyValue>::deserialize(d)
            .map(Self)
            .map_err(|_| fail(Problem::Key))
    }
}

fn key_columns<'de, D: Deserializer<'de>>(d: D) -> Result<Option<KeyWire>, D::Error> {
    KeyWire::deserialize(d).map(Some)
}

/// The most changes one `history` answers; and how many when `limit` is
/// not given (blackbox/CONTRACT.md, "Reading: the operation `history`").
const HISTORY_LIMIT: i64 = 1000;
const HISTORY_DEFAULT_LIMIT: i64 = 100;

/// The longest name of a schema or table `history` takes, in bytes.
const HISTORY_NAME_BYTES: usize = IDENTIFIER_BYTES;

fn history_limit<'de, D: Deserializer<'de>>(d: D) -> Result<Option<i64>, D::Error> {
    match i64::deserialize(d) {
        Ok(limit) if (1..=HISTORY_LIMIT).contains(&limit) => Ok(Some(limit)),
        _ => Err(fail(Problem::HistoryLimit)),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct HistoryWire {
    #[serde(default, deserialize_with = "history_own")]
    own: Option<Own>,
    #[serde(rename = "as", default, deserialize_with = "actor_member")]
    actor: Option<authz::Actor>,
    #[serde(default, deserialize_with = "table_member")]
    table: Option<String>,
    #[serde(default, deserialize_with = "schema_member")]
    schema: Option<String>,
    #[serde(default, deserialize_with = "key_columns")]
    key: Option<KeyWire>,
    #[serde(default, deserialize_with = "history_limit")]
    limit: Option<i64>,
    #[serde(default, deserialize_with = "before_member")]
    before: Option<String>,
    #[serde(default, deserialize_with = "values_member")]
    values: Option<Values>,
}

/// The `key` of a [`HistoryRead`], as `own_db` takes it: the one place a
/// typed key becomes a map of values.
fn key_map(key: BTreeMap<String, KeyValue>) -> Map<String, Value> {
    key.into_iter()
        .map(|(column, value)| {
            let value = match value {
                KeyValue::Null(()) => Value::Null,
                KeyValue::Bool(flag) => Value::Bool(flag),
                KeyValue::Number(number) => Value::Number(number),
                KeyValue::Text(text) => Value::String(text),
            };
            (column, value)
        })
        .collect()
}

/// The arguments of `history`, read strictly: `own` exactly `true`; `as`
/// as for `query`; `table` a string; `schema` a string, `public` when not
/// given, neither longer than 63 bytes; `key` an object whose values are
/// each null, a string, a number or a boolean; `limit` an integer from 1 to
/// 1000; `before` a string of decimal digits; `values` as for `query`.
pub fn read_history(args: &Args) -> Result<(authz::Actor, HistoryRead), Malformed> {
    let wire: HistoryWire = read(&args.0, Problem::HistoryShape)?;
    if wire.own.is_none() {
        return Err(Malformed(Problem::HistoryOwn));
    }
    let table = wire.table.ok_or(Malformed(Problem::Table))?;
    let schema = wire.schema.unwrap_or_else(|| "public".to_owned());
    // No name in Postgres is longer (NAMEDATALEN - 1); this also bounds
    // what of the caller's goes into the entry's `statement`.
    if table.len() > HISTORY_NAME_BYTES || schema.len() > HISTORY_NAME_BYTES {
        return Err(Malformed(Problem::Names));
    }
    let before = match wire.before {
        None => i64::MAX,
        Some(id) if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) => {
            // An id past the greatest there can be leaves nothing out.
            id.parse::<i64>().unwrap_or(i64::MAX)
        }
        Some(_) => return Err(Malformed(Problem::Before)),
    };
    Ok((
        wire.actor.unwrap_or(authz::Actor::User),
        HistoryRead {
            schema,
            table,
            key: wire.key.map(|key| key_map(key.0)),
            limit: wire.limit.unwrap_or(HISTORY_DEFAULT_LIMIT),
            before,
            values: wire.values.unwrap_or_default(),
        },
    ))
}

// -------------------------------------------------------------------- storage

/// A put's body as the raw interface's arguments carry it: what the
/// platform's glue (crate::runner's `prelude.js`) made of what the code
/// passed.
#[derive(Debug)]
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

#[derive(Deserialize)]
#[serde(untagged)]
enum BodyWire {
    Empty(()),
    Text(String),
    Marker(Marker),
}

fn body_member<'de, D: Deserializer<'de>>(d: D) -> Result<Option<PutBody>, D::Error> {
    let body = BodyWire::deserialize(d).map_err(|_| fail::<D::Error>(Problem::BodyKinds))?;
    Ok(Some(match body {
        BodyWire::Empty(()) => PutBody::Empty,
        BodyWire::Text(text) => PutBody::Text(text),
        BodyWire::Marker(marker) => match marker {
            Marker {
                native: Some(id),
                pumped: None,
                length: None,
                locked: None,
                closed: None,
                busy: None,
            } => PutBody::Native(id),
            Marker {
                native: None,
                pumped: Some(id),
                length,
                locked: None,
                closed: None,
                busy: None,
            } => PutBody::Pumped { id, length },
            Marker {
                native: None,
                pumped: None,
                length: None,
                locked: Some(true),
                closed: None,
                busy: None,
            } => return Err(fail(Problem::BodyLocked)),
            Marker {
                native: None,
                pumped: None,
                length: None,
                locked: None,
                closed: Some(true),
                busy: None,
            } => return Err(fail(Problem::BodyRead)),
            Marker {
                native: None,
                pumped: None,
                length: None,
                locked: None,
                closed: None,
                busy: Some(true),
            } => PutBody::Busy,
            _ => return Err(fail(Problem::BodyKinds)),
        },
    }))
}

fn content_type_checked<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    match content_type_member(d)? {
        Some(given) if is_content_type(&given) => Ok(Some(given)),
        _ => Err(fail(Problem::ContentType)),
    }
}

fn delimiter_member<'de, D: Deserializer<'de>>(d: D) -> Result<Option<bool>, D::Error> {
    match String::deserialize(d) {
        Ok(d) if d == "/" => Ok(Some(true)),
        _ => Err(fail(Problem::Delimiter)),
    }
}

fn page_member<'de, D: Deserializer<'de>>(d: D) -> Result<Option<usize>, D::Error> {
    match u64::deserialize(d)
        .ok()
        .and_then(|n| usize::try_from(n).ok())
    {
        Some(limit) if (1..=PAGE).contains(&limit) => Ok(Some(limit)),
        _ => Err(fail(Problem::StorageLimit)),
    }
}

member!(cursor_member, String, Problem::CursorType);

/// `head`, `get` and `delete`.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct KeyWireArgs {
    #[serde(default, deserialize_with = "storage_resource")]
    resource: Option<String>,
    #[serde(rename = "own", default, deserialize_with = "storage_own")]
    _own: Option<IgnoredAny>,
    #[serde(rename = "as", default, deserialize_with = "actor_member")]
    actor: Option<authz::Actor>,
    #[serde(default, deserialize_with = "key_member")]
    key: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PutWireArgs {
    #[serde(default, deserialize_with = "storage_resource")]
    resource: Option<String>,
    #[serde(rename = "own", default, deserialize_with = "storage_own")]
    _own: Option<IgnoredAny>,
    #[serde(rename = "as", default, deserialize_with = "actor_member")]
    actor: Option<authz::Actor>,
    #[serde(default, deserialize_with = "key_member")]
    key: Option<String>,
    #[serde(default, deserialize_with = "body_member")]
    body: Option<PutBody>,
    #[serde(default, deserialize_with = "content_type_checked")]
    content_type: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ListWireArgs {
    #[serde(default, deserialize_with = "storage_resource")]
    resource: Option<String>,
    #[serde(rename = "own", default, deserialize_with = "storage_own")]
    _own: Option<IgnoredAny>,
    #[serde(rename = "as", default, deserialize_with = "actor_member")]
    actor: Option<authz::Actor>,
    #[serde(default, deserialize_with = "prefix_member")]
    prefix: Option<String>,
    #[serde(default, deserialize_with = "delimiter_member")]
    delimiter: Option<bool>,
    #[serde(default, deserialize_with = "page_member")]
    limit: Option<usize>,
    #[serde(default, deserialize_with = "cursor_member")]
    cursor: Option<String>,
}

/// Which of the five Storage operations is asked, for what its arguments
/// are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// head, get, delete.
    Key,
    Put,
    List,
}

/// What a Storage operation asks, its arguments read.
#[derive(Debug)]
pub enum Asked {
    /// head, get, delete.
    Key(String),
    Put {
        key: String,
        body: PutBody,
        content_type: Option<String>,
    },
    List {
        prefix: String,
        delimiter: bool,
        limit: usize,
        after: Option<Position>,
    },
}

/// The Storage arguments read.
#[derive(Debug)]
pub struct StorageArgs {
    pub resource: String,
    pub actor: authz::Actor,
    pub asked: Asked,
}

/// Reads the arguments of a Storage operation of `shape`, strictly. `args`
/// is moved in: a put's body is moved on, never copied.
pub fn read_storage(shape: Shape, args: Args, cursors: &Sealer) -> Result<StorageArgs, Malformed> {
    match shape {
        Shape::Key => {
            let wire: KeyWireArgs = read(args.0, Problem::StorageShape)?;
            Ok(StorageArgs {
                resource: wire.resource.ok_or(Malformed(Problem::StorageResource))?,
                actor: wire.actor.unwrap_or(authz::Actor::User),
                asked: Asked::Key(wire.key.ok_or(Malformed(Problem::FileKey))?),
            })
        }
        Shape::Put => {
            let wire: PutWireArgs = read(args.0, Problem::StorageShape)?;
            let resource = wire.resource.ok_or(Malformed(Problem::StorageResource))?;
            let key = wire.key.ok_or(Malformed(Problem::FileKey))?;
            let body = wire.body.ok_or(Malformed(Problem::BodyMissing))?;
            Ok(StorageArgs {
                resource,
                actor: wire.actor.unwrap_or(authz::Actor::User),
                asked: Asked::Put {
                    key,
                    body,
                    content_type: wire.content_type,
                },
            })
        }
        Shape::List => {
            let wire: ListWireArgs = read(args.0, Problem::StorageShape)?;
            let resource = wire.resource.ok_or(Malformed(Problem::StorageResource))?;
            let prefix = wire.prefix.unwrap_or_default();
            let delimiter = wire.delimiter.unwrap_or(false);
            let after = match wire.cursor {
                None => None,
                Some(cursor) => Some(
                    cursors
                        .open(&resource, &prefix, delimiter, &cursor)
                        .ok_or(Malformed(Problem::CursorBad))?,
                ),
            };
            Ok(StorageArgs {
                resource,
                actor: wire.actor.unwrap_or(authz::Actor::User),
                asked: Asked::List {
                    prefix,
                    delimiter,
                    limit: wire.limit.unwrap_or(DEFAULT_PAGE),
                    after,
                },
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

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
                | Problem::CursorBad => (),
            };
        }
        let mut sentences: Vec<&str> = Problem::ALL.iter().map(|p| p.words()).collect();
        sentences.sort_unstable();
        sentences.dedup();
        // `TxType` and `EndShape`, `HistoryLimit` and `StorageLimit` say one sentence.
        assert_eq!(sentences.len(), Problem::ALL.len() - 2);
    }

    #[test]
    fn a_problem_travels_through_serde_as_itself_and_nothing_else_does() {
        for problem in Problem::ALL {
            assert_eq!(carried(&Carried(*problem)), Some(*problem));
        }
        assert_eq!(carried(&"unknown field `x`"), None);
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
        let (actor, read) = read_history(&Args::of(json!({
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
