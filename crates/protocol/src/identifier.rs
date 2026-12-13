//! A Job's name travels to the engine. Its spelling rule also applies to
//! Resources and Secrets, whose types stay in the program (ADR 0036).

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, thiserror::Error)]
#[error("invalid UUID")]
pub struct InvalidId;

/// Keep the original spelling. Distinct texts may parse as the same UUID
/// but name different rows or idempotency keys.
pub fn check_id(text: &str) -> Result<(), InvalidId> {
    Uuid::parse_str(text).map(|_| ()).map_err(|_| InvalidId)
}

/// The platform uses the Postgres identifier bound for all three names.
pub const IDENTIFIER_BYTES: usize = 63;

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("not 1 to 63 lower-case letters, digits and underscores, starting with a letter")]
pub struct NotAnIdentifier;

/// A checked spelling. Only the role-specific type crosses a domain boundary.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct Identifier(String);

impl Identifier {
    pub fn check(text: &str) -> Result<(), NotAnIdentifier> {
        let mut bytes = text.bytes();
        let fits = text.len() <= IDENTIFIER_BYTES
            && bytes.next().is_some_and(|b| b.is_ascii_lowercase())
            && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if fits { Ok(()) } else { Err(NotAnIdentifier) }
    }

    pub fn new(text: &str) -> Result<Self, NotAnIdentifier> {
        Self::check(text)?;
        Ok(Self(text.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Identifier {
    type Error = NotAnIdentifier;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Self::check(&text)?;
        Ok(Self(text))
    }
}

/// A Job declared by a Version, encoded as a single string in a Job event.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct JobName(Identifier);

impl TryFrom<String> for JobName {
    type Error = NotAnIdentifier;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        Identifier::try_from(text).map(Self)
    }
}

impl JobName {
    pub fn new(text: &str) -> Result<Self, NotAnIdentifier> {
        Identifier::new(text).map(Self)
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }
}

impl std::fmt::Display for JobName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[cfg(feature = "sql")]
sql_name!(JobName, JobName::new);
