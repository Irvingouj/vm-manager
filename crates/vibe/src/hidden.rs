//! A value that must never be shown: the one type for it, and the one
//! comparison of two of them (AGENTS.md, rule 9; docs/adr/0033).
//!
//! [`Hidden`] holds a secret (a password, a key, a token, a credential)
//! and does four things for every one of them, so that no module writes
//! them again:
//!
//! - its `Debug` shows `<hidden>` and nothing of the value, and it has no
//!   `Display`, so a derived `Debug` of a type that holds one is safe;
//! - the value is overwritten when it is dropped (`zeroize`, which the
//!   compiler may not remove as a dead write, as it may `fill(0)`);
//! - two are compared in constant time ([`same`], `subtle`);
//! - the only way to the value is [`Hidden::expose`], called where it is
//!   sent, hashed or sealed.
//!
//! A module that has a secret of its own meaning (a `Password`, an
//! `IdentityKey`) wraps a `Hidden` in a type of its own and derives
//! `Debug`; it never writes an `impl Debug` by hand
//! (`blackbox/tests/structure_classes.rs`).

use std::fmt;

use serde::{Deserialize, Serialize, Serializer};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, Zeroizing};

/// A value never to be shown. See the module. Read as the value it holds,
/// kept hidden from then on (`from = "T"`); never written but through
/// [`store`].
#[derive(Deserialize)]
#[serde(from = "T", bound(deserialize = "T: Zeroize + Deserialize<'de>"))]
pub struct Hidden<T: Zeroize>(Zeroizing<T>);

/// A value read (a password in a body, a key in a file), kept as a secret
/// from now on.
impl<T: Zeroize> From<T> for Hidden<T> {
    fn from(value: T) -> Self {
        Self::new(value)
    }
}

/// A secret that is text: a password, a token, a credential.
pub type HiddenText = Hidden<String>;

/// A secret that is `N` bytes: a key.
pub type HiddenKey<const N: usize> = Hidden<[u8; N]>;

impl<T: Zeroize> Hidden<T> {
    pub fn new(value: T) -> Self {
        Self(Zeroizing::new(value))
    }

    /// The value, where it is sent, hashed or sealed.
    pub fn expose(&self) -> &T {
        &self.0
    }
}

/// A buffer that is overwritten when dropped, kept as a secret from now on.
impl<T: Zeroize> From<Zeroizing<T>> for Hidden<T> {
    fn from(value: Zeroizing<T>) -> Self {
        Self(value)
    }
}

impl<T: Zeroize> fmt::Debug for Hidden<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("<hidden>")
    }
}

/// A copy of a secret is made on purpose: the caller says so by calling
/// `clone`.
impl<T: Zeroize + Clone> Clone for Hidden<T> {
    fn clone(&self) -> Self {
        Self::new(T::clone(&self.0))
    }
}

impl<T: Zeroize + AsRef<[u8]>> Hidden<T> {
    /// Whether the two hold the same value, in a time that does not depend
    /// on where they differ. There is no `==` on a `Hidden`: this is the one
    /// comparison of two secrets.
    pub fn same(&self, other: &Self) -> bool {
        same(self.0.as_ref(), other.0.as_ref())
    }
}

impl HiddenText {
    /// A bearer value for a call. Wipe the temporary prefixed bytes after
    /// the sensitive header has its own copy.
    pub(crate) fn bearer(&self) -> Option<hyper::header::HeaderValue> {
        let text = zeroize::Zeroizing::new(format!("Bearer {}", self.as_str()));
        Self::sensitive_header(&text)
    }

    pub(crate) fn api_key(&self) -> Option<hyper::header::HeaderValue> {
        Self::sensitive_header(self.as_str())
    }

    fn sensitive_header(text: &str) -> Option<hyper::header::HeaderValue> {
        let mut value = hyper::header::HeaderValue::from_str(text).ok()?;
        value.set_sensitive(true);
        Some(value)
    }

    /// The text as a `&str`, where it is sent, hashed or sealed.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// A secret written as the value it holds: only where it is sealed or stored
/// (a Resource's login, sealed whole in the platform database). `Hidden` has
/// no `Serialize`, so a derived one on a type that holds a secret does not
/// compile; the field says so with `#[serde(serialize_with = "hidden::store")]`.
pub struct Stored<'a, T: Zeroize>(&'a Hidden<T>);

impl<T: Zeroize + Serialize> Serialize for Stored<'_, T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (*self.0.0).serialize(serializer)
    }
}

impl<T: Zeroize> Hidden<T> {
    /// The secret as it is stored: see [`Stored`].
    pub fn sealed_form(&self) -> Stored<'_, T> {
        Stored(self)
    }
}

/// `serialize_with` for a field that holds a `Hidden` that is stored.
pub fn store<T: Zeroize + Serialize, S: Serializer>(
    secret: &Hidden<T>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    secret.sealed_form().serialize(serializer)
}

/// `serialize_with` for a member that holds a `Hidden` or none, beside
/// `skip_serializing_if = "Option::is_none"`.
pub fn store_any<T: Zeroize + Serialize, S: Serializer>(
    secret: &Option<&Hidden<T>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match secret {
        Some(secret) => store(secret, serializer),
        None => serializer.serialize_none(),
    }
}

/// `serialize_with` for a member that holds a JSON text kept hidden (a
/// service account's key file, sent once in the tool's request), written as
/// that JSON and not as a string, beside `skip_serializing_if =
/// "Option::is_none"`. The text is checked to be JSON first, on the text
/// itself, so a copy is made only of a text that is; the copy `RawValue`
/// needs is wiped once written.
pub fn store_json<S: Serializer>(
    secret: &Option<&HiddenText>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    match secret {
        Some(secret) => {
            // No copy is made of a text that is not JSON: a copy given to
            // `RawValue` and refused would be dropped unwiped.
            if crate::open::read_str::<serde::de::IgnoredAny>(secret.0.as_str()).is_err() {
                return Err(serde::ser::Error::custom("the hidden text is not JSON"));
            }
            let raw = serde_json::value::RawValue::from_string(String::clone(&secret.0))
                .map_err(|_| serde::ser::Error::custom("the hidden text is not JSON"))?;
            let written = raw.serialize(serializer);
            let mut copy = String::from(Box::<str>::from(raw));
            copy.zeroize();
            written
        }
        None => serializer.serialize_none(),
    }
}

/// Whether two byte strings are equal, in a time that does not depend on
/// where they differ (their lengths are not secret). The one comparison of
/// secrets in the program: `subtle`'s `ConstantTimeEq`, because
/// `ring::constant_time` is deprecated in the locked ring.
pub fn same(a: &[u8], b: &[u8]) -> bool {
    bool::from(a.ct_eq(b))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_shows_nothing_of_the_value() {
        let text = HiddenText::new("hunter2".to_owned());
        assert_eq!(format!("{text:?}"), "<hidden>");
        let key: HiddenKey<4> = Hidden::new([1, 2, 3, 4]);
        assert_eq!(format!("{key:?}"), "<hidden>");
        // A derived `Debug` of what holds one shows the type and nothing else.
        #[derive(Debug)]
        #[expect(dead_code, reason = "read by the derived Debug the test formats")]
        struct Password(HiddenText);
        assert_eq!(
            format!("{:?}", Password(HiddenText::new("hunter2".to_owned()))),
            "Password(<hidden>)"
        );
    }

    #[test]
    fn equal_values_are_equal_and_others_are_not() {
        assert!(HiddenText::new("abc".to_owned()).same(&HiddenText::new("abc".to_owned())));
        assert!(!HiddenText::new("abc".to_owned()).same(&HiddenText::new("abd".to_owned())));
        assert!(!HiddenText::new("abc".to_owned()).same(&HiddenText::new("ab".to_owned())));
        assert!(Hidden::new([1_u8; 3]).same(&Hidden::new([1_u8; 3])));
    }

    #[test]
    fn a_clone_holds_the_same_value() {
        let text = HiddenText::new("abc".to_owned());
        let copy = text.clone();
        assert!(copy.same(&text));
        assert_eq!(copy.expose(), "abc");
        assert_eq!(text.as_str(), "abc");
    }

    #[test]
    fn serde_reads_the_value_and_writes_it_only_through_the_stored_form() {
        let text = HiddenText::new("abc".to_owned());
        assert_eq!(
            serde_json::to_string(&text.sealed_form()).ok().as_deref(),
            Some("\"abc\"")
        );
        let back: Result<HiddenText, _> = serde_json::from_str("\"abc\"");
        assert_eq!(back.ok().as_ref().map(|t| t.as_str()), Some("abc"));
    }

    /// Dropping overwrites: what `Zeroizing` does is `zeroize` on the value,
    /// which this checks on the value itself.
    #[test]
    fn zeroize_overwrites_the_value() {
        let mut bytes = [7_u8; 8];
        bytes.zeroize();
        assert_eq!(bytes, [0_u8; 8]);
    }

    /// The comparison the program had before `subtle` ([`same`]'s old
    /// hand-written form), on every pair of a table.
    fn old_same(a: &[u8], b: &[u8]) -> bool {
        if a.len() != b.len() {
            return false;
        }
        let differ = a.iter().zip(b).fold(0_u8, |acc, (x, y)| acc | (x ^ y));
        std::hint::black_box(differ) == 0
    }

    fn table() -> Vec<Vec<u8>> {
        let mut all: Vec<Vec<u8>> = vec![
            Vec::new(),
            b"a".to_vec(),
            b"ab".to_vec(),
            b"abc".to_vec(),
            "héllo wörld, 日本語".as_bytes().to_vec(),
            "héllo wörld, 日本誤".as_bytes().to_vec(),
            vec![0; 43],
            vec![0xff; 43],
            vec![0; 64],
            vec![0; 65],
        ];
        for byte in 0..=u8::MAX {
            all.push(vec![byte]);
            all.push(vec![byte, 0]);
            all.push(vec![0, byte]);
        }
        let mut long = vec![7_u8; 4096];
        all.push(long.clone());
        if let Some(last) = long.last_mut() {
            *last = 8;
        }
        all.push(long.clone());
        if let Some(first) = long.first_mut() {
            *first = 9;
        }
        all.push(long);
        all
    }

    #[test]
    fn same_answers_as_the_hand_written_comparison_on_every_pair() {
        let all = table();
        for a in &all {
            for b in &all {
                assert_eq!(same(a, b), old_same(a, b), "{a:?} against {b:?}");
            }
        }
    }

    #[test]
    fn same_is_equal_for_equal_bytes_and_false_for_another_length() {
        assert!(same(b"", b""));
        assert!(same(b"abc", b"abc"));
        assert!(!same(b"abc", b"abd"));
        assert!(!same(b"abc", b"ab"));
        assert!(!same(b"", b"a"));
    }
}
