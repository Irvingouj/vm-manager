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
use crate::platform_db::{DbError, FromRow, Prepared, all, column};
use crate::resource_name::Group;
use crate::user::{User, UserId, fits_text};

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
        Group => "group",
        Everyone => "everyone",
        /// A person who has not signed in yet, by an address.
        Email => "email",
    }
}

sql_words!(EntryKind, "an entry of a list of an unknown kind");

/// What an entry of a list names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Named {
    /// A person, by their user id.
    User(UserId),
    /// A Group.
    Group(Group),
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
            Self::Everyone => EntryKind::Everyone,
            Self::Pending(_) | Self::OddPending(_) => EntryKind::Email,
        }
    }

    /// The name as stored: the id, the Group, the address; empty for
    /// everyone.
    pub fn stored_name(&self) -> &str {
        match self {
            Self::User(id) => id.as_str(),
            Self::Group(group) => group.as_str(),
            Self::Pending(address) => address.as_str(),
            Self::OddUser(text) | Self::OddGroup(text) | Self::OddPending(text) => text,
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
            EntryKind::Everyone => Self::Everyone,
            EntryKind::Email => match Address::check(&name) {
                Ok(()) => Self::Pending(Address(name)),
                Err(_) => Self::OddPending(name),
            },
        }
    }

    /// Whether it names `user` (them, one of their Groups, or everyone).
    pub fn names(&self, user: &User) -> bool {
        match self {
            Self::User(id) => id.as_str() == user.id.as_str(),
            Self::Group(group) => group.includes(user),
            Self::Everyone => true,
            Self::Pending(_) | Self::OddUser(_) | Self::OddGroup(_) | Self::OddPending(_) => false,
        }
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
    /// A user id, or a word ([`crate::administrators::AddedBy`]).
    pub added_by: String,
    pub added_at: Timestamp,
}

/// An entry from the columns `kind`, `entry_name`, `person_name` (the
/// person's name), `person_email`, `added_by` and `added_at`.
impl FromRow for Entry {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let kind: EntryKind = column(row, "kind")?;
        Ok(Self {
            named: Named::of_stored(kind, column(row, "entry_name")?),
            name: column(row, "person_name")?,
            email: column(row, "person_email")?,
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

/// Which entries a list takes, for the reader of an entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Takes {
    /// A person by id or by email, a Group (an Application's Contributors).
    People,
    /// And everyone (whom an Application is shared with).
    PeopleAndEveryone,
    /// A person by id or by address, a Group; an address must be one
    /// ([`Address`]), since it may be kept as it is (the administrators).
    Administrators,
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
/// is shared with only, and only `true`). The one reader of an entry.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryIn {
    #[serde(default, deserialize_with = "given")]
    user: Option<String>,
    #[serde(default, deserialize_with = "given")]
    group: Option<String>,
    #[serde(default, deserialize_with = "given")]
    email: Option<String>,
    #[serde(default, deserialize_with = "given")]
    everyone: Option<bool>,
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
                Takes::People | Takes::PeopleAndEveryone => {
                    "everyone cannot be a Contributor: name a person or a Group"
                }
            }));
        }
        match (user, group, email, everyone) {
            // Both texts passed `fits_text` above, which is the rule of both
            // types: the refusal is the one that check makes.
            (Some(id), None, None, false) => UserId::from_owned(id)
                .map(|id| Asked::Entry(Named::User(id)))
                .map_err(|_| EntryProblem::Bounds { member: "user" }),
            (None, Some(group), None, false) => Group::from_owned(group)
                .map(|group| Asked::Entry(Named::Group(group)))
                .map_err(|_| EntryProblem::Bounds { member: "group" }),
            (None, None, Some(email), false) => {
                if takes == Takes::Administrators && Address::check(&email).is_err() {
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

/// What an entry names: `user`, `group`, `everyone: true`, or a pending
/// address (`email` beside it in [`EntryView`], and `pending: true`), one
/// of them.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct NamedView<'a> {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user: Option<Cow<'a, str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<Cow<'a, str>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub everyone: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending: Option<bool>,
}

impl<'a> NamedView<'a> {
    pub fn of(named: &'a Named) -> Self {
        let mut view = Self {
            user: None,
            group: None,
            everyone: None,
            pending: None,
        };
        match named {
            Named::User(id) => view.user = Some(Cow::Borrowed(id.as_str())),
            Named::OddUser(id) => view.user = Some(Cow::Borrowed(id.as_str())),
            Named::Group(group) => view.group = Some(Cow::Borrowed(group.as_str())),
            Named::OddGroup(group) => view.group = Some(Cow::Borrowed(group.as_str())),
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

/// An entry of a list as the API answers it, wherever it is answered (the
/// API, the tool, the log): what it names; a person's `name` and `email`
/// (each null when not known), or a pending entry's address in `email`;
/// who added it and when. The one writer of an entry, which the tool reads
/// back.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub struct EntryView<'a> {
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
    pub added_by: Cow<'a, str>,
    pub added_at: Timestamp,
}

impl<'a> EntryView<'a> {
    pub fn of(entry: &'a Entry) -> Self {
        let person = entry.named.is_person();
        let text = |text: &'a Option<String>| text.as_deref().map(Cow::Borrowed);
        let email = if entry.named.is_pending() {
            Some(Some(Cow::Borrowed(entry.named.stored_name())))
        } else {
            person.then(|| text(&entry.email))
        };
        Self {
            named: NamedView::of(&entry.named),
            name: person.then(|| text(&entry.name)),
            email,
            added_by: Cow::Borrowed(&entry.added_by),
            added_at: entry.added_at,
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
}

words! {
    /// The lists that keep a pending address, as the log names them.
    PendingList {
        Administrators => "administrators",
    }
}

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
pub struct Bound {
    pub generation: i64,
    pub named: Vec<Named>,
}

/// One pending entry of the administrators' list that a sign-in's address
/// names: its row.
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

/// Binds the pending entries the sign-in's address names, in `client`'s
/// transaction (the one that writes the person's record, after it is
/// written): a pending entry of the address, letter case ignored, becomes
/// the person's entry in the same place, with the same `added_by` and
/// `added_at`; when the person is on the list already, the pending entry
/// goes. Nothing when the token brought no address, nor when the provider
/// says it did not check it (said in the log at a sign-in). The
/// administrators' list as it is after, when an entry was bound.
///
/// What it costs a sign-in that binds nothing: one indexed read
/// (`administrators_pending`). One that binds takes the list's lock row,
/// so bindings and changes of the list take turns.
pub async fn bind_at_sign_in<C: Prepared>(
    client: &C,
    person: &SignedInPerson<'_>,
    when: When,
) -> Result<Option<Bound>, DbError> {
    let Some(email) = person.email else {
        return Ok(None);
    };
    let pending = client
        .query_opt(
            "SELECT id, name FROM administrators WHERE kind = 'email' AND lower(name) = lower($1)",
            &[&email],
        )
        .await?;
    if pending.is_none() {
        return Ok(None);
    }
    if person.verified == Verified::No {
        if when == When::SignIn {
            log::report(&PendingEmailNotBound {
                list: PendingList::Administrators,
                user: person.user.as_str(),
                email,
                reason: NotBound::NotVerified,
            });
        }
        return Ok(None);
    }
    // The list's lock, then the pending entry read again under it: a change
    // or another binding of the same address may have come first.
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
    log::report(&PendingEmailBound {
        list: PendingList::Administrators,
        user: person.user.as_str(),
        email: &pending.name,
    });
    Ok(Some(Bound { generation, named }))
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
        user: &'a str,
        email: &'a str,
    }
}

log::record_type! {
    /// A pending address of a list was not bound at a sign-in that brought
    /// it, and why.
    PendingEmailNotBound<'a> = "pending-email-not-bound", Warn {
        list: PendingList,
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
        assert!(!stored.names(&User::new("p".into(), Vec::new())));
    }

    #[test]
    fn the_records_are_written_as_the_contract_says() {
        pin(
            &PendingEmailBound {
                list: PendingList::Administrators,
                user: "u",
                email: "a@x",
            },
            Severity::Info,
            r#"{"email":"a@x","event":"pending-email-bound","list":"administrators","time_ms":0,"user":"u"}"#,
        );
        pin(
            &PendingEmailNotBound {
                list: PendingList::Administrators,
                user: "u",
                email: "a@x",
                reason: NotBound::NotVerified,
            },
            Severity::Warn,
            r#"{"email":"a@x","event":"pending-email-not-bound","list":"administrators","reason":"not-verified","time_ms":0,"user":"u"}"#,
        );
    }
}
