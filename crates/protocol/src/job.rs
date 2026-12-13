//! What identifies an occurrence and its attempt across the engine boundary.

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::identifier::{InvalidId, check_id};

#[derive(Clone, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct RunId(String);

impl From<Uuid> for RunId {
    fn from(id: Uuid) -> Self {
        Self(id.to_string())
    }
}

impl TryFrom<String> for RunId {
    type Error = InvalidId;

    fn try_from(text: String) -> Result<Self, InvalidId> {
        check_id(&text)?;
        Ok(Self(text))
    }
}

impl RunId {
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug, thiserror::Error)]
#[error("invalid Job attempt number")]
pub struct InvalidAttempt;

#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "i32")]
pub struct AttemptNumber(i32);

impl TryFrom<i32> for AttemptNumber {
    type Error = InvalidAttempt;

    fn try_from(number: i32) -> Result<Self, InvalidAttempt> {
        match number {
            1..=3 => Ok(Self(number)),
            _ => Err(InvalidAttempt),
        }
    }
}

impl AttemptNumber {
    pub const FIRST: Self = Self(1);

    #[must_use]
    pub fn next(self) -> Option<Self> {
        Self::try_from(self.0 + 1).ok()
    }

    #[must_use]
    pub fn number(self) -> i32 {
        self.0
    }
}
