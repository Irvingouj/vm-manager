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
}

impl From<Value> for Open {
    fn from(value: Value) -> Self {
        Self(value)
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
