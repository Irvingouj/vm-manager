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
    made_by_new: MadeByNew,
}

/// Why a `User` cannot be written as a struct literal outside this module.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct MadeByNew;

impl User {
    /// A User of the proven `id` and `groups`.
    #[must_use]
    pub fn new(id: UserId, groups: Vec<ProviderGroup<'static>>) -> Self {
        Self {
            id,
            groups: groups.into_iter().map(|g| g.0.into_owned()).collect(),
            made_by_new: MadeByNew,
        }
    }

    /// The Groups' names as the Authorization decision takes them:
    /// borrowed, not copied.
    pub fn group_names(&self) -> Vec<&str> {
        self.groups.iter().map(String::as_str).collect()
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
