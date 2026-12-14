//! A go-back must check the order of the two Versions.
//!
//! ```
//! use vibe::version_number::{GoBack, VersionNumber};
//!
//! fn checked(from: VersionNumber, to: Option<VersionNumber>) {
//!     let _ = GoBack::new(from, to);
//! }
//! ```
//!
//! A caller cannot bypass that check and target the serving Version itself.
//!
//! ```compile_fail,E0451
//! use vibe::version_number::{GoBack, VersionNumber};
//!
//! fn unchecked(from: VersionNumber) {
//!     let _ = GoBack { from, to: Some(from) };
//! }
//! ```

//! A Version's number: a positive whole number, the first Version of an
//! Application being 1 and each next one the number after the last. One
//! type, made by [`VersionNumber::new`] (the one rule), so that a Version
//! that is 0 cannot be named and `go_back(from, to)` cannot be called with
//! its two numbers the wrong way round (ADR 0036).

use serde::{Deserialize, Serialize};

/// A Version's number. Never 0; read and written as the whole number it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "u64")]
pub struct VersionNumber(u64);

/// A number that is no Version's: 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a Version's number is a positive whole number")]
pub struct NotAVersionNumber;

impl VersionNumber {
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

impl TryFrom<u64> for VersionNumber {
    type Error = NotAVersionNumber;

    fn try_from(number: u64) -> Result<Self, NotAVersionNumber> {
        Self::new(number)
    }
}

/// Which Version an Application goes back from and to: named, so that the
/// two numbers cannot be swapped in a call. `to` is `None` when there is no
/// Version before `from` (it is the first).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GoBack {
    from: VersionNumber,
    to: Option<VersionNumber>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("Version {0} is not earlier than the serving Version")]
pub struct NotEarlier(pub VersionNumber);

impl GoBack {
    /// A request without a target can still name the first Version as
    /// its source. The registry must compare it to what serves before
    /// reporting that there is no previous Version.
    pub fn new(from: VersionNumber, target: Option<VersionNumber>) -> Result<Self, NotEarlier> {
        let to = match target {
            Some(to) if to >= from => return Err(NotEarlier(to)),
            Some(to) => Some(to),
            None => from.previous(),
        };
        Ok(Self { from, to })
    }

    #[must_use]
    pub const fn from(self) -> VersionNumber {
        self.from
    }

    #[must_use]
    pub const fn to(self) -> Option<VersionNumber> {
        self.to
    }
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
