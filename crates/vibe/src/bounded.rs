//! A JSON array or object of a body, **bounded while it is read** (ADR
//! 0030): `AtMost<N, T>`, an array of at most `N` elements, and
//! `UniqueMap<N, V>`, an object of at most `N` keys, each once. The element
//! or key past `N` is refused as it is met, with the words of [`TOO_MANY`],
//! so a body of millions of elements never becomes a collection of them.
//! The API's bodies (crate::api::forms) and the OIDC connection's body
//! (crate::oidc::connection) read their lists with them.

use std::collections::BTreeMap;
use std::fmt;

use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};

/// What a collection of a body is read as: the one visitor of this module
/// ([`Reads`]) calls the method of the shape the body has. What a type does
/// not read is refused as a value of the wrong type.
trait Collects<'de>: Sized {
    /// What is said of the shape asked for.
    const EXPECTING: &'static str;

    fn from_map<A: MapAccess<'de>>(_: A) -> Result<Self, A::Error> {
        Err(de::Error::invalid_type(
            de::Unexpected::Other("an object"),
            &Self::EXPECTING,
        ))
    }

    fn from_seq<A: SeqAccess<'de>>(_: A) -> Result<Self, A::Error> {
        Err(de::Error::invalid_type(
            de::Unexpected::Other("an array"),
            &Self::EXPECTING,
        ))
    }
}

/// The visitor of every [`Collects`].
struct Reads<C>(std::marker::PhantomData<C>);

impl<'de, C: Collects<'de>> Visitor<'de> for Reads<C> {
    type Value = C;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(C::EXPECTING)
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<C, A::Error> {
        C::from_map(map)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<C, A::Error> {
        C::from_seq(seq)
    }
}

/// A JSON object as a map of one kind of value, each key once, **at most `N`
/// keys**: a key twice is refused as a member of a struct given twice is, and
/// the key past `N` is refused as it is met (before its value is read), with
/// the words of [`TOO_MANY`].
#[derive(Debug)]
pub(crate) struct UniqueMap<const N: usize, V>(pub(crate) BTreeMap<String, V>);

impl<'de, const N: usize, V: Deserialize<'de>> Collects<'de> for UniqueMap<N, V> {
    const EXPECTING: &'static str = "a JSON object";

    fn from_map<A: MapAccess<'de>>(mut map: A) -> Result<Self, A::Error> {
        let mut entries = BTreeMap::new();
        while let Some(key) = map.next_key::<String>()? {
            if entries.len() == N {
                return Err(de::Error::custom(format_args!("{TOO_MANY}{N}")));
            }
            if entries.contains_key(&key) {
                return Err(de::Error::custom(format_args!("duplicate field `{key}`")));
            }
            entries.insert(key, map.next_value::<V>()?);
        }
        Ok(Self(entries))
    }
}

impl<'de, const N: usize, V: Deserialize<'de>> Deserialize<'de> for UniqueMap<N, V> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(Reads(std::marker::PhantomData))
    }
}

/// A JSON array of at most `N` elements, **bounded while it is read**: the
/// element past `N` is refused as it is met, so a body of millions of
/// elements never becomes a `Vec` of them. The refusal's words are
/// [`TOO_MANY`], which [`BodyProblem`] reads back.
#[derive(Debug, serde::Serialize)]
#[serde(transparent)]
pub(crate) struct AtMost<const N: usize, T>(pub(crate) Vec<T>);

/// What a list past its bound says (`serde` carries it as a custom error).
pub(crate) const TOO_MANY: &str = "too many elements: at most ";

impl<'de, const N: usize, T: Deserialize<'de>> Collects<'de> for AtMost<N, T> {
    const EXPECTING: &'static str = "an array";

    fn from_seq<A: SeqAccess<'de>>(mut seq: A) -> Result<Self, A::Error> {
        // Grown as it is read: nothing is reserved on what the body says it
        // holds.
        let mut items = Vec::new();
        while items.len() < N {
            match seq.next_element::<T>()? {
                Some(item) => items.push(item),
                None => return Ok(Self(items)),
            }
        }
        // The element past `N` is not read as a `T`: whatever it holds, the
        // refusal is the bound's (its JSON is still checked as JSON).
        if seq.next_element::<de::IgnoredAny>()?.is_some() {
            return Err(de::Error::custom(format_args!("{TOO_MANY}{N}")));
        }
        Ok(Self(items))
    }
}

impl<'de, const N: usize, T: Deserialize<'de>> Deserialize<'de> for AtMost<N, T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_seq(Reads(std::marker::PhantomData))
    }
}

#[cfg(test)]
mod tests {
    use super::{AtMost, TOO_MANY};

    #[test]
    fn an_array_up_to_its_bound_is_read_whole() {
        let read: AtMost<2, u32> = serde_json::from_str("[1, 2]").unwrap();
        assert_eq!(read.0, vec![1, 2]);
        let read: AtMost<2, u32> = serde_json::from_str("[]").unwrap();
        assert!(read.0.is_empty());
    }

    #[test]
    fn a_malformed_element_past_the_bound_is_refused_as_too_many() {
        for body in ["[1, 2, \"three\"]", "[1, 2, {\"a\": [1]}]", "[1, 2, 3]"] {
            let error = serde_json::from_str::<AtMost<2, u32>>(body).unwrap_err();
            assert!(error.to_string().starts_with(TOO_MANY), "{body}: {error}");
        }
    }

    #[test]
    fn a_malformed_element_within_the_bound_is_refused_as_itself() {
        let error = serde_json::from_str::<AtMost<2, u32>>("[1, \"two\"]").unwrap_err();
        assert!(!error.to_string().starts_with(TOO_MANY), "{error}");
    }
}
