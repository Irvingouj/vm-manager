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

    /// The value it holds, for what hands it on as a value still (the
    /// gateway's answers to Application code, until the boundary is typed).
    pub fn into_value(self) -> Value {
        self.0
    }

    /// Whether it is JSON `null`.
    pub fn is_null(&self) -> bool {
        self.0.is_null()
    }

    /// The JSON it holds, on one line with no space.
    pub fn compact(&self) -> String {
        self.0.to_string()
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
    use super::Open;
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
