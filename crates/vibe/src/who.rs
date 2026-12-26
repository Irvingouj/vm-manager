//! Whom an entry of a list names, the one home of it (blackbox/CONTRACT.md,
//! "Contributors and sharing" and "The administrators' list, and Group
//! information that is missing"): a person by their user id, a Group,
//! everyone, or a person by an email address who has not signed in here
//! yet (a pending entry). Every list holds this entry: an Application's
//! Contributors and sharing (crate::registry) and the administrators' list
//! (crate::administrators).
//!
//! Here are its parts, once each:
//!
//! - what an entry names ([`Named`]) and how a row stores it ([`EntryKind`],
//!   [`Named::of_stored`]), an entry as kept ([`Entry`], read from its row);
//! - the one reader of an entry from JSON ([`EntryIn`], with the rules of
//!   the list it is for, [`Takes`]) and the one writer ([`EntryView`],
//!   which the tool reads back);
//! - an address's rule ([`Address`]);
//! - the one resolution of an address against the people who signed in
//!   ([`person_of`]);
//! - the one binding of pending addresses at a sign-in ([`bind_at_sign_in`]),
//!   which every list that keeps one goes through; today the
//!   administrators' list alone keeps them ([`PendingList`]).

use std::borrow::Cow;

use serde::{Deserialize, Deserializer, Serialize};
use tokio_postgres::Row;

use crate::calendar::Timestamp;
use crate::log;
use authz::AccessLevel;

use crate::application_name::ApplicationName;
use crate::calendar::Finite;
use crate::platform_db::{DbError, FromRow, Prepared, all, column};
use crate::platform_groups::{Member, Reach};
use crate::resource_name::{Group, ResourceName};
use crate::user::{User, UserId, fits_text};
use crate::words::Stored;

/// The longest a user id, a Group or an email may be, in bytes.
pub const MAX_ENTRY_BYTES: usize = 256;

/// An email address as a list keeps it for a person who has not signed in
/// yet: 1 to 256 bytes with no control character, exactly one `@`, and
/// something on each side of it. Compared letter case ignored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Address(String);

/// A text that is not an [`Address`].
#[derive(Debug, thiserror::Error)]
#[error(
    "not an email address: 1 to 256 bytes without control characters, with exactly one @ and something on each side of it"
)]
pub struct NotAnAddress;

impl Address {
    pub fn new(text: &str) -> Result<Self, NotAnAddress> {
        Self::check(text)?;
        Ok(Self(text.to_owned()))
    }

    /// The rule, on a text.
    pub fn check(text: &str) -> Result<(), NotAnAddress> {
        if !fits_text(text, MAX_ENTRY_BYTES) {
            return Err(NotAnAddress);
        }
        match text.split_once('@') {
            Some((local, domain))
                if !local.is_empty() && !domain.is_empty() && !domain.contains('@') =>
            {
                Ok(())
            }
            _ => Err(NotAnAddress),
        }
    }

    pub fn from_owned(text: String) -> Result<Self, NotAnAddress> {
        Self::check(&text)?;
        Ok(Self(text))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }

    /// Whether `text` is this address, letter case ignored.
    pub fn is(&self, text: &str) -> bool {
        self.0.to_lowercase() == text.to_lowercase()
    }
}

impl std::fmt::Display for Address {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.0)
    }
}

words! {
    /// What kind of name an entry holds, as a list's `kind` column stores
    /// it, and as the Dashboard's forms and the tool's options name it.
    EntryKind {
        User => "user",
        /// A Group from the directory.
        Group => "group",
        /// A Group of the platform (crate::platform_groups).
        PlatformGroup => "platform-group",
        Everyone => "everyone",
        /// A person who has not signed in yet, by an address.
        Email => "email",
    }
}

sql_words!(EntryKind, "an entry of a list of an unknown kind");

words! {
    /// Where a Group comes from (blackbox/CONTRACT.md, "Groups of the
    /// platform: A Group has a source"): said beside every Group answered,
    /// and read in a request (absent: the directory's).
    Source {
        /// A name the identity provider reports at a sign-in.
        Directory => "directory",
        /// Made in the platform, its members kept there by hand.
        Platform => "platform",
    }
}

/// What an entry of a list names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Named {
    /// A person, by their user id.
    User(UserId),
    /// A Group from the directory.
    Group(Group),
    /// A Group of the platform: its members are kept by the platform
    /// (crate::platform_groups).
    PlatformGroup(Group),
    /// Every User who can sign in (shared with only).
    Everyone,
    /// A person who has not signed in here yet, by an address: the entry
    /// becomes theirs at the sign-in that first brings it
    /// ([`bind_at_sign_in`]). Until then it names nobody.
    Pending(Address),
    /// A stored person's id that fails the rule of a `UserId`, as written.
    /// No write of the program stores one; if a row has one (edited by
    /// hand), it is listed as the text it is, as before the types, and
    /// it names nobody.
    OddUser(String),
    /// A stored Group that fails the rule of a `Group`, as written; it
    /// names no Group of anyone.
    OddGroup(String),
    /// The same, of a Group of the platform.
    OddPlatformGroup(String),
    /// A stored address that fails the rule of an [`Address`], as written;
    /// it names nobody and binds nobody.
    OddPending(String),
}

impl Named {
    /// The kind as stored.
    pub fn stored_kind(&self) -> EntryKind {
        match self {
            Self::User(_) | Self::OddUser(_) => EntryKind::User,
            Self::Group(_) | Self::OddGroup(_) => EntryKind::Group,
            Self::PlatformGroup(_) | Self::OddPlatformGroup(_) => EntryKind::PlatformGroup,
            Self::Everyone => EntryKind::Everyone,
            Self::Pending(_) | Self::OddPending(_) => EntryKind::Email,
        }
    }

    /// The name as stored: the id, the Group, the address; empty for
    /// everyone.
    pub fn stored_name(&self) -> &str {
        match self {
            Self::User(id) => id.as_str(),
            Self::Group(group) | Self::PlatformGroup(group) => group.as_str(),
            Self::Pending(address) => address.as_str(),
            Self::OddUser(text)
            | Self::OddGroup(text)
            | Self::OddPlatformGroup(text)
            | Self::OddPending(text) => text,
            Self::Everyone => "",
        }
    }

    /// The entry a row stores. A stored name that fails its type's rule is
    /// carried as written (`OddUser`, `OddGroup`, `OddPending`): the
    /// listing does not fail whole, and it matches nobody.
    pub fn of_stored(kind: EntryKind, name: String) -> Self {
        match kind {
            // The rule is checked on the text first, so that a text that
            // fails keeps its own buffer; the copy of a valid one is once
            // per entry read (at most 1,100 a list read, never a request).
            EntryKind::User => match UserId::new(&name) {
                Ok(id) => Self::User(id),
                Err(_) => Self::OddUser(name),
            },
            EntryKind::Group => match Group::new(&name) {
                Ok(group) => Self::Group(group),
                Err(_) => Self::OddGroup(name),
            },
            EntryKind::PlatformGroup => match Group::new(&name) {
                Ok(group) => Self::PlatformGroup(group),
                Err(_) => Self::OddPlatformGroup(name),
            },
            EntryKind::Everyone => Self::Everyone,
            EntryKind::Email => match Address::check(&name) {
                Ok(()) => Self::Pending(Address(name)),
                Err(_) => Self::OddPending(name),
            },
        }
    }

    /// Whether it names `user` (them, one of their Groups from the
    /// directory, one of the Groups of the platform `membership` says
    /// they are in, or everyone): the one decision of every list. A Group
    /// of the platform whose members memory does not know now is
    /// [`Reach::Unknown`], never a guess.
    pub fn reach(&self, user: &User, person: Member<'_>) -> Reach {
        match self {
            Self::User(id) if id.as_str() == user.id.as_str() => Reach::In,
            Self::Group(group) if group.includes(user) => Reach::In,
            Self::User(_) | Self::Group(_) => Reach::Out,
            Self::PlatformGroup(group) => person.reach(group),
            Self::Everyone => Reach::In,
            Self::Pending(_)
            | Self::OddUser(_)
            | Self::OddGroup(_)
            | Self::OddPlatformGroup(_)
            | Self::OddPending(_) => Reach::Out,
        }
    }

    /// Whether it is a Group of the platform.
    pub fn is_platform_group(&self) -> bool {
        matches!(self, Self::PlatformGroup(_) | Self::OddPlatformGroup(_))
    }

    /// Whether it is a person (named by id), for the members a person's
    /// entry is written with.
    pub fn is_person(&self) -> bool {
        matches!(self, Self::User(_) | Self::OddUser(_))
    }

    /// Whether it is an address of someone who has not signed in.
    pub fn is_pending(&self) -> bool {
        matches!(self, Self::Pending(_) | Self::OddPending(_))
    }
}

/// An entry of a list, as kept.
#[derive(Debug)]
pub struct Entry {
    pub named: Named,
    /// A person's name and email as last read at their sign-in; `None` for
    /// someone who never signed in here, and for a Group, everyone or an
    /// address.
    pub name: Option<String>,
    pub email: Option<String>,
    /// A directory Group's name as the platform was told it at a sign-in
    /// (crate::oidc::directory), when the entry is read; `None` for
    /// anything else, and for a Group never named.
    pub group_name: Option<String>,
    /// A user id, or a word ([`crate::administrators::AddedBy`]).
    pub added_by: String,
    pub added_at: Timestamp,
}

impl Entry {
    /// The name a page shows of what it names: a person's, or a directory
    /// Group's.
    pub fn shown_name(&self) -> Option<&str> {
        self.name.as_deref().or(self.group_name.as_deref())
    }
}

/// An entry from the columns `kind`, `entry_name`, `person_name` (the
/// person's name), `person_email`, `group_name` (a directory Group's name,
/// joined from `directory_groups`), `added_by` and `added_at`.
impl FromRow for Entry {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let kind: EntryKind = column(row, "kind")?;
        Ok(Self {
            named: Named::of_stored(kind, column(row, "entry_name")?),
            name: column(row, "person_name")?,
            email: column(row, "person_email")?,
            group_name: column(row, "group_name")?,
            added_by: column(row, "added_by")?,
            added_at: column(row, "added_at")?,
        })
    }
}

/// What is asked to be added or removed: an entry, or a person by an
/// email address.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    Entry(Named),
    Email(String),
}

impl Asked {
    /// What it names before its address is resolved: an address as a
    /// pending one (for a record of a write whose answer was lost). Copied
    /// once a write.
    pub fn named(&self) -> Named {
        match self {
            Self::Entry(named) => named.clone(),
            Self::Email(email) => Named::of_stored(EntryKind::Email, email.clone()),
        }
    }

    /// Whether two asked entries are the same: an address compared letter
    /// case ignored.
    pub fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Email(a), Self::Email(b)) => a.to_lowercase() == b.to_lowercase(),
            _ => self == other,
        }
    }
}

/// Who the platform knows by an email (the one found is `Named::User`, or
/// `Named::OddUser` when a stored id breaks the rule, as written).
pub enum Person {
    One(Named),
    Nobody,
    Several,
}

/// The person whose email, as last read at their sign-in, is `email`,
/// letter case ignored (by the index on `lower(email)`); at most two read.
/// The one resolution of an address, for every list. Someone whose provider
/// said at their last sign-in or renewal that it did not check their
/// address (`not-checked`) is known by no address: neither the one nor one
/// of several.
pub async fn person_of<C: Prepared>(client: &C, email: &str) -> Result<Person, DbError> {
    let rows = client
        .query(
            "SELECT id FROM users
              WHERE lower(email) = lower($1)
                AND email_verified IS DISTINCT FROM 'not-checked'
              ORDER BY id LIMIT 2",
            &[&email],
        )
        .await?;
    Ok(match rows.as_slice() {
        [] => Person::Nobody,
        [one] => Person::One(Named::of_stored(
            EntryKind::User,
            column::<String>(one, "id")?,
        )),
        _ => Person::Several,
    })
}

/// What an entry asked to be added names, once its address is resolved.
pub enum Resolved {
    /// A person, a Group, everyone, or an address nobody is known by, kept
    /// pending.
    Named(Named),
    /// More than one person is known by the address.
    Ambiguous(String),
    /// The text is not an address (no reader lets one through).
    NotAnAddress,
}

/// `asked` as an entry to add, by [`person_of`]: the person known by its
/// address; nobody, the address kept pending; more than one, ambiguous.
pub async fn resolved_to_add<C: Prepared>(client: &C, asked: Asked) -> Result<Resolved, DbError> {
    let email = match asked {
        Asked::Entry(named) => return Ok(Resolved::Named(named)),
        Asked::Email(email) => email,
    };
    Ok(match person_of(client, &email).await? {
        Person::One(named) => Resolved::Named(named),
        Person::Several => Resolved::Ambiguous(email),
        Person::Nobody => match Address::from_owned(email) {
            Ok(address) => Resolved::Named(Named::Pending(address)),
            Err(_) => Resolved::NotAnAddress,
        },
    })
}

/// `asked` as an entry to remove: the person known by its address, else
/// the pending entry of the address (blackbox/CONTRACT.md, "Naming a person
/// by their address, in every list": removing by address). The same as
/// [`resolved_to_add`]: one resolution.
pub async fn resolved_to_remove<C: Prepared>(
    client: &C,
    asked: Asked,
) -> Result<Resolved, DbError> {
    resolved_to_add(client, asked).await
}

/// The first of the Groups of the platform `named` names that is not there,
/// read in `client`'s transaction (the one that writes the entries): the
/// one decision of `unknown-group`, for every list. Each one that is there
/// is locked `FOR KEY SHARE` until that transaction ends, so a removal of
/// the Group (which takes its row `FOR UPDATE` before it takes away the
/// entries that name it) waits for the write, and a write after the
/// removal finds no Group: no entry is left naming nothing. Nothing is
/// read when no entry is a Group of the platform. Every writer asks this
/// before it takes its own list's lock (the removal's order: the Group's
/// row, then the lists').
pub async fn unknown_group<'a, C: Prepared>(
    client: &C,
    named: impl Iterator<Item = &'a Named>,
) -> Result<Option<Named>, DbError> {
    let groups: Vec<&Named> = named.filter(|n| n.is_platform_group()).collect();
    if groups.is_empty() {
        return Ok(None);
    }
    let names: Vec<&str> = groups.iter().map(|n| n.stored_name()).collect();
    let rows = client
        .query(
            "SELECT name FROM platform_groups WHERE name = ANY ($1) ORDER BY id FOR KEY SHARE",
            &[&names],
        )
        .await?;
    let found: Vec<String> = rows
        .iter()
        .map(|row| column(row, "name"))
        .collect::<Result<_, _>>()?;
    Ok(groups
        .into_iter()
        .find(|n| !found.iter().any(|f| f == n.stored_name()))
        .cloned())
}

/// A person's name and email as the platform last read them at a sign-in.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct PersonShown {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
}

impl FromRow for PersonShown {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            name: column(row, "name")?,
            email: column(row, "email")?,
        })
    }
}

/// The people some holders name, by id: what a person's holder is answered
/// with beside their id. Someone who never signed in here is not in it.
#[derive(Debug, Default)]
pub struct People {
    people: std::collections::HashMap<String, PersonShown>,
    /// The names of the directory Groups among the holders, by id; a Group
    /// the platform was never told a name of is not in it.
    groups: std::collections::HashMap<String, String>,
}

impl People {
    /// The name and email of the person `named` names, if it names one the
    /// platform knows.
    pub fn shown(&self, named: &Named) -> Shown<'_> {
        if named.stored_kind() == EntryKind::Group {
            return Shown {
                group_name: self.groups.get(named.stored_name()).map(String::as_str),
                ..Shown::default()
            };
        }
        if !named.is_person() {
            return Shown::default();
        }
        self.people
            .get(named.stored_name())
            .map_or_else(Shown::default, |person| Shown {
                name: person.name.as_deref(),
                email: person.email.as_deref(),
                group_name: None,
            })
    }

    /// The people of `holders` and the names of the directory Groups
    /// among them, read on `client`: one query by the users' primary key
    /// and one by `directory_groups`', each only when a holder is one.
    pub async fn of<'a, C: Prepared>(
        client: &C,
        holders: impl Iterator<Item = &'a Named>,
    ) -> Result<Self, DbError> {
        let mut ids: Vec<&str> = Vec::new();
        let mut groups: Vec<&str> = Vec::new();
        for named in holders {
            if named.is_person() {
                ids.push(named.stored_name());
            } else if named.stored_kind() == EntryKind::Group {
                groups.push(named.stored_name());
            }
        }
        let mut people = std::collections::HashMap::new();
        if !ids.is_empty() {
            let rows = client
                .query(
                    "SELECT id, name, email FROM users WHERE id = ANY ($1)",
                    &[&ids],
                )
                .await?;
            people.reserve(rows.len());
            for row in &rows {
                people.insert(column::<String>(row, "id")?, PersonShown::from_row(row)?);
            }
        }
        let mut names = std::collections::HashMap::new();
        if !groups.is_empty() {
            let rows = client
                .query(
                    "SELECT group_id, display_name FROM directory_groups
                     WHERE group_id = ANY ($1) AND display_name IS NOT NULL",
                    &[&groups],
                )
                .await?;
            names.reserve(rows.len());
            for row in &rows {
                let GroupNamed { id, name } = GroupNamed::from_row(row)?;
                names.insert(id, name);
            }
        }
        Ok(Self {
            people,
            groups: names,
        })
    }
}

/// A directory Group's id and its name, as [`People::of`] reads them.
struct GroupNamed {
    id: String,
    name: String,
}

impl FromRow for GroupNamed {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "group_id")?,
            name: column(row, "display_name")?,
        })
    }
}

/// Which entries a list takes, for the reader of an entry. In every list
/// an address must be one ([`Address`]), since it may be kept as it is,
/// pending.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Takes {
    /// A person by id or by address, a Group (an Application's
    /// Contributors).
    People,
    /// And everyone (whom an Application is shared with, and who holds a
    /// Grant).
    PeopleAndEveryone,
    /// A person by id or by address, a Group (the administrators).
    Administrators,
    /// A person by id or by address only (the members of a Group of the
    /// platform: a Group is not a member of a Group).
    Members,
}

/// A member that, when it is there, is a `T`: `null` is not (a member that
/// may be `null` is an `Option` without this).
pub(crate) fn given<'de, D, T>(deserializer: D) -> Result<Option<T>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    T::deserialize(deserializer).map(Some)
}

/// One entry of a change or of a connection, as a body holds it: exactly
/// one of `user`, `group`, `email` and `everyone` (for whom an Application
/// is shared with only, and only `true`); beside `group`, `source` (absent:
/// the directory's). The one reader of an entry, and
/// of whom a Grant's body, a query and the Dashboard's form name: they
/// build one of the members they read ([`EntryIn::read`]).
#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryIn {
    #[serde(default, deserialize_with = "given")]
    pub(crate) user: Option<String>,
    #[serde(default, deserialize_with = "given")]
    pub(crate) group: Option<String>,
    #[serde(default, deserialize_with = "given")]
    pub(crate) email: Option<String>,
    #[serde(default, deserialize_with = "given")]
    pub(crate) everyone: Option<bool>,
    #[serde(default, deserialize_with = "given")]
    pub(crate) source: Option<Source>,
}

/// Why an entry of a body is not taken: the sentence, never a value.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum EntryProblem {
    #[error("{0}")]
    Fixed(&'static str),
    #[error("{member} is not 1 to {MAX_ENTRY_BYTES} bytes without control characters")]
    Bounds { member: &'static str },
    #[error(
        "email is not an address: exactly one @, with something on each side of it, 1 to 256 bytes without control characters"
    )]
    NotAnAddress,
}

impl EntryIn {
    /// The entry, as a list that takes `takes` reads it.
    pub fn read(self, takes: Takes) -> Result<Asked, EntryProblem> {
        let text = |member: &'static str, value: Option<String>| match value {
            Some(text) if !fits_text(&text, MAX_ENTRY_BYTES) => {
                Err(EntryProblem::Bounds { member })
            }
            other => Ok(other),
        };
        let user = text("user", self.user)?;
        let group = text("group", self.group)?;
        let email = text("email", self.email)?;
        let everyone = match self.everyone {
            None => false,
            Some(true) => true,
            Some(false) => return Err(EntryProblem::Fixed("everyone is not true")),
        };
        if everyone && takes != Takes::PeopleAndEveryone {
            return Err(EntryProblem::Fixed(match takes {
                Takes::Administrators => {
                    "everyone cannot be an administrator: name a person or a Group"
                }
                Takes::Members => {
                    "everyone cannot be a member of a Group: name a person by user or email"
                }
                Takes::People | Takes::PeopleAndEveryone => {
                    "everyone cannot be a Contributor: name a person or a Group"
                }
            }));
        }
        if self.source.is_some() && group.is_none() {
            return Err(EntryProblem::Fixed(
                "source names where a Group comes from: give it beside group",
            ));
        }
        let platform = self.source == Some(Source::Platform);
        if group.is_some() && takes == Takes::Members {
            return Err(EntryProblem::Fixed(
                "a Group cannot be a member of a Group: name a person by user or email",
            ));
        }
        match (user, group, email, everyone) {
            // Both texts passed `fits_text` above, which is the rule of both
            // types: the refusal is the one that check makes.
            (Some(id), None, None, false) => UserId::from_owned(id)
                .map(|id| Asked::Entry(Named::User(id)))
                .map_err(|_| EntryProblem::Bounds { member: "user" }),
            (None, Some(group), None, false) => Group::from_owned(group)
                .map(|group| {
                    Asked::Entry(if platform {
                        Named::PlatformGroup(group)
                    } else {
                        Named::Group(group)
                    })
                })
                .map_err(|_| EntryProblem::Bounds { member: "group" }),
            (None, None, Some(email), false) => {
                if Address::check(&email).is_err() {
                    return Err(EntryProblem::NotAnAddress);
                }
                Ok(Asked::Email(email))
            }
            (None, None, None, true) => Ok(Asked::Entry(Named::Everyone)),
            (None, None, None, false) => Err(EntryProblem::Fixed(
                "an entry names nothing: give user, group, email or everyone",
            )),
            _ => Err(EntryProblem::Fixed(
                "an entry names more than one thing: give one of user, group, email, everyone",
            )),
        }
    }
}

/// What an entry names: `user`, `group` with its `source`, `everyone:
/// true`, or a pending address (`email` beside it in [`EntryView`], and
/// `pending: true`), one of them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NamedView<'a> {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<Cow<'a, str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<Cow<'a, str>>,
    /// Beside `group`, always.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<Source>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub everyone: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<bool>,
}

impl<'a> NamedView<'a> {
    /// Names nothing yet.
    fn nothing() -> Self {
        Self {
            user: None,
            group: None,
            source: None,
            everyone: None,
            pending: None,
        }
    }

    /// A Group of `source`.
    fn group_of(name: Cow<'a, str>, source: Source) -> Self {
        Self {
            group: Some(name),
            source: Some(source),
            ..Self::nothing()
        }
    }

    pub fn of(named: &'a Named) -> Self {
        let mut view = Self::nothing();
        match named {
            Named::User(id) => view.user = Some(Cow::Borrowed(id.as_str())),
            Named::OddUser(id) => view.user = Some(Cow::Borrowed(id.as_str())),
            Named::Group(group) => {
                return Self::group_of(Cow::Borrowed(group.as_str()), Source::Directory);
            }
            Named::OddGroup(group) => {
                return Self::group_of(Cow::Borrowed(group.as_str()), Source::Directory);
            }
            Named::PlatformGroup(group) => {
                return Self::group_of(Cow::Borrowed(group.as_str()), Source::Platform);
            }
            Named::OddPlatformGroup(group) => {
                return Self::group_of(Cow::Borrowed(group.as_str()), Source::Platform);
            }
            Named::Everyone => view.everyone = Some(true),
            Named::Pending(_) | Named::OddPending(_) => view.pending = Some(true),
        }
        view
    }
}

/// A member that is absent, null or text, told apart: `None` when it is
/// absent (it is not written), `Some(None)` when it is null.
pub(crate) fn present<'de, 'a, D>(deserializer: D) -> Result<Option<Option<Cow<'a, str>>>, D::Error>
where
    D: Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(|text| Some(text.map(Cow::Owned)))
}

/// Who an entry or a Grant names, as it is answered wherever it is (the
/// API, the tool's `--json`, a log record, the `through` of a refusal and
/// of the Operation log): what it names; a person's `name` and `email`
/// where the answer has them (each null when not known), or a pending
/// entry's address in `email`. Exactly one of `user`, `group`, `email`
/// (with `pending`) and `everyone` is there, the others left out. The one
/// writer of a holder's JSON, which the tool reads back.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct HolderView<'a> {
    #[serde(flatten)]
    pub named: NamedView<'a>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub name: Option<Option<Cow<'a, str>>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub email: Option<Option<Cow<'a, str>>>,
    /// Beside a directory Group, its name as the platform was told it
    /// (null when it was never told one) where the answer has it: never
    /// in what Application code is handed.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "present"
    )]
    pub display_name: Option<Option<Cow<'a, str>>>,
}

/// A person's name and email as the platform last read them at a sign-in,
/// for the members a person's holder is answered with.
#[derive(Clone, Copy, Debug, Default)]
pub struct Shown<'a> {
    pub name: Option<&'a str>,
    pub email: Option<&'a str>,
    /// A directory Group's name, for a holder that names one.
    pub group_name: Option<&'a str>,
}

impl<'a> HolderView<'a> {
    /// What `named` names, with a person's `name` and `email` from `shown`
    /// (null when not known); a pending address in `email`.
    pub fn of(named: &'a Named, shown: Shown<'a>) -> Self {
        let mut view = Self::bare(named);
        if named.is_person() {
            view.name = Some(shown.name.map(Cow::Borrowed));
            view.email = Some(shown.email.map(Cow::Borrowed));
        }
        if named.stored_kind() == EntryKind::Group {
            view.display_name = Some(shown.group_name.map(Cow::Borrowed));
        }
        view
    }

    /// What `named` names, nothing of a person but their id, and beside a
    /// directory Group its name from `shown` (an answer that names no
    /// person's name, such as a revoke's).
    pub fn bare_named(named: &'a Named, shown: Shown<'a>) -> Self {
        let mut view = Self::bare(named);
        if named.stored_kind() == EntryKind::Group {
            view.display_name = Some(shown.group_name.map(Cow::Borrowed));
        }
        view
    }

    /// What `named` names, and nothing of a person but their id (a log
    /// record); a pending address in `email`.
    pub fn bare(named: &'a Named) -> Self {
        Self {
            named: NamedView::of(named),
            name: None,
            display_name: None,
            email: named
                .is_pending()
                .then(|| Some(Cow::Borrowed(named.stored_name()))),
        }
    }

    /// What it names, as one text: the id, the Group, the address;
    /// `everyone` for everyone.
    pub fn who(&self) -> Cow<'_, str> {
        if let Some(id) = &self.named.user {
            return Cow::Borrowed(id);
        }
        if let Some(group) = &self.named.group {
            return Cow::Borrowed(group);
        }
        if self.named.pending == Some(true)
            && let Some(Some(address)) = &self.email
        {
            return Cow::Borrowed(address);
        }
        Cow::Borrowed("everyone")
    }

    /// The kind of what it names.
    pub fn kind(&self) -> EntryKind {
        self.named.kind()
    }

    /// The same, owning its text: for a view an answer owns.
    pub fn into_owned(self) -> HolderView<'static> {
        let owned = |text: Option<Option<Cow<'a, str>>>| {
            text.map(|text| text.map(|t| Cow::Owned(t.into_owned())))
        };
        HolderView {
            named: self.named.into_owned(),
            name: owned(self.name),
            display_name: owned(self.display_name),
            email: owned(self.email),
        }
    }
}

impl<'a> NamedView<'a> {
    /// The Grant that decided, as the Authorization decision names it: a
    /// person, a Group of either source or everyone (`through`).
    pub fn of_holder(holder: authz::Holder<'a>) -> Self {
        let mut view = Self::nothing();
        match holder {
            authz::Holder::User(id) => view.user = Some(Cow::Borrowed(id)),
            authz::Holder::Group(group) => {
                return Self::group_of(Cow::Borrowed(group), Source::Directory);
            }
            authz::Holder::PlatformGroup(group) => {
                return Self::group_of(Cow::Borrowed(group), Source::Platform);
            }
            authz::Holder::Everyone => view.everyone = Some(true),
        }
        view
    }

    /// The kind of what it names.
    pub fn kind(&self) -> EntryKind {
        if self.user.is_some() {
            EntryKind::User
        } else if self.group.is_some() {
            match self.source {
                Some(Source::Platform) => EntryKind::PlatformGroup,
                Some(Source::Directory) | None => EntryKind::Group,
            }
        } else if self.pending == Some(true) {
            EntryKind::Email
        } else {
            EntryKind::Everyone
        }
    }

    /// The id or the Group it names; empty for everyone (and a pending
    /// address, whose text is beside it in [`HolderView`]).
    pub fn name(&self) -> &str {
        self.user.as_deref().or(self.group.as_deref()).unwrap_or("")
    }

    /// The Grant that decided as two columns store it (`through_kind`,
    /// `through_name`): `None` when the kind is null.
    pub fn stored(kind: Option<EntryKind>, name: Option<String>) -> Option<NamedView<'static>> {
        let text = Cow::Owned(name.unwrap_or_default());
        let mut view = NamedView::nothing();
        match kind? {
            EntryKind::User => view.user = Some(text),
            // A Group that decided before Groups of the platform were is
            // the directory's.
            EntryKind::Group => return Some(NamedView::group_of(text, Source::Directory)),
            EntryKind::PlatformGroup => {
                return Some(NamedView::group_of(text, Source::Platform));
            }
            EntryKind::Everyone => view.everyone = Some(true),
            // No decision is made through an address: not stored.
            EntryKind::Email => return None,
        }
        Some(view)
    }

    /// The same, owning its text: for what outlives the decision (a
    /// refusal sent to Application code, an Operation log entry).
    pub fn into_owned(self) -> NamedView<'static> {
        let owned = |text: Option<Cow<'a, str>>| text.map(|t| Cow::Owned(t.into_owned()));
        NamedView {
            user: owned(self.user),
            group: owned(self.group),
            source: self.source,
            everyone: self.everyone,
            pending: self.pending,
        }
    }
}

/// An entry of a list as the API answers it, wherever it is answered (the
/// API, the tool, the log): who it names ([`HolderView`]), who added it and
/// when. The one writer of an entry, which the tool reads back.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct EntryView<'a> {
    #[serde(flatten)]
    pub holder: HolderView<'a>,
    pub added_by: Cow<'a, str>,
    pub added_at: Timestamp,
}

impl<'a> EntryView<'a> {
    pub fn of(entry: &'a Entry) -> Self {
        Self {
            holder: HolderView::of(
                &entry.named,
                Shown {
                    name: entry.name.as_deref(),
                    email: entry.email.as_deref(),
                    group_name: entry.group_name.as_deref(),
                },
            ),
            added_by: Cow::Borrowed(&entry.added_by),
            added_at: entry.added_at,
        }
    }

    /// What it names, as one text: the id, the Group, the address;
    /// `everyone` for everyone.
    pub fn who(&self) -> Cow<'_, str> {
        self.holder.who()
    }
}

words! {
    /// The lists that keep a pending address, as the log names them.
    PendingList {
        Administrators => "administrators",
        /// A Resource's Grants.
        Grants => "grants",
        /// Whom an Application is shared with.
        Sharing => "sharing",
        /// An Application's Contributors.
        Contributors => "contributors",
        /// The members of a Group of the platform.
        GroupMembers => "group-members",
    }
}

sql_words!(PendingList, "a list the program does not know");

words! {
    /// Why a pending address was not bound at a sign-in.
    NotBound {
        /// The token says `email_verified` `false`.
        NotVerified => "not-verified",
    }
}

words! {
    /// What the identity provider says of the address it sent:
    /// `email_verified` (OpenID Connect Core, section 5.1), kept with the
    /// person (`users.email_verified`) as last read.
    Verified {
        /// `true`.
        Yes => "checked",
        /// `false`: it did not check it. Such a person is known by no
        /// address ([`person_of`]) and binds no pending address.
        No => "not-checked",
        /// The token does not say (some providers never do): it binds
        /// (chosen by the agent).
        Unsaid => "unsaid",
    }
}

sql_words!(
    Verified,
    "a state of a person's address the program does not know"
);

/// The person of a sign-in or a renewal, as far as the binding needs: who,
/// the address the token brought, and whether the provider checked it.
pub struct SignedInPerson<'a> {
    pub user: &'a UserId,
    pub email: Option<&'a str>,
    pub verified: Verified,
}

/// When the binding is made: whether a refusal is logged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum When {
    /// A sign-in: an address not bound is said once.
    SignIn,
    /// A renewal: binds as a sign-in does, says nothing of one not bound.
    Renewal,
}

/// The administrators' list as a binding left it, in the same transaction:
/// its generation and what each entry names, in order, for memory
/// (crate::administrators).
#[derive(Debug)]
pub struct AdministratorsBound {
    pub generation: i64,
    pub named: Vec<Named>,
}

/// The Groups of the platform a binding changed the members of, in the same
/// transaction: the generation it found and the one it left, and each
/// Group's members by id as it left them (crate::platform_groups installs
/// them over what memory holds).
#[derive(Debug)]
pub struct GroupsBound {
    pub from: i64,
    pub to: i64,
    pub groups: Vec<GroupUsers>,
}

/// One Group of the platform and its members by id.
#[derive(Debug)]
pub struct GroupUsers {
    pub name: String,
    pub users: Vec<String>,
}

/// A pending Grant made a person's by a binding: the person's Grant on the
/// Resource as the binding left it, its revision and the Resource's counter
/// (crate::resources installs it over what memory holds).
#[derive(Debug)]
pub struct GrantBound {
    pub resource_id: i64,
    /// The pending address the Grant was held by, as kept.
    pub address: String,
    pub level: AccessLevel,
    pub granted_by: Option<String>,
    pub granted_at: Option<Timestamp>,
    /// The revision the person's Grant has now, which is the Resource's
    /// counter after the binding.
    pub revision: i64,
}

/// What one binding made, in the transaction that writes the person's
/// record, for each list's memory once it is committed.
#[derive(Debug, Default)]
pub struct Bound {
    pub administrators: Option<AdministratorsBound>,
    pub groups: Option<GroupsBound>,
    pub grants: Vec<GrantBound>,
    /// The Applications whose lists changed, by id: their lists are read
    /// again in the same transaction (crate::registry).
    pub applications: Vec<i64>,
    /// One for each entry bound, in every list: what `pending-email-bound`
    /// says once the transaction is committed ([`Bound::report`]).
    pub records: Vec<BoundRecord>,
}

/// One pending entry a binding made the person's, as its record names it.
#[derive(Debug)]
pub struct BoundRecord {
    list: PendingList,
    resource: Option<ResourceName>,
    application: Option<ApplicationName>,
    /// The Group of the platform whose members the address was among.
    group: Option<Group>,
    /// The address as it was kept.
    email: String,
}

impl Bound {
    /// Whether nothing was bound.
    pub fn is_empty(&self) -> bool {
        self.administrators.is_none()
            && self.groups.is_none()
            && self.grants.is_empty()
            && self.applications.is_empty()
    }

    /// Says `pending-email-bound` for each entry bound to `person`: called
    /// once the transaction is known to be committed, never before, so the
    /// log never says a binding was made that the database does not hold.
    pub fn report(&self, person: &UserId) {
        for record in &self.records {
            log::report(&PendingEmailBound {
                list: record.list,
                resource: record.resource.as_ref(),
                application: record.application.as_ref(),
                group: record.group.as_ref(),
                source: record.group.as_ref().map(|_| Source::Platform),
                user: person.as_str(),
                email: &record.email,
            });
        }
    }
}

/// One pending entry that a sign-in's address names: its row.
struct PendingRow {
    id: i64,
    name: String,
}

impl FromRow for PendingRow {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "id")?,
            name: column(row, "name")?,
        })
    }
}

/// The kind and the name of one entry of a list: what memory decides by.
pub(crate) struct NamedRow(Named);

impl FromRow for NamedRow {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let kind: EntryKind = column(row, "kind")?;
        Ok(Self(Named::of_stored(kind, column(row, "name")?)))
    }
}

/// A list the sign-in's address is pending in (the column `list`).
struct PendingIn(PendingList);

impl FromRow for PendingIn {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        column(row, "list").map(Self)
    }
}

/// A pending Grant of the address: its Resource, the address as kept, its
/// level, who set it and when.
struct PendingGrant {
    resource_id: i64,
    resource: ResourceName,
    name: String,
    level: AccessLevel,
    granted_by: Option<String>,
    granted_at: Option<Timestamp>,
}

impl FromRow for PendingGrant {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            resource_id: column(row, "resource_id")?,
            resource: ResourceName::from_stored(column(row, "resource")?),
            name: column(row, "name")?,
            level: column::<Stored<AccessLevel>>(row, "access")?.0,
            granted_by: column(row, "granted_by")?,
            granted_at: column::<Finite>(row, "granted_at")?.0,
        })
    }
}

/// The person's own Grant on a Resource, as a binding finds it.
struct OwnGrant {
    level: AccessLevel,
}

impl FromRow for OwnGrant {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        column::<Stored<AccessLevel>>(row, "access").map(|stored| Self { level: stored.0 })
    }
}

/// A pending entry of an Application's list that the address names: its
/// row, its Application (id and name), its list as the log names it, and
/// the address as kept.
struct PendingEntry {
    id: i64,
    application_id: i64,
    /// `None` for a stored name that breaks the rule (edited by hand): the
    /// log record then names no Application.
    application: Option<ApplicationName>,
    list: PendingList,
    name: String,
}

impl FromRow for PendingEntry {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "id")?,
            application_id: column(row, "application_id")?,
            application: ApplicationName::shaped(&column::<String>(row, "application")?).ok(),
            list: column(row, "pending_list")?,
            name: column(row, "name")?,
        })
    }
}

/// Binds the pending entries the sign-in's address names, in every list
/// that keeps one, in `client`'s transaction (the one that writes the
/// person's record, after it is written): a pending entry of the address,
/// letter case ignored, becomes the person's entry in the same place, with
/// the same `added_by` and `added_at` (a Grant its level, `granted_by` and
/// `granted_at`); when the person is in the list already, the pending entry
/// goes and theirs stays (a Grant: the higher of the two levels, with the
/// `granted_by` and `granted_at` of the one that gave it). Nothing when the
/// token brought no address, nor when the provider says it did not check
/// it (said in the log once at a sign-in). What it made, for each list's
/// memory once the transaction is committed.
///
/// What it costs a sign-in that binds nothing: one statement, one round
/// trip, of five index probes, each of a partial index of the pending
/// addresses by `lower(name)`: `administrators_pending`,
/// `grants_pending_address`, `application_entries_pending_address` twice
/// (sharing and the Contributors), and
/// `platform_group_members_pending_address`. One that binds takes, in each
/// list it binds in, the locks a change of that list takes (the
/// administrators' generation row, also for the members of a Group of the
/// platform; the Resource's row `FOR NO KEY UPDATE`;
/// the Application's row `FOR UPDATE`), in the order of their ids, so
/// bindings and changes take turns.
pub async fn bind_at_sign_in<C: Prepared>(
    client: &C,
    person: &SignedInPerson<'_>,
    when: When,
) -> Result<Bound, DbError> {
    let Some(email) = person.email else {
        return Ok(Bound::default());
    };
    // A token's `email` that is no address binds nothing in any list: a
    // stored text that is none (written by hand) names nobody, and every
    // list's binding passes here.
    if Address::check(email).is_err() {
        return Ok(Bound::default());
    }
    let rows = client
        .query(
            "SELECT 'administrators' AS list WHERE EXISTS (
                 SELECT 1 FROM administrators WHERE kind = 'email' AND lower(name) = lower($1))
             UNION ALL
             SELECT 'grants' WHERE EXISTS (
                 SELECT 1 FROM grants WHERE kind = 'email' AND lower(name) = lower($1))
             UNION ALL
             SELECT 'sharing' WHERE EXISTS (
                 SELECT 1 FROM application_entries
                  WHERE kind = 'email' AND lower(name) = lower($1) AND list = 'shared_with')
             UNION ALL
             SELECT 'contributors' WHERE EXISTS (
                 SELECT 1 FROM application_entries
                  WHERE kind = 'email' AND lower(name) = lower($1) AND list = 'contributors')
             UNION ALL
             SELECT 'group-members' WHERE EXISTS (
                 SELECT 1 FROM platform_group_members WHERE kind = 'email' AND lower(name) = lower($1))",
            &[&email],
        )
        .await?;
    let lists: Vec<PendingList> = all::<PendingIn>(&rows)?.into_iter().map(|l| l.0).collect();
    if lists.is_empty() {
        return Ok(Bound::default());
    }
    if person.verified == Verified::No {
        if when == When::SignIn {
            log::report(&PendingEmailNotBound {
                list: match lists.as_slice() {
                    [one] => Some(*one),
                    _ => None,
                },
                user: person.user.as_str(),
                email,
                reason: NotBound::NotVerified,
            });
        }
        return Ok(Bound::default());
    }
    let mut bound = Bound::default();
    if lists.contains(&PendingList::Administrators) {
        bound.administrators =
            bind_administrators(client, person, email, &mut bound.records).await?;
    }
    if lists.contains(&PendingList::GroupMembers) {
        bound.groups = bind_group_members(client, person, email, &mut bound.records).await?;
    }
    if lists.contains(&PendingList::Grants) {
        bound.grants = bind_grants(client, person, email, &mut bound.records).await?;
    }
    if lists.contains(&PendingList::Sharing) || lists.contains(&PendingList::Contributors) {
        bound.applications = bind_entries(client, person, email, &mut bound.records).await?;
    }
    Ok(bound)
}

/// The administrators' list's part of [`bind_at_sign_in`].
async fn bind_administrators<C: Prepared>(
    client: &C,
    person: &SignedInPerson<'_>,
    email: &str,
    records: &mut Vec<BoundRecord>,
) -> Result<Option<AdministratorsBound>, DbError> {
    // The list's lock, then the pending entry read under it: a change or
    // another binding of the same address may have come first.
    let generation: i64 = column(
        &client
            .query_one(
                "SELECT generation FROM administrators_generation WHERE id = 1 FOR UPDATE",
                &[],
            )
            .await?,
        "generation",
    )?;
    let Some(row) = client
        .query_opt(
            "SELECT id, name FROM administrators WHERE kind = 'email' AND lower(name) = lower($1)",
            &[&email],
        )
        .await?
    else {
        return Ok(None);
    };
    let pending = PendingRow::from_row(&row)?;
    let there = client
        .query_opt(
            "SELECT id FROM administrators WHERE kind = 'user' AND name = $1",
            &[&person.user.as_str()],
        )
        .await?;
    if there.is_some() {
        client
            .execute("DELETE FROM administrators WHERE id = $1", &[&pending.id])
            .await?;
    } else {
        client
            .execute(
                "UPDATE administrators SET kind = 'user', name = $2 WHERE id = $1",
                &[&pending.id, &person.user.as_str()],
            )
            .await?;
    }
    let generation = generation.saturating_add(1);
    client
        .execute(
            "UPDATE administrators_generation SET generation = $1 WHERE id = 1",
            &[&generation],
        )
        .await?;
    let named = administrators_named(client).await?;
    records.push(BoundRecord {
        list: PendingList::Administrators,
        resource: None,
        application: None,
        group: None,
        email: pending.name,
    });
    Ok(Some(AdministratorsBound { generation, named }))
}

/// A pending member of a Group of the platform the address names: its row,
/// its Group (row and name), the address as kept.
struct PendingMember {
    id: i64,
    group_id: i64,
    group: Group,
    name: String,
}

impl FromRow for PendingMember {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "id")?,
            group_id: column(row, "group_id")?,
            group: Group::from_stored(column(row, "group_name")?),
            name: column(row, "name")?,
        })
    }
}

/// A member by id of a Group of the platform, and the Group's name.
struct UserOfGroup {
    group: Group,
    member: String,
}

impl FromRow for UserOfGroup {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            group: Group::from_stored(column(row, "group_name")?),
            member: column(row, "member")?,
        })
    }
}

/// The members' part of [`bind_at_sign_in`]: under the generation row's
/// lock (as a change of members takes it), each pending member of the
/// address becomes the person, or goes when the person is a member of that
/// Group already; the Groups' generation is raised, and each changed
/// Group's members read for memory.
async fn bind_group_members<C: Prepared>(
    client: &C,
    person: &SignedInPerson<'_>,
    email: &str,
    records: &mut Vec<BoundRecord>,
) -> Result<Option<GroupsBound>, DbError> {
    let from: i64 = column(
        &client
            .query_one(
                "SELECT groups_generation FROM administrators_generation WHERE id = 1 FOR UPDATE",
                &[],
            )
            .await?,
        "groups_generation",
    )?;
    let rows = client
        .query(
            "SELECT m.id, m.group_id, g.name AS group_name, m.name
               FROM platform_group_members m JOIN platform_groups g ON g.id = m.group_id
              WHERE m.kind = 'email' AND lower(m.name) = lower($1)
              ORDER BY g.name",
            &[&email],
        )
        .await?;
    let pending = all::<PendingMember>(&rows)?;
    if pending.is_empty() {
        return Ok(None);
    }
    let user = person.user.as_str();
    let ids: Vec<i64> = pending.iter().map(|member| member.id).collect();
    let mut group_ids: Vec<i64> = pending.iter().map(|member| member.group_id).collect();
    group_ids.dedup();
    // Three statements, whatever the number of Groups: a pending member
    // goes where the person is a member already, or where an earlier
    // pending member of the same Group becomes them; the rest become the
    // person; then the changed Groups' members are read for memory.
    client
        .execute(
            "DELETE FROM platform_group_members p
              WHERE p.id = ANY($1) AND (
                    EXISTS (SELECT 1 FROM platform_group_members o
                             WHERE o.group_id = p.group_id AND o.kind = 'user' AND o.name = $2)
                 OR EXISTS (SELECT 1 FROM platform_group_members o
                             WHERE o.group_id = p.group_id AND o.id = ANY($1) AND o.id < p.id))",
            &[&ids, &user],
        )
        .await?;
    client
        .execute(
            "UPDATE platform_group_members SET kind = 'user', name = $2 WHERE id = ANY($1)",
            &[&ids, &user],
        )
        .await?;
    let rows = client
        .query(
            "SELECT g.name AS group_name, m.name AS member
               FROM platform_group_members m JOIN platform_groups g ON g.id = m.group_id
              WHERE m.group_id = ANY($1) AND m.kind = 'user'
              ORDER BY g.name, m.id",
            &[&group_ids],
        )
        .await?;
    let mut groups: Vec<GroupUsers> = Vec::with_capacity(group_ids.len());
    for row in all::<UserOfGroup>(&rows)? {
        match groups.last_mut() {
            Some(last) if last.name == row.group.as_str() => last.users.push(row.member),
            _ => groups.push(GroupUsers {
                name: row.group.into_string(),
                users: vec![row.member],
            }),
        }
    }
    for member in pending {
        records.push(BoundRecord {
            list: PendingList::GroupMembers,
            resource: None,
            application: None,
            group: Group::check(member.group.as_str())
                .is_ok()
                .then_some(member.group),
            email: member.name,
        });
    }
    let to = from.saturating_add(1);
    client
        .execute(
            "UPDATE administrators_generation SET groups_generation = $1 WHERE id = 1",
            &[&to],
        )
        .await?;
    Ok(Some(GroupsBound { from, to, groups }))
}

/// The Grants' part of [`bind_at_sign_in`]: under each Resource's row lock
/// (as a write of its Grants takes it), each pending Grant of the address
/// becomes the person's, or goes when the person holds one there already,
/// which then has the higher of the two levels; the Resource's counter is
/// raised from the Grants' sequence, as by any write of its Grants.
async fn bind_grants<C: Prepared>(
    client: &C,
    person: &SignedInPerson<'_>,
    email: &str,
    records: &mut Vec<BoundRecord>,
) -> Result<Vec<GrantBound>, DbError> {
    client
        .query(
            "SELECT r.id FROM resources r
              WHERE r.id IN (SELECT g.resource_id FROM grants g
                              WHERE g.kind = 'email' AND lower(g.name) = lower($1))
              ORDER BY r.id FOR NO KEY UPDATE OF r",
            &[&email],
        )
        .await?;
    let rows = client
        .query(
            "SELECT g.resource_id, r.name AS resource, g.name, g.access, g.granted_by,
                    g.granted_at
               FROM grants g JOIN resources r ON r.id = g.resource_id
              WHERE g.kind = 'email' AND lower(g.name) = lower($1)
              ORDER BY g.resource_id",
            &[&email],
        )
        .await?;
    let pending = all::<PendingGrant>(&rows)?;
    let user = person.user.as_str();
    let mut bound = Vec::with_capacity(pending.len());
    for grant in pending {
        let revision: i64 = column(
            &client
                .query_one("SELECT nextval('grant_revisions') AS revision", &[])
                .await?,
            "revision",
        )?;
        let own = client
            .query_opt(
                "SELECT access FROM grants
                  WHERE resource_id = $1 AND kind = 'user' AND name = $2",
                &[&grant.resource_id, &user],
            )
            .await?
            .map(|row| OwnGrant::from_row(&row))
            .transpose()?;
        let kept = match own {
            None => {
                client
                    .execute(
                        "UPDATE grants SET kind = 'user', name = $3, revision = $4
                          WHERE resource_id = $1 AND kind = 'email' AND name = $2",
                        &[&grant.resource_id, &grant.name, &user, &revision],
                    )
                    .await?;
                GrantKept::Pending
            }
            Some(own) => {
                client
                    .execute(
                        "DELETE FROM grants WHERE resource_id = $1 AND kind = 'email' AND name = $2",
                        &[&grant.resource_id, &grant.name],
                    )
                    .await?;
                if grant.level > own.level {
                    client
                        .execute(
                            "UPDATE grants SET access = $3, revision = $4, granted_by = $5,
                                    granted_at = $6
                              WHERE resource_id = $1 AND kind = 'user' AND name = $2",
                            &[
                                &grant.resource_id,
                                &user,
                                &grant.level.word(),
                                &revision,
                                &grant.granted_by,
                                &grant.granted_at,
                            ],
                        )
                        .await?;
                    GrantKept::Pending
                } else {
                    client
                        .execute(
                            "UPDATE grants SET revision = $3
                              WHERE resource_id = $1 AND kind = 'user' AND name = $2",
                            &[&grant.resource_id, &user, &revision],
                        )
                        .await?;
                    GrantKept::Own
                }
            }
        };
        client
            .execute(
                "UPDATE resources SET grants_revision = $2 WHERE id = $1",
                &[&grant.resource_id, &revision],
            )
            .await?;
        records.push(BoundRecord {
            list: PendingList::Grants,
            resource: Some(grant.resource),
            application: None,
            group: None,
            // Copied once an entry bound: the record and memory each keep
            // the address.
            email: grant.name.clone(),
        });
        let whole = match kept {
            GrantKept::Pending => OwnGrantWhole {
                level: grant.level,
                granted_by: grant.granted_by,
                granted_at: grant.granted_at,
            },
            GrantKept::Own => {
                let row = client
                    .query_one(
                        "SELECT access, granted_by, granted_at FROM grants
                          WHERE resource_id = $1 AND kind = 'user' AND name = $2",
                        &[&grant.resource_id, &user],
                    )
                    .await?;
                OwnGrantWhole::from_row(&row)?
            }
        };
        bound.push(GrantBound {
            resource_id: grant.resource_id,
            address: grant.name,
            level: whole.level,
            granted_by: whole.granted_by,
            granted_at: whole.granted_at,
            revision,
        });
    }
    Ok(bound)
}

/// Which Grant a binding kept on a Resource where the person held one.
enum GrantKept {
    /// The pending Grant's level, who set it and when.
    Pending,
    /// The person's own.
    Own,
}

/// The person's own Grant whole: its level, who set it and when.
struct OwnGrantWhole {
    level: AccessLevel,
    granted_by: Option<String>,
    granted_at: Option<Timestamp>,
}

impl FromRow for OwnGrantWhole {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            level: column::<Stored<AccessLevel>>(row, "access")?.0,
            granted_by: column(row, "granted_by")?,
            granted_at: column::<Finite>(row, "granted_at")?.0,
        })
    }
}

/// The two lists of an Application's part of [`bind_at_sign_in`]: under
/// each Application's row lock (as a change of its lists takes it), each
/// pending entry of the address becomes the person's, in its place, or
/// goes when the person is in that list already; the lists' generation is
/// raised. The ids of the Applications changed.
async fn bind_entries<C: Prepared>(
    client: &C,
    person: &SignedInPerson<'_>,
    email: &str,
    records: &mut Vec<BoundRecord>,
) -> Result<Vec<i64>, DbError> {
    client
        .query(
            "SELECT a.id FROM applications a
              WHERE NOT a.retiring AND a.id IN (SELECT e.application_id FROM application_entries e
                              WHERE e.kind = 'email' AND lower(e.name) = lower($1))
              ORDER BY a.id FOR UPDATE OF a",
            &[&email],
        )
        .await?;
    let rows = client
        .query(
            "SELECT e.id, e.application_id, a.name AS application, e.name,
                    CASE e.list WHEN 'contributors' THEN 'contributors' ELSE 'sharing' END
                        AS pending_list
               FROM application_entries e JOIN applications a ON a.id = e.application_id
              WHERE NOT a.retiring AND e.kind = 'email' AND lower(e.name) = lower($1)
              ORDER BY e.application_id, e.id",
            &[&email],
        )
        .await?;
    let user = person.user.as_str();
    let mut changed: Vec<i64> = Vec::new();
    for entry in all::<PendingEntry>(&rows)? {
        // The person in that list already: the pending entry goes, and
        // theirs stays; else it becomes theirs, in its place.
        client
            .execute(
                "DELETE FROM application_entries p
                  WHERE p.id = $1 AND EXISTS (
                      SELECT 1 FROM application_entries o
                       WHERE o.application_id = p.application_id AND o.list = p.list
                         AND o.kind = 'user' AND o.name = $2)",
                &[&entry.id, &user],
            )
            .await?;
        client
            .execute(
                "UPDATE application_entries SET kind = 'user', name = $2 WHERE id = $1",
                &[&entry.id, &user],
            )
            .await?;
        records.push(BoundRecord {
            list: entry.list,
            resource: None,
            application: entry.application,
            group: None,
            email: entry.name,
        });
        if changed.last() != Some(&entry.application_id) {
            changed.push(entry.application_id);
        }
    }
    for application in &changed {
        client
            .execute(
                "UPDATE applications SET lists_generation = lists_generation + 1 WHERE id = $1",
                &[application],
            )
            .await?;
    }
    Ok(changed)
}

/// What each entry of the administrators' list names, in order, read on
/// `client`: what the list's memory decides by (crate::administrators).
pub(crate) async fn administrators_named<C: Prepared>(client: &C) -> Result<Vec<Named>, DbError> {
    let rows = client
        .query("SELECT kind, name FROM administrators ORDER BY id", &[])
        .await?;
    Ok(all::<NamedRow>(&rows)?.into_iter().map(|n| n.0).collect())
}

log::record_type! {
    /// A pending address of a list became the person's entry at their
    /// sign-in.
    PendingEmailBound<'a> = "pending-email-bound", Info {
        list: PendingList,
        #[serde(skip_serializing_if = "Option::is_none")]
        resource: Option<&'a ResourceName>,
        #[serde(skip_serializing_if = "Option::is_none")]
        application: Option<&'a ApplicationName>,
        #[serde(skip_serializing_if = "Option::is_none")]
        group: Option<&'a Group>,
        /// `platform` beside a Group of the platform's member list, as
        /// every record that names a Group says its source.
        #[serde(skip_serializing_if = "Option::is_none")]
        source: Option<Source>,
        user: &'a str,
        email: &'a str,
    }
}

log::record_type! {
    /// A pending address of a list was not bound at a sign-in that brought
    /// it, and why.
    PendingEmailNotBound<'a> = "pending-email-not-bound", Warn {
        /// Left out when the address is pending in more than one list.
        #[serde(skip_serializing_if = "Option::is_none")]
        list: Option<PendingList>,
        user: &'a str,
        email: &'a str,
        reason: NotBound,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::{Severity, pin};

    #[test]
    fn an_address_has_one_at_with_something_on_each_side() {
        for good in ["a@b", "ada@example.test", "A.B+c@x.y"] {
            assert!(Address::check(good).is_ok(), "{good}");
        }
        let long = format!("{}@example.test", "a".repeat(250));
        for bad in [
            "",
            "nobody.example.test",
            "a@b@example.test",
            "@example.test",
            "nobody@",
            "no\u{1b}body@example.test",
            long.as_str(),
        ] {
            assert!(Address::check(bad).is_err(), "{bad:?}");
        }
        assert!(Address::new("Ada@Example.test").is_ok_and(|a| a.is("ada@example.TEST")));
    }

    #[test]
    fn a_pending_entry_is_written_with_its_address_and_pending() {
        let entry = Entry {
            named: Named::Pending(Address::new("p@x.test").unwrap()),
            name: None,
            email: None,
            group_name: None,
            added_by: "u".to_owned(),
            added_at: Timestamp::test("2026-01-01T00:00:00.000000Z"),
        };
        let written = serde_json::to_string(&EntryView::of(&entry)).unwrap();
        assert_eq!(
            written,
            r#"{"pending":true,"email":"p@x.test","added_by":"u","added_at":"2026-01-01T00:00:00.000000Z"}"#
        );
        assert_eq!(EntryView::of(&entry).who(), "p@x.test");
        let stored = Named::of_stored(EntryKind::Email, "p@x.test".to_owned());
        assert_eq!(stored, entry.named);
        assert_eq!(
            stored.reach(
                &User::new("p".into(), Vec::new()),
                crate::platform_groups::Membership::none().person("p")
            ),
            Reach::Out
        );
    }

    #[test]
    fn the_records_are_written_as_the_contract_says() {
        pin(
            &PendingEmailBound {
                list: PendingList::Administrators,
                resource: None,
                application: None,
                group: None,
                source: None,
                user: "u",
                email: "a@x",
            },
            Severity::Info,
            r#"{"email":"a@x","event":"pending-email-bound","list":"administrators","time_ms":0,"user":"u"}"#,
        );
        let crew = Group::new("crew").unwrap();
        pin(
            &PendingEmailBound {
                list: PendingList::GroupMembers,
                resource: None,
                application: None,
                group: Some(&crew),
                source: Some(Source::Platform),
                user: "u",
                email: "a@x",
            },
            Severity::Info,
            r#"{"email":"a@x","event":"pending-email-bound","group":"crew","list":"group-members","source":"platform","time_ms":0,"user":"u"}"#,
        );
        pin(
            &PendingEmailNotBound {
                list: Some(PendingList::Administrators),
                user: "u",
                email: "a@x",
                reason: NotBound::NotVerified,
            },
            Severity::Warn,
            r#"{"email":"a@x","event":"pending-email-not-bound","list":"administrators","reason":"not-verified","time_ms":0,"user":"u"}"#,
        );
    }
}
