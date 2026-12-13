//! Job, Secret and Resource names share a spelling rule. Each role needs
//! its own checked name, even when all three names have the same spelling.
//!
//! ```
//! use vibe::boundary::JobEvent;
//! use vibe::resource_name::{JobName, ResourceName, SecretName};
//!
//! fn name_event(event: &mut JobEvent, name: JobName) {
//!     event.name = name;
//! }
//! let job = JobName::new("speech").unwrap();
//! let resource = ResourceName::new("speech").unwrap();
//! let secret = SecretName::new("speech").unwrap();
//! assert_eq!(job.as_str(), resource.as_str());
//! assert_eq!(job.as_str(), secret.as_str());
//! ```
//!
//! Names from different roles cannot be assigned to each other.
//!
//! ```compile_fail,E0308
//! use vibe::resource_name::{JobName, SecretName};
//! let _: JobName = SecretName::new("speech").unwrap();
//! ```
//!
//! ```compile_fail,E0308
//! use vibe::resource_name::{JobName, ResourceName};
//! let _: JobName = ResourceName::new("speech").unwrap();
//! ```
//!
//! ```compile_fail,E0308
//! use vibe::resource_name::{SecretName, ResourceName};
//! let _: SecretName = ResourceName::new("speech").unwrap();
//! ```
//!
//! Only a Job name belongs in a Job event.
//!
//! ```compile_fail,E0308
//! use vibe::boundary::JobEvent;
//! use vibe::resource_name::SecretName;
//! fn name_event(event: &mut JobEvent, name: SecretName) {
//!     event.name = name;
//! }
//! ```
//!
//! ```compile_fail,E0308
//! use vibe::boundary::JobEvent;
//! use vibe::resource_name::ResourceName;
//! fn name_event(event: &mut JobEvent, name: ResourceName) {
//!     event.name = name;
//! }
//! ```
//!
//! Groups have their own spelling rule. The `resources` module re-exports
//! `ResourceName` and `Group`.

use crate::bounded::AtMost;
use crate::user::fits_text;
use vibe_protocol::identifier::{Identifier, NotAnIdentifier};
pub use vibe_protocol::identifier::{JobName, NotAnIdentifier as NotAResourceName};

pub(crate) const MAX_NAMES: usize = 32;
type NameList<N> = AtMost<MAX_NAMES, N>;

/// A Version's Secret or Job names, preserving order and an explicitly
/// empty list. Only an omitted field means `None`: null is not a list.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(transparent, bound(deserialize = "N: serde::Deserialize<'de> + Ord"))]
pub(crate) struct Names<N>(#[serde(deserialize_with = "declared_names")] Option<Vec<N>>);

fn declared_names<'de, N: serde::Deserialize<'de> + Ord, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<Vec<N>>, D::Error> {
    use serde::Deserialize;

    let list = NameList::<N>::deserialize(deserializer)?;
    Names::try_from(list)
        .map(|names| names.0)
        .map_err(serde::de::Error::custom)
}

impl<N> Default for Names<N> {
    fn default() -> Self {
        Self(None)
    }
}

#[derive(Debug, thiserror::Error)]
#[error("duplicate name")]
pub(crate) struct DuplicateName;

impl<N: Ord> TryFrom<NameList<N>> for Names<N> {
    type Error = DuplicateName;

    fn try_from(AtMost(names): NameList<N>) -> Result<Self, DuplicateName> {
        let mut seen = std::collections::BTreeSet::new();
        if names.iter().any(|name| !seen.insert(name)) {
            return Err(DuplicateName);
        }
        Ok(Self(Some(names)))
    }
}

impl<N: PartialEq> Names<N> {
    pub(crate) fn absent(&self) -> bool {
        self.0.is_none()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.as_ref().is_none_or(Vec::is_empty)
    }

    pub(crate) fn contains(&self, name: &N) -> bool {
        self.0
            .as_ref()
            .is_some_and(|declared| declared.contains(name))
    }
}

/// The name of a binding, never the credential it names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "String")]
pub struct SecretName(Identifier);

impl SecretName {
    pub fn new(text: &str) -> Result<Self, NotAnIdentifier> {
        Identifier::new(text).map(Self)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl TryFrom<String> for SecretName {
    type Error = NotAnIdentifier;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Identifier::try_from(text).map(Self)
    }
}

sql_name!(SecretName, SecretName::new);

/// A Resource's name. Only this namespace tolerates a damaged stored
/// identifier for listing (see [`ResourceName::from_stored`]).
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
        Identifier::check(text)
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
