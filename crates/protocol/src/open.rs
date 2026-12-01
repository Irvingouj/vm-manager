//! [`Open`]: the one place a JSON value of no fixed shape is held (ADR 0029).
//!
//! A JSON shape in this program is a type that derives `Serialize` and
//! `Deserialize`, shared by what writes it and what reads it. A few members
//! have no shape the program can name, because the program does not decide
//! it: a cell of a row a database answered, a column of type `json`, a value
//! an Application stored. Such a member is typed `Open`, and nothing else is.
//!
//! What may be `Open`:
//!
//! - always a MEMBER of a typed shape (a field of a `*View`, `*Body`,
//!   `*File` or `*Record`), never a request's body, an answer or a parameter
//!   of its own: the shape around it still says its names and its members;
//! - content that comes from outside the program and is passed through or
//!   shown, never read member by member by name. A reader that needs one of
//!   its members makes a type for it and reads it with [`Open::to`].
//!
//! It is a newtype over [`serde_json::Value`], not over a raw value, because
//! the program builds and inspects what it holds (a cell is made from a
//! column's type, a stored value is compared). It is the one place outside
//! `serde_json` itself where `Value` is named; `blackbox/tests/structure_json.rs`
//! holds that.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A JSON value of no fixed shape, a member of a typed shape. Written and
/// read as the JSON it holds, with nothing added around it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Open(Value);

impl Open {
    /// The value read as `T`: a reader that needs a member of it makes a
    /// type for it and reads it here, never by walking the value.
    pub fn to<T: DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        T::deserialize(&self.0)
    }

    /// The value read as a `T` from an object only (a struct target: a
    /// struct's derived reader would take a sequence too). The reader of a
    /// struct from content the program did not just make.
    pub fn to_object<T: DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        self.to::<ObjectOnly<T>>().map(|only| only.0)
    }

    /// `value` written as JSON and held open: the one place a typed value
    /// the program made becomes a value of no fixed shape (the tool's
    /// `Done`, which hands it on to be printed). It fails, with the reason,
    /// where serde does (only a map with keys that are not text), and never
    /// holds `null` in its place.
    pub fn from_typed(value: &(impl Serialize + ?Sized)) -> Result<Self, OpenError> {
        serde_json::to_value(value)
            .map(Self)
            .map_err(OpenError::from)
    }

    /// The value it holds, for the one place it leaves the program as the
    /// vendored runtime's `serde_json::Value` (`vibe-engine`'s `host.rs`
    /// `to_runtime`).
    pub fn into_value(self) -> Value {
        self.0
    }

    /// `{ name: inner }`, `inner` moved in, not written again: an answer
    /// that wraps a value another module made (the gateway's `{ ok: rows }`).
    #[must_use]
    pub fn one_member(name: &str, inner: Open) -> Self {
        let mut object = serde_json::Map::with_capacity(1);
        object.insert(name.to_owned(), inner.0);
        Self(Value::Object(object))
    }

    /// `self`, an object, with `inner` moved in as its member `name` (put
    /// in place of one of that name); anything else is left as it is. The
    /// one member of an answer too large to be written again: a query's
    /// rows, put into the answer `Open::from_typed` made of the rest
    /// (`executor::Rows::into_wire`).
    #[must_use]
    pub fn with_member(mut self, name: &str, inner: Open) -> Self {
        if let Value::Object(object) = &mut self.0 {
            object.insert(name.to_owned(), inner.0);
        }
        self
    }

    /// The boolean cell `true`.
    pub const TRUE: Self = Self(Value::Bool(true));

    /// The boolean cell `false`.
    pub const FALSE: Self = Self(Value::Bool(false));

    /// A whole number cell.
    pub fn integer(value: i64) -> Self {
        Self(Value::from(value))
    }

    /// A number cell (`serde_json::Number::from_f64` refuses what is not
    /// finite).
    pub fn number(value: serde_json::Number) -> Self {
        Self(Value::Number(value))
    }

    /// A text cell, moved in.
    pub fn text(value: String) -> Self {
        Self(Value::String(value))
    }

    /// An array of `items`, each moved in: a row of cells, or the rows of an
    /// answer. Nothing is written again (`Open` is its value, so the vector
    /// is reused where it can be).
    pub fn array(items: Vec<Open>) -> Self {
        Self(Value::Array(items.into_iter().map(|item| item.0).collect()))
    }

    /// Cell `at` of a row (an array), read as [`CellRead`].
    pub fn cell(&self, at: usize) -> CellRead<'_> {
        CellRead::of(self.0.get(at))
    }

    /// Each cell of a row (an array) read as [`CellRead`]; none when it is
    /// no array.
    pub fn cells(&self) -> impl Iterator<Item = CellRead<'_>> {
        self.0
            .as_array()
            .map_or(&[][..], Vec::as_slice)
            .iter()
            .map(|cell| CellRead::of(Some(cell)))
    }

    /// Whether it is JSON `null`.
    pub fn is_null(&self) -> bool {
        self.0.is_null()
    }

    /// The JSON it holds, on one line with no space.
    pub fn compact(&self) -> String {
        self.0.to_string()
    }

    /// Puts `number` in place of the whole number at `path` (the names of
    /// members of objects, outermost first), when one is there; anything
    /// else (no such member, a member of another type, an array on the way)
    /// is left as it is. The engine's one edit of what Application code
    /// passed and receives: a stream's number in a body marker (`$native`,
    /// `$pumped`, `$stream`), which names a stream of one side and must name
    /// the other side's.
    pub fn replace_number(&mut self, path: &[&str], number: u64) {
        let mut at = &mut self.0;
        for name in path {
            let Some(member) = at.as_object_mut().and_then(|object| object.get_mut(*name)) else {
                return;
            };
            at = member;
        }
        if at.as_u64().is_some() {
            *at = Value::from(number);
        }
    }
}

/// A member read as `T`, and `T`'s default when it is anything else: for
/// what a program's own child process or a file answers and the tool takes
/// no more of than it can use (`#[serde(deserialize_with = "lenient")]`).
pub fn lenient<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: DeserializeOwned + Default,
{
    Ok(Open::deserialize(deserializer)?
        .to::<T>()
        .unwrap_or_default())
}

/// `bytes` read as a `T` from a JSON object, and from nothing else: the
/// one reader of a file or an answer the program does not make in the same
/// breath (ADR 0029). A derived struct reader also takes a sequence (its
/// members in order), which would read `["storage", "read"]` as a
/// Resource; this refuses it. Trailing characters are refused as
/// `serde_json` does. For a `T` that is a list or a scalar, [`read_any`].
pub fn read<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, serde_json::Error> {
    serde_json::from_slice::<ObjectOnly<T>>(bytes).map(|only| only.0)
}

/// Whether `bytes` are JSON as a value of no fixed shape takes it, whatever
/// their shape: every number within a float's range, every text valid UTF-8
/// with no lone surrogate, at most 128 levels deep, nothing after it. A
/// derived reader skips a member its type does not name without those checks
/// (`serde::de::IgnoredAny`), so it reads texts that are not JSON there; this
/// is the check that refuses them, for content an outsider fills in and the
/// program judges (an identity provider's token, keys and documents).
pub fn whole_json(bytes: &[u8]) -> Result<(), serde_json::Error> {
    serde_json::from_slice::<Value>(bytes).map(drop)
}

/// [`read`] of a text first held whole by [`whole_json`]: a member the type
/// ignores is refused where it is not JSON, as the type's own members are.
pub fn read_whole<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, serde_json::Error> {
    whole_json(bytes)?;
    read(bytes)
}

/// [`read`] of text.
pub fn read_str<T: DeserializeOwned>(text: &str) -> Result<T, serde_json::Error> {
    serde_json::from_str::<ObjectOnly<T>>(text).map(|only| only.0)
}

/// `bytes` read as a `T` that is not an object (a list, a text, an
/// [`Open`]): the same reader, with no object required.
pub fn read_any<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, serde_json::Error> {
    serde_json::from_slice(bytes)
}

/// [`read_any`] of text.
pub fn read_any_str<T: DeserializeOwned>(text: &str) -> Result<T, serde_json::Error> {
    serde_json::from_str(text)
}

/// The cells of the rows a database answered, each row a JSON array: what a
/// cell of the rows holds is the column's type, so a cell is read here, as
/// text or as a flag, and never by walking the value.
///
/// The text in cell `cell` of row `row`; `None` when there is none or it is
/// no text.
pub fn cell_text(rows: &[Open], row: usize, cell: usize) -> Option<String> {
    match rows.get(row)?.cell(cell) {
        CellRead::Text(text) => Some(text.to_owned()),
        CellRead::Null | CellRead::Other => None,
    }
}

/// A cell of a row, as a reader of text cells sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CellRead<'a> {
    Text(&'a str),
    /// SQL null.
    Null,
    /// No such cell, or a cell of another type.
    Other,
}

impl<'a> CellRead<'a> {
    fn of(cell: Option<&'a Value>) -> Self {
        match cell {
            Some(Value::String(text)) => Self::Text(text),
            Some(Value::Null) => Self::Null,
            _ => Self::Other,
        }
    }
}

/// What a cell holds, read as a boolean.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Flag {
    Yes,
    No,
    /// There is no such cell, or it is no boolean.
    Missing,
}

impl Flag {
    /// Whether it is `true`: a missing cell is not.
    pub fn is_yes(self) -> bool {
        self == Self::Yes
    }
}

/// The boolean in cell `cell` of row `row`: [`Flag::Missing`] when there is
/// none or it is no boolean.
pub fn cell_flag(rows: &[Open], row: usize, cell: usize) -> Flag {
    match rows
        .get(row)
        .and_then(|r| r.0.get(cell))
        .and_then(Value::as_bool)
    {
        Some(true) => Flag::Yes,
        Some(false) => Flag::No,
        None => Flag::Missing,
    }
}

/// The first row's cells as text, a cell that is none empty; empty when
/// there is no row.
pub fn first_row_texts(rows: &[Open]) -> Vec<String> {
    rows.first()
        .map(|row| {
            row.cells()
                .map(|cell| match cell {
                    CellRead::Text(text) => text.to_owned(),
                    CellRead::Null | CellRead::Other => String::new(),
                })
                .collect()
        })
        .unwrap_or_default()
}

/// A value could not be written as JSON.
#[derive(Debug, thiserror::Error)]
pub enum OpenError {
    #[error("a value could not be written as JSON: {0}")]
    NotWritten(#[from] serde_json::Error),
}

impl From<Value> for Open {
    fn from(value: Value) -> Self {
        Self(value)
    }
}

impl From<&str> for Open {
    fn from(text: &str) -> Self {
        Self(Value::from(text))
    }
}

/// An `Open` read as a type, the value moved: a string is handed over owned,
/// never copied (the gateway's reader of a Storage put's body). A reader
/// says `T::deserialize(open.into_deserializer())` and never names the value
/// inside.
impl<'de> serde::de::IntoDeserializer<'de, serde_json::Error> for Open {
    type Deserializer = Value;

    fn into_deserializer(self) -> Value {
        self.0
    }
}

/// An `Open` read as a type, borrowed: a string is lent to a `&'de str`
/// member (the gateway's and `fetch`'s readers of Application code's
/// arguments).
impl<'de> serde::de::IntoDeserializer<'de, serde_json::Error> for &'de Open {
    type Deserializer = &'de Value;

    fn into_deserializer(self) -> &'de Value {
        &self.0
    }
}

/// A member of a shape that an outsider fills in (an identity provider's
/// token, key set, discovery document or answer) and that the program
/// judges member by member: read as `T`, or present and not a `T` (a number
/// where text was meant, a `null`), or not there at all. The three are told
/// apart on purpose: a claim of the wrong type is a refusal where an absent
/// one is not, and `Option<T>` would take `null` for absent. Never fails to
/// read, whatever the member holds; use it only where the caller decides what
/// each case means. A struct holding it says `#[serde(default)]` on the
/// field, so that an absent member reads as [`Member::Absent`].
#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub enum Member<T> {
    /// The member, read as `T`.
    Is(T),
    /// The member is there and is not a `T`.
    Other(serde::de::IgnoredAny),
    /// The member is not there.
    #[serde(skip_deserializing)]
    Absent,
}

// By hand: a derive would ask `T: Default` of every member type, and a
// `#[serde(default)]` on a member needs only this.
#[expect(
    clippy::derivable_impls,
    reason = "a derived Default asks T: Default, which a member's type (a number, a list) need not have"
)]
impl<T> Default for Member<T> {
    fn default() -> Self {
        Self::Absent
    }
}

impl<T> Member<T> {
    /// The member when it is there and a `T`.
    pub fn is(&self) -> Option<&T> {
        match self {
            Self::Is(value) => Some(value),
            Self::Other(_) | Self::Absent => None,
        }
    }

    /// The member when it is there and a `T`, taken out.
    pub fn into_is(self) -> Option<T> {
        match self {
            Self::Is(value) => Some(value),
            Self::Other(_) | Self::Absent => None,
        }
    }

    /// Whether the member is not there at all (a `null` is there).
    pub fn is_absent(&self) -> bool {
        matches!(self, Self::Absent)
    }
}

/// A `T` read only from a JSON object. A derived struct reader also takes a
/// sequence (its members in order), so a stored `["storage", "read"]` would
/// be read as a Resource; here it is refused.
pub struct ObjectOnly<T>(pub T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for ObjectOnly<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Reader<T>(std::marker::PhantomData<T>);
        impl<'de, T: Deserialize<'de>> serde::de::Visitor<'de> for Reader<T> {
            type Value = ObjectOnly<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object")
            }

            fn visit_map<A: serde::de::MapAccess<'de>>(
                self,
                map: A,
            ) -> Result<Self::Value, A::Error> {
                T::deserialize(serde::de::value::MapAccessDeserializer::new(map)).map(ObjectOnly)
            }
        }
        deserializer.deserialize_map(Reader(std::marker::PhantomData))
    }
}

#[cfg(test)]
mod tests {
    use super::{Open, read, read_any, read_str, read_whole, whole_json};

    /// Texts a derived reader takes in a member it ignores and that are no
    /// JSON: `read` reads each, `whole_json` and `read_whole` refuse each.
    fn not_json_in_an_ignored_member() -> Vec<(&'static str, Vec<u8>)> {
        let mut deep = br#"{"name":"a","x":"#.to_vec();
        deep.extend(std::iter::repeat_n(b'[', 200));
        deep.extend(std::iter::repeat_n(b']', 200));
        deep.push(b'}');
        vec![
            (
                "a number past a float",
                br#"{"name":"a","x":1e400}"#.to_vec(),
            ),
            (
                "bytes that are no UTF-8",
                b"{\"name\":\"a\",\"x\":\"\xff\"}".to_vec(),
            ),
            ("a lone surrogate", br#"{"name":"a","x":"\ud800"}"#.to_vec()),
            ("deeper than 128", deep),
        ]
    }

    #[test]
    fn read_whole_refuses_what_is_no_json_in_a_member_the_type_ignores() {
        for (what, body) in not_json_in_an_ignored_member() {
            assert!(read::<Named>(&body).is_ok(), "read takes {what}");
            assert!(whole_json(&body).is_err(), "whole_json refuses {what}");
            assert!(
                read_whole::<Named>(&body).is_err(),
                "read_whole refuses {what}"
            );
        }
        assert_eq!(
            read_whole::<Named>(b"{\"name\":\"a\",\"x\":[1e300,\"\\u00e9\"]}").ok(),
            Some(Named { name: "a".into() })
        );
        assert!(read_whole::<Named>(br#"["a"]"#).is_err());
        assert!(whole_json(br#"["a"]"#).is_ok());
    }

    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct Pair(String, String);

    #[derive(Debug, PartialEq, serde::Deserialize)]
    struct Named {
        name: String,
    }

    #[test]
    fn read_takes_an_object_and_no_sequence() {
        assert_eq!(
            read::<Named>(br#"{"name":"a","extra":1}"#).ok(),
            Some(Named { name: "a".into() })
        );
        assert!(read::<Named>(br#"["a"]"#).is_err());
        assert!(read_str::<Named>(r#"{"name":"a"} x"#).is_err());
        assert!(read::<Pair>(br#"["a","b"]"#).is_err());
        assert_eq!(
            read_any::<Pair>(br#"["a","b"]"#).ok(),
            Some(Pair("a".into(), "b".into()))
        );
    }

    use serde::{Deserialize, Serialize};
    use serde_json::{Value, json};

    #[derive(Debug, PartialEq, Serialize, Deserialize)]
    struct Cell {
        name: String,
        value: Open,
    }

    /// Written as the JSON it holds, whatever it is, and read back the same.
    #[test]
    fn an_open_member_is_the_json_it_holds() {
        for held in [
            Value::Null,
            json!(true),
            json!(12),
            json!("text"),
            json!([1, "two", null]),
            json!({"b": 1, "a": {"c": []}}),
        ] {
            let cell = Cell {
                name: "c".to_owned(),
                value: Open::from(held.clone()),
            };
            let written = serde_json::to_string(&cell).unwrap_or_default();
            let expected =
                serde_json::to_string(&json!({"name": "c", "value": held})).unwrap_or_default();
            assert_eq!(written, expected);
            let read: Result<Cell, _> = serde_json::from_str(&written);
            assert_eq!(read.ok(), Some(cell));
        }
    }

    #[test]
    fn a_typed_value_is_held_as_the_json_it_writes() {
        #[derive(Serialize)]
        struct Named {
            name: &'static str,
        }
        let held = Open::from_typed(&Named { name: "ada" }).expect("a struct is written");
        assert_eq!(held.compact(), r#"{"name":"ada"}"#);
        assert!(!held.is_null());
        assert!(Open::default().is_null());
    }

    #[test]
    fn a_value_that_cannot_be_written_is_an_error_and_not_null() {
        use std::collections::BTreeMap;
        let mut keyed: BTreeMap<(u8, u8), u8> = BTreeMap::new();
        keyed.insert((1, 2), 3);
        assert!(Open::from_typed(&keyed).is_err());
    }

    #[test]
    fn it_is_read_as_a_type() {
        #[derive(Debug, PartialEq, Deserialize)]
        struct Name {
            name: String,
        }
        let open = Open::from(json!({"name": "ada"}));
        assert_eq!(
            open.to::<Name>().ok(),
            Some(Name {
                name: "ada".to_owned()
            })
        );
        assert!(Open::from(json!(3)).to::<Name>().is_err());
    }
}
