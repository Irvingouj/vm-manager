//! The people the tests act as, in one place.
//!
//! A person here is a name and nothing more: [`alice`] is `alice` in no
//! Group. A test that needs a person in Groups says so where it makes the
//! request, with [`User::in_groups`]: `alice().in_groups(&["staff"])`, so
//! that what a request is made as is read at the request, not in a function
//! of the same name that holds other Groups in each file.
//!
//! Two people are not a name but an identity the platform knows:
//! [`installer`], who installs the fixture Applications, and
//! [`administrator`], a member of the administrators' Group (and
//! [`second_administrator`] and [`other_administrator`], two more).
//!
//! A test that makes people from a parameter (a loop's number, a generated
//! name) builds them with [`User::new`] where it needs them; a function
//! whose body is a hand-written person belongs here
//! (`blackbox/tests/structure_rig.rs`).

use crate::http::User;
use crate::scenario::ADMINISTRATORS;
use crate::vm::INSTALLER;

/// `alice`, in no Group.
pub fn alice() -> User {
    User::new("alice")
}

/// `ann`, in no Group.
pub fn ann() -> User {
    User::new("ann")
}

/// `bea`, in no Group.
pub fn bea() -> User {
    User::new("bea")
}

/// `bob`, in no Group.
pub fn bob() -> User {
    User::new("bob")
}

/// `carol`, in no Group.
pub fn carol() -> User {
    User::new("carol")
}

/// `dana`, in no Group.
pub fn dana() -> User {
    User::new("dana")
}

/// `dave`, in no Group.
pub fn dave() -> User {
    User::new("dave")
}

/// `erin`, in no Group.
pub fn erin() -> User {
    User::new("erin")
}

/// `eve`, in no Group.
pub fn eve() -> User {
    User::new("eve")
}

/// `mallory`, in no Group.
pub fn mallory() -> User {
    User::new("mallory")
}

/// `nobody`, in no Group.
pub fn nobody() -> User {
    User::new("nobody")
}

/// `nora`, in no Group.
pub fn nora() -> User {
    User::new("nora")
}

/// `rita`, in no Group.
pub fn rita() -> User {
    User::new("rita")
}

/// `visitor`, in no Group.
pub fn visitor() -> User {
    User::new("visitor")
}

/// `walt`, in no Group.
pub fn walt() -> User {
    User::new("walt")
}

/// `wanda`, in no Group.
pub fn wanda() -> User {
    User::new("wanda")
}

/// `wendy`, in no Group.
pub fn wendy() -> User {
    User::new("wendy")
}

/// `wren`, in no Group.
pub fn wren() -> User {
    User::new("wren")
}

/// The User who installs the fixture Applications ([`INSTALLER`]), in no
/// Group.
pub fn installer() -> User {
    User::new(INSTALLER)
}

/// A Platform administrator: `it-admin`, in [`ADMINISTRATORS`].
pub fn administrator() -> User {
    User::new("it-admin").in_groups(&[ADMINISTRATORS])
}

/// A second Platform administrator: `it-admin-2`, in [`ADMINISTRATORS`].
pub fn second_administrator() -> User {
    User::new("it-admin-2").in_groups(&[ADMINISTRATORS])
}

/// Another Platform administrator, as the tests of who granted what name
/// them: `other-admin`, in [`ADMINISTRATORS`].
pub fn other_administrator() -> User {
    User::new("other-admin").in_groups(&[ADMINISTRATORS])
}
