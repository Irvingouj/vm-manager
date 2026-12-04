//! The User a request belongs to.

use serde::Serialize;

pub use vibe_protocol::user::{MAX_NAME_BYTES, NotAUserId, UserId, fits_text};

/// A Group as the identity provider sent it (a claim of a sign-in, or what a
/// stand-in names): any text, with no rule of ours. It is not a `Group`
/// (`resource_name::Group`), the name a Grant holds, and the two meet in one
/// place, `Group::includes`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ProviderGroup<'a>(std::borrow::Cow<'a, str>);

impl<'a> ProviderGroup<'a> {
    /// A Group named by text held elsewhere: no copy, for a comparison.
    #[must_use]
    pub fn borrowed(text: &'a str) -> Self {
        Self(std::borrow::Cow::Borrowed(text))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl ProviderGroup<'static> {
    /// The Groups of a list of the provider's texts.
    #[must_use]
    pub fn all(texts: Vec<String>) -> Vec<Self> {
        texts
            .into_iter()
            .map(|text| Self(std::borrow::Cow::Owned(text)))
            .collect()
    }
}

impl From<String> for ProviderGroup<'static> {
    fn from(text: String) -> Self {
        Self(std::borrow::Cow::Owned(text))
    }
}

impl From<&str> for ProviderGroup<'static> {
    fn from(text: &str) -> Self {
        Self(std::borrow::Cow::Owned(text.to_owned()))
    }
}

words! {
    /// How a person's Groups were read at their last sign-in or renewal
    /// (blackbox/CONTRACT.md, "The administrators' list, and Group
    /// information that is missing: Group information that is missing is
    /// said"), decided where the ID token's Groups claim is read
    /// (crate::oidc::token) and carried with the Groups: on the User's
    /// record, a session and a tool credential.
    GroupsRead {
        /// The claim is there, an array of strings or one string.
        Read => "read",
        /// The token says its Groups are elsewhere (`_claim_names` names
        /// the claim, or `hasgroups` is `true`), and no claim can be read.
        Elsewhere => "elsewhere",
        /// The claim is there in another shape.
        Unreadable => "unreadable",
        /// None of these: no claim, or a `null` one.
        Absent => "absent",
        /// The directory was asked and answered (crate::oidc::directory):
        /// the Groups are its answer, none when it answered none.
        Asked => "asked",
        /// The directory was asked and said no: no Groups from it.
        Refused => "refused",
    }
}

sql_words!(
    GroupsRead,
    "a state of a person's Groups the program does not know"
);

/// What a person is told of their Groups from the directory: nothing, or
/// why some that a Group would give them are not theirs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GroupsNotice {
    /// Their Groups were read (or there are none to read): nothing.
    None,
    /// The provider has Groups for them that were not read.
    NotRead,
    /// The company's directory would not tell the platform their Groups.
    Refused,
}

impl GroupsRead {
    /// What the person and the Platform administrators are told of.
    #[must_use]
    pub fn notice(self) -> GroupsNotice {
        match self {
            Self::Elsewhere | Self::Unreadable => GroupsNotice::NotRead,
            Self::Refused => GroupsNotice::Refused,
            Self::Read | Self::Absent | Self::Asked => GroupsNotice::None,
        }
    }
}

/// An employee signed in to an Application, with the Groups the identity
/// provider (for now: the stand-in sign-in) reports for them, in the order
/// they were first stated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct User {
    /// The id.
    pub id: UserId,
    /// The provider's Groups as text, as the engine is told them (the
    /// `groups` of `RequestHead`, a list of the provider's texts, which a
    /// Group's rule does not hold); they are made only by [`User::new`], from
    /// [`ProviderGroup`]s.
    pub groups: Vec<String>,
    /// How the Groups were read: `read` unless the sign-in says otherwise
    /// ([`User::read_as`]); the stand-in states them, so they are read.
    pub groups_read: GroupsRead,
    made_by_new: MadeByNew,
}

/// Why a `User` cannot be written as a struct literal outside this module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MadeByNew;

/// A User as [`authz::Question`] takes them: their id (its `user`) and
/// their Groups.
pub struct Deciding<'a> {
    pub id: &'a str,
    pub groups: Vec<&'a str>,
}

impl User {
    /// A User of the proven `id` and `groups`.
    #[must_use]
    pub fn new(id: UserId, groups: Vec<ProviderGroup<'static>>) -> Self {
        Self {
            id,
            groups: groups.into_iter().map(|g| g.0.into_owned()).collect(),
            groups_read: GroupsRead::Read,
            made_by_new: MadeByNew,
        }
    }

    /// The same User, their Groups read as `state` said.
    #[must_use]
    pub fn read_as(mut self, state: GroupsRead) -> Self {
        self.groups_read = state;
        self
    }

    /// The Groups' names as the Authorization decision takes them:
    /// borrowed, not copied.
    pub fn group_names(&self) -> Vec<&str> {
        self.groups.iter().map(String::as_str).collect()
    }

    /// The User as the Authorization decision takes them: their id and
    /// their Groups, borrowed, not copied.
    pub fn deciding(&self) -> Deciding<'_> {
        Deciding {
            id: self.id.as_str(),
            groups: self.group_names(),
        }
    }

    /// Whether the provider put the User in `group`.
    pub fn is_in(&self, group: &ProviderGroup) -> bool {
        self.groups.iter().any(|g| g == group.as_str())
    }

    /// `{ id, groups }`, as Application code receives it.
    pub fn to_json(&self) -> UserView<'_> {
        UserView {
            groups: &self.groups,
            id: self.id.as_str(),
        }
    }
}

/// A [`User`] as the gateway shows it to Application code.
#[derive(Serialize)]
pub struct UserView<'a> {
    groups: &'a [String],
    id: &'a str,
}

#[cfg(test)]
mod tests {
    use super::{ProviderGroup, User};

    #[test]
    fn a_user_is_in_the_groups_it_names_and_no_other() {
        let user = User::new(
            "ada".into(),
            vec![
                ProviderGroup::from("builders"),
                ProviderGroup::from("admins"),
            ],
        );
        assert_eq!(user.group_names(), ["builders", "admins"]);
        assert!(user.is_in(&ProviderGroup::from("admins")));
        assert!(!user.is_in(&ProviderGroup::from("admin")));
        assert!(!user.is_in(&ProviderGroup::from("")));
        let nobody = User::new("bob".into(), Vec::new());
        assert!(nobody.group_names().is_empty());
        assert!(!nobody.is_in(&ProviderGroup::from("admins")));
    }
}
