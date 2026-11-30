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

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use subtle::ConstantTimeEq;
use zeroize::{Zeroize, Zeroizing};

/// A value never to be shown. See the module.
pub struct Hidden<T: Zeroize>(Zeroizing<T>);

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

/// Two secrets are equal in a time that does not depend on where they
/// differ.
impl<T: Zeroize + AsRef<[u8]>> PartialEq for Hidden<T> {
    fn eq(&self, other: &Self) -> bool {
        same(self.0.as_ref(), other.0.as_ref())
    }
}

impl<T: Zeroize + AsRef<[u8]>> Eq for Hidden<T> {}

impl HiddenText {
    /// The text as a `&str`, where it is sent, hashed or sealed.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

/// A secret is written and read as the value it holds, for the shapes that
/// store one (a Resource's login, which is stored in the platform database
/// as it was given). A shape that is sent to a person never holds one.
impl<T: Zeroize + Serialize> Serialize for Hidden<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        (*self.0).serialize(serializer)
    }
}

impl<'de, T: Zeroize + Deserialize<'de>> Deserialize<'de> for Hidden<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        T::deserialize(deserializer).map(Self::new)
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
        assert!(HiddenText::new("abc".to_owned()) == HiddenText::new("abc".to_owned()));
        assert!(HiddenText::new("abc".to_owned()) != HiddenText::new("abd".to_owned()));
        assert!(HiddenText::new("abc".to_owned()) != HiddenText::new("ab".to_owned()));
        assert!(Hidden::new([1_u8; 3]) == Hidden::new([1_u8; 3]));
    }

    #[test]
    fn a_clone_holds_the_same_value() {
        let text = HiddenText::new("abc".to_owned());
        let copy = text.clone();
        assert!(copy == text);
        assert_eq!(copy.expose(), "abc");
        assert_eq!(text.as_str(), "abc");
    }

    #[test]
    fn serde_reads_and_writes_the_value_itself() {
        let text = HiddenText::new("abc".to_owned());
        assert_eq!(
            serde_json::to_string(&text).ok().as_deref(),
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
