//! Recurring Jobs use a positive duration in whole seconds. The database,
//! command line and JSON all keep the same integer representation.

use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::calendar::Interval;

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(try_from = "i32", into = "u64")]
pub(crate) struct Every(Duration);

#[derive(Debug, thiserror::Error)]
#[error("give a whole number of seconds between 1 and 31536000")]
pub(crate) struct BadInterval;

impl TryFrom<i32> for Every {
    type Error = BadInterval;

    fn try_from(value: i32) -> Result<Self, BadInterval> {
        let value = u64::try_from(value).map_err(|_| BadInterval)?;
        if !(1..=31_536_000).contains(&value) {
            return Err(BadInterval);
        }
        Ok(Self(Duration::from_secs(value)))
    }
}

impl From<Every> for u64 {
    fn from(every: Every) -> Self {
        every.0.as_secs()
    }
}

impl Every {
    pub(crate) fn parse(text: &str) -> Result<Self, BadInterval> {
        Self::try_from(text.parse::<i32>().map_err(|_| BadInterval)?)
    }

    pub(super) fn interval(self) -> Interval {
        Interval(self.0)
    }

    pub(super) fn stored(self) -> Result<i32, BadInterval> {
        i32::try_from(u64::from(self)).map_err(|_| BadInterval)
    }

    pub(super) fn optional(value: Option<i32>) -> Result<Option<Self>, BadInterval> {
        value.map(Self::try_from).transpose()
    }

    // A submission can omit the interval but cannot send null. A
    // one-off Job's metadata, on the other hand, always includes null.
    pub(super) fn specified<'de, D: serde::Deserializer<'de>>(
        d: D,
    ) -> Result<Option<Self>, D::Error> {
        Self::deserialize(d).map(Some)
    }

    pub(super) fn listed<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<Self>, D::Error> {
        Option::<Self>::deserialize(d)
    }
}
