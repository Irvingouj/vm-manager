//! A query's, or a form's, text read as a serde type: the one reader (ADR
//! 0030) that the API's `ApiQuery` and the pages' `PageQuery` and `PageForm`
//! all call, each with its own error.
//!
//! **One rule on every surface.** The text is split on `&` and `=`, and each
//! key and each value is percent-decoded strictly by [`crate::percent`] with
//! `+` a space, as a form writes one. A broken escape (or bytes that are not
//! UTF-8), in any key or value, a parameter the type does not name included,
//! is [`BrokenEscape`]. A parameter the type names given twice is serde's
//! `duplicate_field`, which the caller's error says in its own way; one the
//! type does not name is ignored, with whatever it holds. A pair with no `=`
//! has the empty value, and an empty key names nothing. A value arrives as
//! text, which is also what an `Option<String>` member holds when the
//! parameter is there (serde's own string reader refuses `Option`).
//!
//! These are not `axum::extract::Query` and `Form`: they take a `%` that is
//! not two hex digits as text and non-UTF-8 lossily, where the contract
//! refuses them.

use std::cell::Cell;
use std::marker::PhantomData;

use serde::de::value::MapDeserializer;
use serde::de::{DeserializeOwned, IntoDeserializer, Visitor};

/// A key or a value has a `%` that is not followed by two hex digits, or does
/// not decode to UTF-8.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("a key or a value has a broken escape")]
pub struct BrokenEscape;

/// One parameter of a query or a field of a form, decoded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Field {
    pub name: String,
    pub value: String,
}

/// The fields of `text`, split on `&` and `=` and decoded strictly.
pub fn pairs_of(text: &str) -> Result<Vec<Field>, BrokenEscape> {
    text.split('&')
        .map(|pair| {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            let name = crate::percent::decode_with(key, crate::percent::Plus::Space)
                .ok_or(BrokenEscape)?;
            let value = crate::percent::decode_with(value, crate::percent::Plus::Space)
                .ok_or(BrokenEscape)?;
            Ok(Field { name, value })
        })
        .collect()
}

/// `pairs` read as `T`, as serde reads a map of text.
pub fn deserialize<T: DeserializeOwned, E: serde::de::Error>(
    pairs: impl IntoIterator<Item = Field>,
) -> Result<T, E> {
    let reader = MapDeserializer::<_, E>::new(
        pairs
            .into_iter()
            .map(|field| (field.name, Text(field.value))),
    );
    T::deserialize(reader)
}

/// Why a text is not read as `T`: a broken escape anywhere (found before any
/// field is looked at), or what serde says of the fields, in the caller's
/// error `E` (serde's own `value::Error` where the caller says nothing more
/// of it, or the caller's type where a field given twice is named).
/// `parameter` is the NAME of the parameter that failed, when serde was
/// reading one (never a value: a query can hold a secret).
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum Unread<E: std::error::Error + 'static> {
    #[error(transparent)]
    BrokenEscape(#[from] BrokenEscape),
    #[error("{error}")]
    Fields { error: E, parameter: Option<String> },
}

/// `text` read as `T`. The `parameter` of a failure is a name only when it is
/// one of the field names `T` itself declares (a derived struct's own): a key
/// the sender wrote that `T` does not declare (`T` reads a map of its own, or
/// flattens one) is never carried.
pub fn read<T: DeserializeOwned, E: serde::de::Error>(text: &str) -> Result<T, Unread<E>> {
    let reader = MapDeserializer::<_, E>::new(
        pairs_of(text)?
            .into_iter()
            .map(|field| (field.name, Text(field.value))),
    );
    let declared = Cell::new(&[][..]);
    let named = Declared {
        inner: reader,
        declared: &declared,
    };
    serde_path_to_error::deserialize(named).map_err(|failed| {
        let parameter = failed.path().iter().next().and_then(|segment| {
            // A step of the path is shown as text (a member's key as it
            // is) and carried only when it is one of the names the type
            // declares: so what is carried is the type's own word, never
            // one the sender wrote.
            let shown = segment.to_string();
            declared
                .get()
                .iter()
                .find(|own| **own == shown.as_str())
                .map(|own| (*own).to_owned())
        });
        Unread::Fields {
            error: failed.into_inner(),
            parameter,
        }
    })
}

/// A deserializer that notes the field names the type asks for, and reads as
/// its `inner` does.
struct Declared<'a, D> {
    inner: D,
    declared: &'a Cell<&'static [&'static str]>,
}

impl<'de, D: serde::Deserializer<'de>> serde::Deserializer<'de> for Declared<'_, D> {
    type Error = D::Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<Read<'de, V>, D::Error> {
        self.inner.deserialize_any(visitor)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<Read<'de, V>, D::Error> {
        self.inner.deserialize_option(visitor)
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<Read<'de, V>, D::Error> {
        self.declared.set(fields);
        self.inner.deserialize_struct(name, fields, visitor)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf unit unit_struct newtype_struct seq tuple tuple_struct
        map enum identifier ignored_any
    }
}

/// A value: text, which is also what an optional member holds when the field
/// is there.
struct Text(String);

impl<'de, E: serde::de::Error> IntoDeserializer<'de, E> for Text {
    type Deserializer = TextReader<E>;

    fn into_deserializer(self) -> TextReader<E> {
        TextReader(self.0, PhantomData)
    }
}

/// A query could not be written as text: a member that is not a scalar or an
/// option of one, which the API's query types never have.
#[derive(Debug, thiserror::Error)]
#[error("a query is written of members that are text, numbers or options of them")]
pub struct Unwritable(#[from] serde_urlencoded::ser::Error);

/// `query` written as a query's text, `a=b&c=d` (nothing when no member is
/// given, no `?`): the one writer, the counterpart of [`read`], over the one
/// type the server reads (ADR 0030). A member that is `None` is left out; a
/// byte but letters, digits and `*-._` is `%XX` and a space `+`, which
/// [`read`] takes back as a space. `serde_urlencoded` is the de facto crate
/// for it.
pub fn write<T: serde::Serialize>(query: &T) -> Result<String, Unwritable> {
    Ok(serde_urlencoded::to_string(query)?)
}

/// What a visitor makes (serde's own type, nothing of JSON).
type Read<'de, V> = <V as Visitor<'de>>::Value;

struct TextReader<E>(String, PhantomData<E>);

impl<'de, E: serde::de::Error> serde::Deserializer<'de> for TextReader<E> {
    type Error = E;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<Read<'de, V>, E> {
        visitor.visit_string(self.0)
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<Read<'de, V>, E> {
        visitor.visit_some(self)
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf unit unit_struct newtype_struct seq tuple tuple_struct
        map struct enum identifier ignored_any
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;
    use crate::page_input::FormError;

    #[derive(Debug, Deserialize)]
    struct Asked {
        #[expect(dead_code, reason = "read through serde only")]
        name: Option<String>,
        #[expect(dead_code, reason = "read through serde only")]
        need: String,
        #[expect(dead_code, reason = "read through serde only")]
        n: Option<Number>,
    }

    #[derive(Debug)]
    struct Number;

    impl<'de> Deserialize<'de> for Number {
        fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
            let text = String::deserialize(d)?;
            text.parse::<u8>()
                .map(|_| Self)
                .map_err(|_| serde::de::Error::custom(format!("bad {text}")))
        }
    }

    fn refused(text: &str) -> (FormError, Option<String>, String) {
        match read::<Asked, FormError>(text) {
            Err(Unread::Fields { error, parameter }) => {
                let said = format!("{error} {parameter:?}");
                (error, parameter, said)
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn the_parameter_given_twice_is_named_and_no_value_is_in_the_text() {
        let (error, _, said) = refused("need=a&need=hidden-value");
        assert_eq!(error, FormError::Twice("need"));
        assert!(!said.contains("hidden-value"), "{said}");
    }

    #[test]
    fn the_parameter_missing_is_named() {
        let (error, _, said) = refused("name=hidden-value");
        assert_eq!(error, FormError::Missing("need"));
        assert!(!said.contains("hidden-value"), "{said}");
    }

    #[test]
    fn the_parameter_that_failed_to_parse_is_named_and_its_value_is_not_in_the_text() {
        let (error, parameter, said) = refused("need=a&n=hidden-value");
        assert_eq!(error, FormError::Wrong);
        assert_eq!(parameter.as_deref(), Some("n"));
        assert!(!said.contains("hidden-value"), "{said}");
    }

    /// A type that reads a map of its own: what it fails on is a key the
    /// sender wrote.
    #[derive(Debug, Deserialize)]
    struct Loose {
        #[expect(dead_code, reason = "read through serde only")]
        n: u8,
        #[expect(dead_code, reason = "read through serde only")]
        #[serde(flatten)]
        rest: std::collections::BTreeMap<String, Number>,
    }

    #[test]
    fn a_key_the_sender_wrote_is_never_carried_as_the_parameter() {
        match read::<Loose, FormError>("n=1&sender-key-xyz=hidden-value") {
            Err(Unread::Fields { parameter, error }) => {
                assert_eq!(parameter, None);
                assert!(!format!("{error} {parameter:?}").contains("sender-key-xyz"));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_broken_escape_anywhere_is_refused_before_any_field() {
        assert!(matches!(
            read::<Asked, FormError>("x=%zz&need=a"),
            Err(Unread::BrokenEscape(_))
        ));
    }
}
