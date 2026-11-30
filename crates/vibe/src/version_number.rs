//! A Version's number: a positive whole number, the first Version of an
//! Application being 1 and each next one the number after the last. One
//! type, made by [`VersionNumber::new`] (the one rule), so that a Version
//! that is 0 cannot be named and `go_back(from, to)` cannot be called with
//! its two numbers the wrong way round (ADR 0036).

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A Version's number. Never 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VersionNumber(u64);

/// A number that is no Version's: 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a Version's number is a positive whole number")]
pub struct NotAVersionNumber;

impl VersionNumber {
    /// The first Version's number.
    pub const FIRST: Self = Self(1);

    /// The number the runner holds as a `u64` (`InFlight.version`, until it is
    /// retyped after #100): the number of a stored Version, so never 0. A 0
    /// could only be a runner defect and reads as the first Version, so
    /// that a record of the operation is still written.
    #[must_use]
    pub fn running(number: u64) -> Self {
        Self::new(number).unwrap_or(Self::FIRST)
    }

    /// The number `number`, when it is positive.
    pub const fn new(number: u64) -> Result<Self, NotAVersionNumber> {
        if number == 0 {
            Err(NotAVersionNumber)
        } else {
            Ok(Self(number))
        }
    }

    /// The number, for the edge (a column, a path, a wire).
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// The Version before this one: `None` for the first.
    #[must_use]
    pub fn previous(self) -> Option<Self> {
        Self::new(self.0.saturating_sub(1)).ok()
    }
}

impl std::fmt::Display for VersionNumber {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.0.fmt(f)
    }
}

impl Serialize for VersionNumber {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(self.0)
    }
}

impl<'de> Deserialize<'de> for VersionNumber {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Self::new(u64::deserialize(deserializer)?).map_err(serde::de::Error::custom)
    }
}

/// Which Version an Application goes back from and to: named, so that the
/// two numbers cannot be swapped in a call. `to` is `None` when there is no
/// Version before `from` (it is the first).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GoBack {
    pub from: VersionNumber,
    pub to: Option<VersionNumber>,
}

#[cfg(test)]
mod tests {
    use super::{GoBack, NotAVersionNumber, VersionNumber};

    #[test]
    fn a_version_number_is_a_positive_whole_number() {
        for number in [1, 2, 42, u64::MAX] {
            assert_eq!(
                VersionNumber::new(number).map(VersionNumber::get),
                Ok(number)
            );
        }
        assert_eq!(VersionNumber::new(0), Err(NotAVersionNumber));
    }

    #[test]
    fn the_version_before_a_version_is_the_one_below_and_the_first_has_none() {
        let first = VersionNumber::new(1).expect("1");
        let third = VersionNumber::new(3).expect("3");
        assert_eq!(first.previous(), None);
        assert_eq!(third.previous().map(VersionNumber::get), Some(2));
        let back = GoBack {
            from: third,
            to: third.previous(),
        };
        assert!(back.to < Some(back.from));
    }

    #[test]
    fn serde_takes_the_same_rule() {
        assert_eq!(
            serde_json::to_string(&VersionNumber::new(7).expect("7"))
                .ok()
                .as_deref(),
            Some("7")
        );
        assert_eq!(
            serde_json::from_str::<VersionNumber>("7")
                .ok()
                .map(VersionNumber::get),
            Some(7)
        );
        for text in ["0", "-1", "1.5", "\"1\"", "null"] {
            assert!(
                serde_json::from_str::<VersionNumber>(text).is_err(),
                "{text}"
            );
        }
    }
}
