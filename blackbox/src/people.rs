//! The people the tests act as, in one place.
//!
//! A person here is a name and nothing more: [`alice`] is `alice` in no
//! Group. A test that needs a person in Groups says so where it makes the
//! request, with [`User::in_groups`]: `alice().in_groups(&["staff"])`, so
//! that what a request is made as is read at the request, not in a function
//! of the same name that holds other Groups in each file.
//!
//! Some people are not only a name but an identity the platform or the rig
//! knows: [`installer`], who installs the fixture Applications,
//! [`outsider`], the test User a new project's local run has, and
//! [`administrator`], a member of the administrators' Group (and
//! [`second_administrator`] and [`other_administrator`], two more).
//!
//! A test that makes people from a parameter (a loop's number, a generated
//! name) builds them with [`User::new`] where it needs them, and so does a
//! test whose subject is the text of an id (capitals, spaces, markup,
//! letters outside ASCII); a person written by hand, in a function or
//! inline, belongs here (`blackbox/tests/structure_rig.rs`).

use std::collections::BTreeSet;

use crate::http::User;
use crate::local::OUTSIDER;
use crate::scenario::ADMINISTRATORS;
use crate::vm::INSTALLER;

/// `abe`, in no Group.
pub fn abe() -> User {
    User::new("abe")
}

/// `ada`, in no Group.
pub fn ada() -> User {
    User::new("ada")
}

/// `admin`, in no Group (a name, not a Platform administrator: see
/// [`administrator`]).
pub fn admin() -> User {
    User::new("admin")
}

/// `alice`, in no Group.
pub fn alice() -> User {
    User::new("alice")
}

/// `ana`, in no Group.
pub fn ana() -> User {
    User::new("ana")
}

/// `ann`, in no Group.
pub fn ann() -> User {
    User::new("ann")
}

/// `bea`, in no Group.
pub fn bea() -> User {
    User::new("bea")
}

/// `ben`, in no Group.
pub fn ben() -> User {
    User::new("ben")
}

/// `bob`, in no Group.
pub fn bob() -> User {
    User::new("bob")
}

/// `boss`, in no Group.
pub fn boss() -> User {
    User::new("boss")
}

/// `both`, in no Group.
pub fn both() -> User {
    User::new("both")
}

/// `carl`, in no Group.
pub fn carl() -> User {
    User::new("carl")
}

/// `carol`, in no Group.
pub fn carol() -> User {
    User::new("carol")
}

/// `case`, in no Group.
pub fn case() -> User {
    User::new("case")
}

/// `cat`, in no Group.
pub fn cat() -> User {
    User::new("cat")
}

/// `crew-user`, in no Group.
pub fn crew_user() -> User {
    User::new("crew-user")
}

/// `dan`, in no Group.
pub fn dan() -> User {
    User::new("dan")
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

/// `fin`, in no Group.
pub fn fin() -> User {
    User::new("fin")
}

/// `flyer`, in no Group.
pub fn flyer() -> User {
    User::new("flyer")
}

/// `frank`, in no Group.
pub fn frank() -> User {
    User::new("frank")
}

/// `ian`, in no Group.
pub fn ian() -> User {
    User::new("ian")
}

/// `kept`, in no Group.
pub fn kept() -> User {
    User::new("kept")
}

/// `lena`, in no Group.
pub fn lena() -> User {
    User::new("lena")
}

/// `mallory`, in no Group.
pub fn mallory() -> User {
    User::new("mallory")
}

/// `meanwhile-new`, in no Group.
pub fn meanwhile_new() -> User {
    User::new("meanwhile-new")
}

/// `member-api`, in no Group.
pub fn member_api() -> User {
    User::new("member-api")
}

/// `never-signed-in`, in no Group.
pub fn never_signed_in() -> User {
    User::new("never-signed-in")
}

/// `nina`, in no Group.
pub fn nina() -> User {
    User::new("nina")
}

/// `nobody`, in no Group.
pub fn nobody() -> User {
    User::new("nobody")
}

/// `nogroups`, in no Group.
pub fn nogroups() -> User {
    User::new("nogroups")
}

/// `nora`, in no Group.
pub fn nora() -> User {
    User::new("nora")
}

/// `olga`, in no Group.
pub fn olga() -> User {
    User::new("olga")
}

/// `ops-admin`, in no Group.
pub fn ops_admin() -> User {
    User::new("ops-admin")
}

/// `oscar`, in no Group.
pub fn oscar() -> User {
    User::new("oscar")
}

/// `owner`, in no Group.
pub fn owner() -> User {
    User::new("owner")
}

/// `pager`, in no Group.
pub fn pager() -> User {
    User::new("pager")
}

/// `puller`, in no Group.
pub fn puller() -> User {
    User::new("puller")
}

/// `raised`, in no Group.
pub fn raised() -> User {
    User::new("raised")
}

/// `rena`, in no Group.
pub fn rena() -> User {
    User::new("rena")
}

/// `rex`, in no Group.
pub fn rex() -> User {
    User::new("rex")
}

/// `rita`, in no Group.
pub fn rita() -> User {
    User::new("rita")
}

/// `runner`, in no Group.
pub fn runner() -> User {
    User::new("runner")
}

/// `ruth`, in no Group.
pub fn ruth() -> User {
    User::new("ruth")
}

/// `sam`, in no Group.
pub fn sam() -> User {
    User::new("sam")
}

/// `solo`, in no Group.
pub fn solo() -> User {
    User::new("solo")
}

/// `someone`, in no Group.
pub fn someone() -> User {
    User::new("someone")
}

/// `stranger`, in no Group.
pub fn stranger() -> User {
    User::new("stranger")
}

/// `trent`, in no Group.
pub fn trent() -> User {
    User::new("trent")
}

/// `u2`, in no Group.
pub fn u2() -> User {
    User::new("u2")
}

/// `u4`, in no Group.
pub fn u4() -> User {
    User::new("u4")
}

/// `vera`, in no Group.
pub fn vera() -> User {
    User::new("vera")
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

/// `wes`, in no Group.
pub fn wes() -> User {
    User::new("wes")
}

/// `wil`, in no Group.
pub fn wil() -> User {
    User::new("wil")
}

/// `will`, in no Group.
pub fn will() -> User {
    User::new("will")
}

/// `wren`, in no Group.
pub fn wren() -> User {
    User::new("wren")
}

/// `wyn`, in no Group.
pub fn wyn() -> User {
    User::new("wyn")
}

/// `x`, in no Group.
pub fn x() -> User {
    User::new("x")
}

/// `zed`, in no Group.
pub fn zed() -> User {
    User::new("zed")
}

/// The User who installs the fixture Applications ([`INSTALLER`]), in no
/// Group.
pub fn installer() -> User {
    User::new(INSTALLER)
}

/// The test User a new project's local run has ([`OUTSIDER`]), in no
/// Group.
pub fn outsider() -> User {
    User::new(OUTSIDER)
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

/// The Groups a request is made with as `user`, as a set: what the program
/// says a person is in, compared without order.
pub fn groups_of(user: &User) -> BTreeSet<String> {
    user.groups.iter().cloned().collect()
}
