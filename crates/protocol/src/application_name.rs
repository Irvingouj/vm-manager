//! An Application's name: its subdomain (ADR 0011), and the one rule of it
//! (ADR 0036). It lives apart from `registry` so that the modules before the
//! registry (`own_db`, `gateway`) can hold the type.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// The name under the domain where the platform's API is.
pub const API_NAME: &str = "api";

/// The name of the sign-in address under the domain.
pub const AUTH_NAME: &str = "auth";

/// The name under the domain where the Dashboard is.
pub const DASHBOARD_NAME: &str = "dashboard";

/// Names that are the platform's own and can never be an Application's (the
/// one place that says them; `origin` re-exports them):
/// its three addresses, and three kept for what may come.
pub const RESERVED_NAMES: [&str; 6] = [API_NAME, AUTH_NAME, DASHBOARD_NAME, "git", "admin", "www"];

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
///
/// The text is shared: a request in flight, the registry's serving entry and
/// every bound keyed by Application hold the same one, so `clone` is an
/// `Arc`'s (a count raised, no copy). It reads as the text it holds
/// (`Deref<Target = str>`, `Borrow<str>` for a map keyed by it).
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct ApplicationName(Arc<str>);

impl ApplicationName {
    /// A name an Application may be created with: shaped, and not one of
    /// the platform's own ([`RESERVED_NAMES`]).
    pub fn new(text: &str) -> Result<Self, NameProblem> {
        Self::check(text)?;
        Ok(Self(Arc::from(text)))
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
        Ok(Self(Arc::from(text)))
    }

    /// Whether it is one of the platform's own names.
    #[must_use]
    pub fn is_reserved(&self) -> bool {
        RESERVED_NAMES.contains(&&*self.0)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The text, owned (a copy: the text is shared).
    #[must_use]
    pub fn into_string(self) -> String {
        String::from(&*self.0)
    }
}

impl AsRef<str> for ApplicationName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl std::ops::Deref for ApplicationName {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

/// A map keyed by `ApplicationName` is looked up by the text a caller holds
/// (`Hash` and `Eq` are those of the text).
impl std::borrow::Borrow<str> for ApplicationName {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ApplicationName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

#[cfg(feature = "sql")]
sql_name!(ApplicationName, ApplicationName::shaped);

/// Reads a member with [`ApplicationName::shaped`]'s rule, for a name of
/// something that is there and may be one of the platform's own: an
/// Application of the registry as a view lists it (the registry loads its
/// rows with `shaped`), the local run's own Application (the tool takes a
/// project's name with `shaped`). `#[serde(deserialize_with =
/// "crate::application_name::shaped_member")]`; the type's own `Deserialize`
/// is [`ApplicationName::new`]'s.
pub fn shaped_member<'de, D>(deserializer: D) -> Result<ApplicationName, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let text = String::deserialize(deserializer)?;
    ApplicationName::shaped(&text).map_err(serde::de::Error::custom)
}

#[cfg(any(test, feature = "testing"))]
impl From<&str> for ApplicationName {
    #[expect(
        clippy::expect_used,
        reason = "for the tests of the crates that depend on this one (the feature `testing`): a text a test gives as a name is one"
    )]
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
