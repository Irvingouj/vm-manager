//! A Resource's name and a Group's name, each with its one rule (ADR 0036).
//! They live apart from `resources` so that the modules before it (`storage`,
//! `structure`) can hold the types; `resources` re-exports them.

use crate::bounded::AtMost;
use crate::user::fits_text;

pub(crate) const MAX_NAMES: usize = 32;
type NameList = AtMost<MAX_NAMES, ResourceName>;

/// A Version's Secret or Job names, preserving order and an explicitly
/// empty list. Only an omitted field means `None`: null is not a list.
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "NameList")]
pub(crate) struct Names(Option<Vec<ResourceName>>);

#[derive(Debug, thiserror::Error)]
#[error("duplicate name")]
pub(crate) struct DuplicateName;

impl TryFrom<NameList> for Names {
    type Error = DuplicateName;

    fn try_from(AtMost(names): NameList) -> Result<Self, DuplicateName> {
        let mut seen = std::collections::BTreeSet::new();
        if names.iter().any(|name| !seen.insert(name)) {
            return Err(DuplicateName);
        }
        Ok(Self(Some(names)))
    }
}

impl Names {
    pub(crate) fn absent(&self) -> bool {
        self.0.is_none()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.as_ref().is_none_or(Vec::is_empty)
    }

    pub(crate) fn contains(&self, name: &ResourceName) -> bool {
        self.0
            .as_ref()
            .is_some_and(|declared| declared.contains(name))
    }
}

/// A text that is no Resource's name.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("not 1 to 63 lower-case letters, digits and underscores, starting with a letter")]
pub struct NotAResourceName;

/// A Resource's name: 1 to 63 lower-case letters, digits and underscores,
/// starting with a letter. The field is private, so a value of this type is
/// a name that passed [`ResourceName::new`], the one place the rule is
/// written.
#[derive(
    Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(try_from = "String")]
pub struct ResourceName(String);

impl ResourceName {
    pub fn new(text: &str) -> Result<Self, NotAResourceName> {
        Self::check(text)?;
        Ok(Self(text.to_owned()))
    }

    /// Whether `text` is a Resource's name, without making one (no
    /// allocation): for a test that keeps no proof.
    pub fn check(text: &str) -> Result<(), NotAResourceName> {
        let mut bytes = text.bytes();
        let fits = bytes.next().is_some_and(|b| b.is_ascii_lowercase())
            && text.len() <= crate::platform_db::IDENTIFIER_BYTES
            && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if fits { Ok(()) } else { Err(NotAResourceName) }
    }

    /// The name a stored row holds, as written. A row whose name breaks the
    /// rule can only be made by editing the database by hand (every write of
    /// the program makes a `ResourceName` by [`ResourceName::new`]); it is
    /// loaded and listed as it was before the types (ADR 0036), and is
    /// reached by no request: every request path makes a `ResourceName` of
    /// the text it was sent, with the rule, and no valid name equals it.
    /// Only the readers of stored rows call this.
    #[must_use]
    pub(crate) fn from_stored(text: String) -> Self {
        Self(text)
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

impl std::fmt::Display for ResourceName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

sql_name!(ResourceName, ResourceName::new);

impl AsRef<str> for ResourceName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// A map keyed by `ResourceName` is looked up by the text a caller holds
/// (`Hash` and `Ord` are those of the text).
impl std::borrow::Borrow<str> for ResourceName {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ResourceName {
    type Error = NotAResourceName;

    fn try_from(text: String) -> Result<Self, NotAResourceName> {
        Self::check(&text)?;
        Ok(Self(text))
    }
}

/// A text that is no Group's name.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("not 1 to 256 bytes of UTF-8 without a control character")]
pub struct NotAGroup;

/// A Group's name, as a Grant holds it: 1 to 256 bytes, no control character.
/// A Group's name, as a Grant holds it: 1 to 256 bytes, no control character.
/// The field is private; [`Group::new`] is the one place the rule is
/// written.
#[derive(
    Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
#[serde(try_from = "String")]
pub struct Group(String);

impl Group {
    /// Whether the provider put `user` in this Group, the one a Grant or a
    /// list names: the one place a Group is compared with a provider's
    /// claim (`user::ProviderGroup`).
    pub fn includes(&self, user: &crate::user::User) -> bool {
        // A Group that breaks the rule (a stored grant edited by hand) is in
        // nobody's Groups.
        Self::check(self.as_str()).is_ok() && user.groups.iter().any(|g| g == self.as_str())
    }

    pub fn new(text: &str) -> Result<Self, NotAGroup> {
        Self::check(text)?;
        Ok(Self(text.to_owned()))
    }

    /// Whether `text` is a Group, without making one (no allocation).
    pub fn check(text: &str) -> Result<(), NotAGroup> {
        if fits_text(text, 256) {
            Ok(())
        } else {
            Err(NotAGroup)
        }
    }

    /// The Group a stored grant holds, as written. As for
    /// [`ResourceName::from_stored`], a row that breaks the rule is only
    /// made by hand; it is listed as written and [`Group::includes`]
    /// matches it to nobody. Only the readers of stored rows call this.
    #[must_use]
    pub(crate) fn from_stored(text: String) -> Self {
        Self(text)
    }

    /// The Group of a text already owned (what a path's decoding made).
    pub fn from_owned(text: String) -> Result<Self, NotAGroup> {
        Self::check(&text)?;
        Ok(Self(text))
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

impl std::fmt::Display for Group {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

sql_name!(Group, Group::new);

impl AsRef<str> for Group {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// A map keyed by `Group` is looked up by the text a caller holds (`Hash`
/// and `Ord` are those of the text).
impl std::borrow::Borrow<str> for Group {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Group {
    type Error = NotAGroup;

    fn try_from(text: String) -> Result<Self, NotAGroup> {
        Self::from_owned(text)
    }
}

#[cfg(test)]
impl From<&str> for ResourceName {
    fn from(text: &str) -> Self {
        Self::new(text).expect("a test Resource name is a name")
    }
}

#[cfg(test)]
impl From<&str> for Group {
    fn from(text: &str) -> Self {
        Self::new(text).expect("a test Group is a Group")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resource_names_are_lower_case_letters_digits_and_underscores_from_a_letter() {
        let longest = format!("a{}", "b".repeat(62));
        for name in ["a", "devops", "x9_", "a_1_b", longest.as_str()] {
            assert_eq!(
                ResourceName::new(name).map(ResourceName::into_string),
                Ok(name.to_owned()),
                "{name}"
            );
        }
        let too_long = format!("a{}", "b".repeat(63));
        for name in [
            "",
            "Devops",
            "1a",
            "_a",
            "dev-ops",
            "dev ops",
            "dévops",
            too_long.as_str(),
        ] {
            assert_eq!(ResourceName::new(name), Err(NotAResourceName), "{name}");
        }
    }

    /// The rule of a Group, as `is_group` had it before the Group became a
    /// type.
    #[test]
    fn a_group_is_one_to_256_bytes_without_a_control_character() {
        let longest = "g".repeat(256);
        for name in ["a", "devs", "ops team", "dévs", "a-b/c", longest.as_str()] {
            assert_eq!(
                Group::new(name).map(Group::into_string),
                Ok(name.to_owned()),
                "{name}"
            );
        }
        let too_long = "g".repeat(257);
        for name in ["", "a\nb", "a\u{7}", "\t", too_long.as_str()] {
            assert_eq!(Group::new(name), Err(NotAGroup), "{name:?}");
            assert_eq!(
                Group::from_owned(name.to_owned()),
                Err(NotAGroup),
                "{name:?}"
            );
        }
    }
}
