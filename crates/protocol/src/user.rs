//! A User's id: who a request belongs to, as the program and an engine
//! process both name them.

use serde::{Deserialize, Serialize};

/// The most bytes a User's id, a Group's name and the other short texts that
/// people name (an owner, a contact, a client id) have.
pub const MAX_NAME_BYTES: usize = 256;

/// Whether `text` is 1 to `max` bytes with no control character: the one
/// rule of a short text a person gives (a User's id, a Group's name, a
/// client id, an owner).
#[must_use]
pub fn fits_text(text: &str, max: usize) -> bool {
    !text.is_empty() && text.len() <= max && !text.chars().any(char::is_control)
}

/// A User's id: what the identity provider calls them (an OIDC `sub`, the
/// stand-in's header), 1 to [`MAX_NAME_BYTES`] bytes with no control
/// character. Made only by [`UserId::new`], so a text that is not one never
/// reaches a record. Written as its text (no copy) and read through
/// [`UserId::from_owned`].
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct UserId(String);

/// A text that is no User's id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a user id is 1 to {MAX_NAME_BYTES} bytes without a control character")]
pub struct NotAUserId;

impl UserId {
    /// `text` as a User's id, when it is one.
    pub fn new(text: &str) -> Result<Self, NotAUserId> {
        Self::from_owned(text.to_owned())
    }

    /// `text` as a User's id, without a copy.
    pub fn from_owned(text: String) -> Result<Self, NotAUserId> {
        if fits_text(&text, MAX_NAME_BYTES) {
            Ok(Self(text))
        } else {
            Err(NotAUserId)
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

/// For the tests of the modules that need a User: a text that is one.
#[cfg(any(test, feature = "testing"))]
impl From<&str> for UserId {
    #[expect(
        clippy::expect_used,
        reason = "for the tests of the crates that depend on this one (the feature `testing`): a text a test gives as a name is one"
    )]
    fn from(text: &str) -> Self {
        Self::new(text).expect("a test user id is a user id")
    }
}

#[cfg(any(test, feature = "testing"))]
impl PartialEq<&str> for UserId {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl AsRef<str> for UserId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// A set keyed by `UserId` is looked up by the text a caller holds (`Hash`
/// and `Eq` are those of the text).
impl std::borrow::Borrow<str> for UserId {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for UserId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for UserId {
    type Error = NotAUserId;

    fn try_from(text: String) -> Result<Self, NotAUserId> {
        Self::from_owned(text)
    }
}

#[cfg(test)]
mod tests {
    use super::{NotAUserId, UserId, fits_text};

    #[test]
    fn a_user_id_is_1_to_256_bytes_without_a_control_character() {
        let longest = "u".repeat(256);
        for text in [
            "a",
            "ada@example.test",
            "00000000-0000-0000-0000-000000000000",
            "名前",
            &longest,
        ] {
            assert_eq!(
                UserId::new(text).map(UserId::into_string),
                Ok(text.to_owned()),
                "{text}"
            );
        }
        let too_long = "u".repeat(257);
        for text in ["", "a\nb", "a\u{0}", "\t", "\u{7f}", &too_long] {
            assert_eq!(UserId::new(text), Err(NotAUserId), "{text:?}");
        }
        // The rule is the one every short text a person names has.
        for text in ["a", "", "a\n", &longest, &too_long] {
            assert_eq!(UserId::new(text).is_ok(), fits_text(text, 256), "{text:?}");
        }
    }

    #[test]
    fn serde_takes_the_rule_of_a_user_id() {
        assert_eq!(
            serde_json::to_string(&UserId::from("ada")).ok().as_deref(),
            Some("\"ada\"")
        );
        assert_eq!(
            serde_json::from_str::<UserId>("\"ada\"")
                .ok()
                .map(UserId::into_string)
                .as_deref(),
            Some("ada")
        );
        for text in ["\"\"", "\"a\\nb\"", "1", "null"] {
            assert!(serde_json::from_str::<UserId>(text).is_err(), "{text}");
        }
    }
}
