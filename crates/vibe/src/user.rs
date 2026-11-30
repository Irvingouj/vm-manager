//! The User a request belongs to.

use serde::Serialize;

/// An employee signed in to an Application, with the Groups the identity
/// provider (for now: the stand-in sign-in) reports for them, in the order
/// they were first stated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct User {
    pub id: String,
    pub groups: Vec<String>,
}

impl User {
    /// The Groups' names as the Authorization decision takes them:
    /// borrowed, not copied.
    pub fn group_names(&self) -> Vec<&str> {
        self.groups.iter().map(String::as_str).collect()
    }

    /// Whether the User is in the Group named `group`.
    pub fn is_in(&self, group: &str) -> bool {
        self.groups.iter().any(|g| g == group)
    }

    /// `{ id, groups }`, as Application code receives it.
    pub fn to_json(&self) -> UserView<'_> {
        UserView {
            groups: &self.groups,
            id: &self.id,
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
    use super::User;

    #[test]
    fn a_user_is_in_the_groups_it_names_and_no_other() {
        let user = User {
            id: "ada".into(),
            groups: vec!["builders".into(), "admins".into()],
        };
        assert_eq!(user.group_names(), ["builders", "admins"]);
        assert!(user.is_in("admins"));
        assert!(!user.is_in("admin"));
        assert!(!user.is_in(""));
        let nobody = User {
            id: "bob".into(),
            groups: Vec::new(),
        };
        assert!(nobody.group_names().is_empty());
        assert!(!nobody.is_in("admins"));
    }
}
