//! The User a request belongs to.

use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// The most bytes a User's id, a Group's name and the other short texts that
/// people name (an owner, a contact, a client id) have.
pub const MAX_NAME_BYTES: usize = 256;

/// Whether `text` is 1 to `max` bytes with no control character: the one
/// rule of a short text a person gives (a User's id, a Group's name, a
/// client id, an owner).
#[must_use]
pub fn fits_text(text: &str, max: usize) -> bool {
    !text.is_empty() && text.len() <= max && !text.chars().any(char::is_control)
}

/// A User's id: what the identity provider calls them (an OIDC `sub`, the
/// stand-in's header), 1 to [`MAX_NAME_BYTES`] bytes with no control
/// character. Made only by [`UserId::new`], so a text that is not one never
/// reaches a record.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct UserId(String);

/// A text that is no User's id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a user id is 1 to {MAX_NAME_BYTES} bytes without a control character")]
pub struct NotAUserId;

impl UserId {
    /// `text` as a User's id, when it is one.
    pub fn new(text: &str) -> Result<Self, NotAUserId> {
        Self::from_owned(text.to_owned())
    }

    /// `text` as a User's id, without a copy.
    pub fn from_owned(text: String) -> Result<Self, NotAUserId> {
        if fits_text(&text, MAX_NAME_BYTES) {
            Ok(Self(text))
        } else {
            Err(NotAUserId)
        }
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn into_string(self) -> String {
        self.0
    }
}

/// For the tests of the modules that need a User: a text that is one.
#[cfg(test)]
impl From<&str> for UserId {
    fn from(text: &str) -> Self {
        Self::new(text).expect("a test user id is a user id")
    }
}

#[cfg(test)]
impl PartialEq<&str> for UserId {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl AsRef<str> for UserId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

/// A set keyed by `UserId` is looked up by the text a caller holds (`Hash`
/// and `Eq` are those of the text).
impl std::borrow::Borrow<str> for UserId {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for UserId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl Serialize for UserId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for UserId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        Self::from_owned(text).map_err(serde::de::Error::custom)
    }
}

/// A Group as the identity provider sent it (a claim of a sign-in, or what a
/// stand-in names): any text, with no rule of ours. It is not a [`Group`](crate::resource_name::Group),
/// the name a Grant holds, and the two meet in one place, [`User::is_in_group`].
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
    /// The id as text, which the runner reads as text (`in_flight.user.id.clone()`
    /// is the `String` of `RequestHead.user_id`, until the runner is retyped,
    /// after #100). It is always a [`UserId`]'s: the struct has a private
    /// member, so it is made only by [`User::new`], from a `UserId`, and
    /// nothing outside this module can write another text into it by
    /// building one (`structure_values` holds that nobody assigns the field).
    pub id: String,
    /// The provider's Groups as text, which the runner reads as written
    /// (`in_flight.user.groups.clone()` is a `Vec<String>`, until the runner
    /// is retyped, after #100); they are made only by [`User::new`], from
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
            id: id.into_string(),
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

    /// Whether the User is in the Group a Grant or a list names: the one
    /// place a [`Group`](crate::resource_name::Group) is compared with a provider's claim.
    pub fn is_in_group(&self, group: &crate::resource_name::Group) -> bool {
        // A Group that breaks the rule (a stored grant edited by hand) is in
        // nobody's Groups.
        crate::resource_name::Group::check(group.as_str()).is_ok()
            && self.groups.iter().any(|g| g == group.as_str())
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
    use super::{NotAUserId, ProviderGroup, User, UserId, fits_text};

    #[test]
    fn a_user_id_is_1_to_256_bytes_without_a_control_character() {
        let longest = "u".repeat(256);
        for text in [
            "a",
            "ada@example.test",
            "00000000-0000-0000-0000-000000000000",
            "名前",
            &longest,
        ] {
            assert_eq!(
                UserId::new(text).map(UserId::into_string),
                Ok(text.to_owned()),
                "{text}"
            );
        }
        let too_long = "u".repeat(257);
        for text in ["", "a\nb", "a\u{0}", "\t", "\u{7f}", &too_long] {
            assert_eq!(UserId::new(text), Err(NotAUserId), "{text:?}");
        }
        // The rule is the one every short text a person names has.
        for text in ["a", "", "a\n", &longest, &too_long] {
            assert_eq!(UserId::new(text).is_ok(), fits_text(text, 256), "{text:?}");
        }
    }

    #[test]
    fn serde_takes_the_rule_of_a_user_id() {
        assert_eq!(
            serde_json::to_string(&UserId::from("ada")).ok().as_deref(),
            Some("\"ada\"")
        );
        assert_eq!(
            serde_json::from_str::<UserId>("\"ada\"")
                .ok()
                .map(UserId::into_string)
                .as_deref(),
            Some("ada")
        );
        for text in ["\"\"", "\"a\\nb\"", "1", "null"] {
            assert!(serde_json::from_str::<UserId>(text).is_err(), "{text}");
        }
    }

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
