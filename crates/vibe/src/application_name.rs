//! An Application's name: its subdomain (ADR 0011), and the one rule of it
//! (ADR 0036). It lives apart from `registry` so that the modules before the
//! registry (`own_db`, `gateway`) can hold the type.

use serde::{Deserialize, Serialize};

use crate::origin::RESERVED_NAMES;

/// Why a name cannot be an Application's.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum NameProblem {
    /// Not a lower-case DNS label of 1 to 63 characters, or `xn--...`.
    #[error("not a lower-case DNS label of 1 to 63 characters, and not xn--")]
    Invalid,
    /// One of [`RESERVED_NAMES`].
    #[error("one of the platform's own names")]
    Reserved,
}

/// Whether `label` is a lower-case DNS label: 1 to 63 lower-case letters,
/// digits and hyphens, not starting or ending with a hyphen.
pub fn is_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// An Application's name: its subdomain (ADR 0011), a lower-case DNS label,
/// not punycode (`xn--`, which could decode to a look-alike). The field is
/// private: a value of this type is a name that passed [`ApplicationName::shaped`]
/// (a name of something that is there, which may be one of the platform's own)
/// or [`ApplicationName::new`] (a name an Application may be given: not one
/// of the platform's own either). The rule is written once, here.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct ApplicationName(String);

impl ApplicationName {
    /// A name an Application may be created with: shaped, and not one of
    /// the platform's own ([`RESERVED_NAMES`]).
    pub fn new(text: &str) -> Result<Self, NameProblem> {
        Self::check(text)?;
        Ok(Self(text.to_owned()))
    }

    /// Whether `text` is a name [`ApplicationName::new`] takes, without
    /// making one (no allocation): for a test that keeps no proof.
    pub fn check(text: &str) -> Result<(), NameProblem> {
        Self::check_shaped(text)?;
        if RESERVED_NAMES.contains(&text) {
            Err(NameProblem::Reserved)
        } else {
            Ok(())
        }
    }

    /// [`ApplicationName::shaped`]'s test, without making one.
    pub fn check_shaped(text: &str) -> Result<(), NameProblem> {
        if is_dns_label(text) && !text.starts_with("xn--") {
            Ok(())
        } else {
            Err(NameProblem::Invalid)
        }
    }

    /// A name with the shape of an Application's, which may be one of the
    /// platform's own: what a lookup or a filter names.
    pub fn shaped(text: &str) -> Result<Self, NameProblem> {
        Self::check_shaped(text)?;
        Ok(Self(text.to_owned()))
    }

    /// Whether it is one of the platform's own names.
    #[must_use]
    pub fn is_reserved(&self) -> bool {
        RESERVED_NAMES.contains(&self.0.as_str())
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

impl AsRef<str> for ApplicationName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ApplicationName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

sql_name!(ApplicationName, ApplicationName::shaped);

#[cfg(test)]
impl From<&str> for ApplicationName {
    fn from(text: &str) -> Self {
        Self::shaped(text).expect("a test Application name is a name")
    }
}

impl TryFrom<String> for ApplicationName {
    type Error = NameProblem;

    fn try_from(text: String) -> Result<Self, NameProblem> {
        Self::new(&text)
    }
}

impl<'de> Deserialize<'de> for ApplicationName {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Self::new(&text).map_err(serde::de::Error::custom)
    }
}
