use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use crate::open::Open;
use authz::AccessLevel;
use serde::{Deserialize, Serialize};

use crate::origin::RESERVED_NAMES;
use crate::own_db::Migration;
use crate::platform_db::DbError;
use crate::resources::ResourceKind;
use crate::user::User;

/// Why a name cannot be an Application's.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub enum NameProblem {
    /// Not a lower-case DNS label of 1 to 63 characters, or `xn--...`.
    #[error("not a lower-case DNS label of 1 to 63 characters, and not xn--")]
    Invalid,
    /// One of [`RESERVED_NAMES`].
    #[error("one of the platform's own names")]
    Reserved,
}

/// Whether `label` is a lower-case DNS label: 1 to 63 lower-case letters,
/// digits and hyphens, not starting or ending with a hyphen.
pub fn is_dns_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// An Application's name is its subdomain (ADR 0011): a lower-case DNS
/// label, not punycode (`xn--`, which could decode to a look-alike), and
/// not one of the platform's own.
pub fn check_name(name: &str) -> Result<(), NameProblem> {
    if !is_dns_label(name) || name.starts_with("xn--") {
        Err(NameProblem::Invalid)
    } else if RESERVED_NAMES.contains(&name) {
        Err(NameProblem::Reserved)
    } else {
        Ok(())
    }
}

/// The Resources a Version declares, with the kind and the Access level of
/// each: what the Authorization decision reads.
pub type Declared = BTreeMap<String, Declaration>;

/// One Resource a Version declares: its kind and its Access level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Declaration {
    pub kind: ResourceKind,
    pub level: AccessLevel,
}

/// The Version that serves an Application: what the Request runner runs.
/// Shared, never copied, between the registry and the requests running it.
#[derive(Debug)]
pub struct Serving {
    pub application: Arc<str>,
    pub version: u64,
    /// One classic script that registers
    /// `globalThis.default = { fetch(request, ctx) }`.
    pub bundle: Arc<str>,
    /// Its Declared access.
    pub declared: Arc<Declared>,
}

/// The most Contributors an Application has.
pub const MAX_CONTRIBUTORS: i64 = 100;

/// The most entries of whom an Application is shared with.
pub const MAX_SHARED_WITH: i64 = 1000;

/// An Application's two lists as memory holds them, for deciding who may
/// open it: whom they name, both lists together, since either opens. At
/// most 1,100 names (100 Contributors and 1,000 shared with) of at most
/// 256 bytes each, so a few hundred kilobytes per Application at worst.
/// Deciding costs a lookup for the User's id and one for each of their
/// Groups, whatever the length of the lists.
#[derive(Debug, Default)]
pub struct Lists {
    /// The Application's `lists_generation` this was read at.
    pub(super) generation: i64,
    pub(super) users: HashSet<String>,
    pub(super) groups: HashSet<String>,
    pub(super) everyone: bool,
}

impl Lists {
    /// The lists of `record`, as of `generation`.
    pub(super) fn of(record: &ApplicationRecord) -> Self {
        let mut lists = Self {
            generation: record.generation,
            ..Self::default()
        };
        for entry in record.contributors.iter().chain(&record.shared_with) {
            lists.add(&entry.named);
        }
        lists
    }

    pub(super) fn add(&mut self, named: &Named) {
        match named {
            // Copied: memory keeps its own lists; once per entry each time
            // a list changes (at most 1,100), never at a request.
            Named::User(id) => {
                self.users.insert(id.clone());
            }
            Named::Group(group) => {
                self.groups.insert(group.clone());
            }
            Named::Everyone => self.everyone = true,
        }
    }

    /// Whether they name `user`: their id, one of their Groups, or
    /// everyone.
    fn open_to(&self, user: &User) -> bool {
        self.everyone
            || self.users.contains(&user.id)
            || user.groups.iter().any(|g| self.groups.contains(g))
    }
}

/// What memory holds of an Application it knows: its two lists and the
/// Version that serves it, each as of the generation it was written or
/// read at. Replaced whole, never changed in place.
#[derive(Debug)]
pub struct Kept {
    pub(super) lists: Arc<Lists>,
    pub(super) serving: Option<Arc<Serving>>,
    /// The Application's `serving_generation` `serving` is of.
    pub(super) serving_generation: i64,
    /// Whether a Platform administrator has disabled it.
    pub(super) disabled: bool,
    /// The Application's `disabled_generation` `disabled` is of.
    pub(super) disabled_generation: i64,
}

impl Kept {
    /// Whether `user` may open it: a Contributor, or shared with them.
    pub fn opens(&self, user: &User) -> bool {
        self.lists.open_to(user)
    }

    /// The Version that serves it, if one does.
    pub fn serving(&self) -> Option<&Arc<Serving>> {
        self.serving.as_ref()
    }

    /// Whether a Platform administrator has disabled it.
    pub fn disabled(&self) -> bool {
        self.disabled
    }

    /// The same, with `lists` in place of its lists.
    pub(super) fn with_lists(&self, lists: Lists) -> Self {
        Self {
            lists: Arc::new(lists),
            serving: self.serving.as_ref().map(Arc::clone),
            ..*self
        }
    }
}

/// The generations a forgotten Application must be read back at, at
/// least: the highest memory held or a write reported since.
#[derive(Clone, Copy, Debug, Default)]
pub struct Seen {
    pub(super) lists: i64,
    pub(super) serving: i64,
    pub(super) disabled: i64,
}

/// What stops the requests in flight to one Application when it is
/// disabled (blackbox/CONTRACT.md, "What Platform administrators see and
/// stop: Requests in flight"). A request takes the Application's one with
/// what memory holds of it ([`Registry::find_for_request`]); memory fires
/// it when it puts a disabled state in, after the database committed it and
/// before the disable is answered. Once fired it stays fired: the
/// Application gets a new one when memory next holds it enabled. One value
/// (a `watch`), so nothing queues.
#[derive(Debug)]
pub struct Stop {
    fired: tokio::sync::watch::Sender<bool>,
}

impl Default for Stop {
    fn default() -> Self {
        Self {
            fired: tokio::sync::watch::Sender::new(false),
        }
    }
}

impl Stop {
    pub(super) fn fire(&self) {
        self.fired.send_replace(true);
    }

    /// Whether it has been fired: the Application was disabled.
    pub fn is_stopped(&self) -> bool {
        *self.fired.borrow()
    }

    /// Ends once it has been fired.
    pub async fn stopped(&self) {
        let mut fired = self.fired.subscribe();
        if fired.wait_for(|fired| *fired).await.is_err() {
            // The sender is `self`'s and lives as long as this borrow: not
            // reached. Never taken as a stop.
            std::future::pending::<()>().await;
        }
    }
}

/// What memory holds of an Application.
#[derive(Debug)]
pub enum Held {
    Known(Arc<Kept>),
    /// Forgotten: a write's answer was lost and it could not be read back.
    /// `epoch` tells a read-back begun before this forgetting from one
    /// begun after.
    Unknown {
        seen: Seen,
        epoch: u64,
    },
}

/// An Application as memory has it now.
#[derive(Debug)]
pub enum Found {
    Known(Arc<Kept>),
    /// Memory does not know it now: it must be read back.
    NotKnown,
    /// Memory holds no Application of that name.
    NoSuchApplication,
}

/// What memory held when a read-back began.
#[derive(Clone, Copy)]
pub(super) enum Began {
    Nothing,
    Known,
    Unknown(u64),
}

/// Which of an Application's two lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum List {
    /// Who may change and deploy it.
    Contributors,
    /// Who may open it.
    SharedWith,
}

impl List {
    /// The list's name in the platform database.
    pub(super) fn stored(self) -> &'static str {
        match self {
            Self::Contributors => "contributors",
            Self::SharedWith => "shared_with",
        }
    }

    /// The list a stored word names, exactly as [`List::stored`] writes it.
    fn of_stored(word: &str) -> Result<Self, DbError> {
        match word {
            "contributors" => Ok(Self::Contributors),
            "shared_with" => Ok(Self::SharedWith),
            _ => Err(DbError::unexpected("an entry of an unknown list")),
        }
    }

    /// The most entries it holds.
    pub(super) fn bound(self) -> i64 {
        match self {
            Self::Contributors => MAX_CONTRIBUTORS,
            Self::SharedWith => MAX_SHARED_WITH,
        }
    }
}

impl<'a> tokio_postgres::types::FromSql<'a> for List {
    /// A column of text (`application_entries.list`), read through
    /// [`List::of_stored`]: the one place its words are read.
    fn from_sql(
        ty: &tokio_postgres::types::Type,
        raw: &'a [u8],
    ) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        let word = <&str as tokio_postgres::types::FromSql>::from_sql(ty, raw)?;
        Ok(Self::of_stored(word)?)
    }

    fn accepts(ty: &tokio_postgres::types::Type) -> bool {
        <&str as tokio_postgres::types::FromSql>::accepts(ty)
    }
}

/// What kind of name an entry holds, as `application_entries.kind` stores it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EntryKind {
    User,
    Group,
    Everyone,
}

impl EntryKind {
    fn of_stored(word: &str) -> Result<Self, DbError> {
        match word {
            "user" => Ok(Self::User),
            "group" => Ok(Self::Group),
            "everyone" => Ok(Self::Everyone),
            _ => Err(DbError::unexpected("an entry of a list of an unknown kind")),
        }
    }
}

impl<'a> tokio_postgres::types::FromSql<'a> for EntryKind {
    /// A column of text, read through [`EntryKind::of_stored`]: the one place
    /// its words are read.
    fn from_sql(
        ty: &tokio_postgres::types::Type,
        raw: &'a [u8],
    ) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        let word = <&str as tokio_postgres::types::FromSql>::from_sql(ty, raw)?;
        Ok(Self::of_stored(word)?)
    }

    fn accepts(ty: &tokio_postgres::types::Type) -> bool {
        <&str as tokio_postgres::types::FromSql>::accepts(ty)
    }
}

/// What an entry of a list names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Named {
    /// A person, by their user id.
    User(String),
    /// A Group.
    Group(String),
    /// Every User who can sign in (shared with only).
    Everyone,
}

impl Named {
    /// The kind and the name as stored.
    pub(super) fn stored(&self) -> (&'static str, &str) {
        match self {
            Self::User(id) => ("user", id),
            Self::Group(group) => ("group", group),
            Self::Everyone => ("everyone", ""),
        }
    }

    pub(super) fn of_stored(kind: EntryKind, name: String) -> Self {
        match kind {
            EntryKind::User => Self::User(name),
            EntryKind::Group => Self::Group(name),
            EntryKind::Everyone => Self::Everyone,
        }
    }

    /// Whether it names `user` (them, one of their Groups, or everyone).
    pub fn names(&self, user: &User) -> bool {
        match self {
            Self::User(id) => *id == user.id,
            Self::Group(group) => user.is_in(group),
            Self::Everyone => true,
        }
    }
}

/// An entry of one of an Application's lists, as kept.
#[derive(Debug)]
pub struct Entry {
    pub named: Named,
    /// A person's name and email as last read at their sign-in; `None` for
    /// someone who never signed in here, and for a Group or everyone.
    pub name: Option<String>,
    pub email: Option<String>,
    pub added_by: String,
    /// RFC 3339, UTC.
    pub added_at: String,
}

/// An Application as the registry reports it.
#[derive(Debug)]
pub struct ApplicationRecord {
    /// The generation of its lists (`lists_generation`).
    pub generation: i64,
    pub name: String,
    pub description: Option<String>,
    /// In the order they were added.
    pub contributors: Vec<Entry>,
    /// In the order they were added.
    pub shared_with: Vec<Entry>,
    pub serving_version: Option<u64>,
    /// The highest-numbered Version; `None` when there is none.
    pub latest_version: Option<u64>,
    pub created_by: String,
    /// RFC 3339, UTC.
    pub created_at: String,
    /// Since when, and by whom, it is disabled; `None` when it is not.
    pub disabled: Option<Disabled>,
}

/// A disable in force: when it was made (RFC 3339, UTC) and by which
/// Platform administrator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disabled {
    pub since: String,
    pub by: String,
}

impl ApplicationRecord {
    /// Whether `user` is one of its Contributors (by their id or a Group).
    pub fn is_contributor(&self, user: &User) -> bool {
        self.contributors.iter().any(|e| e.named.names(user))
    }

    /// Whether `user` can open it: a Contributor, or shared with them.
    pub fn can_open(&self, user: &User) -> bool {
        self.is_contributor(user) || self.shared_with.iter().any(|e| e.named.names(user))
    }
}

/// An Application as a list of them shows it.
#[derive(Debug)]
pub struct ListedApplication {
    pub name: String,
    pub description: Option<String>,
    pub serving_version: Option<u64>,
    /// Whether the User the list is for is a Contributor of it.
    pub contributor: bool,
    /// Since when it is disabled; `None` when it is not.
    pub disabled_since: Option<String>,
}

/// Which of the Applications a User contributes to or can open
/// [`Registry::listed_for`] reads.
#[derive(Clone, Copy, Debug)]
pub enum Listing {
    /// Every one, by name (`GET /v1/applications`).
    All,
    /// Those they are a Contributor of first, then the others, each group
    /// by name; `limit` of them from the `offset`-th on (the Dashboard).
    Paged { limit: i64, offset: i64 },
}

/// What the Dashboard shows of an Application besides its place in a list
/// ([`Registry::shown`]).
#[derive(Debug)]
pub struct ShownApplication {
    /// What its serving Version declares; empty when none serves.
    pub declared: Declared,
    /// How many Contributors it has.
    pub contributors_count: i64,
    /// Its first Contributors, in the order of the list.
    pub contributors: Vec<ShownPerson>,
}

/// A Contributor as the Dashboard's list shows them: what the entry names,
/// and a person's name and email as last read at their sign-in.
#[derive(Debug)]
pub struct ShownPerson {
    pub named: Named,
    pub name: Option<String>,
    pub email: Option<String>,
}

/// What wrote the lists memory is given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ListsWrittenBy {
    /// The Application's creation.
    Creation,
    /// A change of a list of an Application that existed.
    Change,
}

/// What a write whose answer was lost was made on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LostWrite {
    /// An Application the database has.
    OfExisting,
    /// A creation, or an Application the database does not have: adds
    /// nothing to memory.
    OfCreation,
}

/// What a Platform administrator does to an Application, or what memory is
/// told its disabled state came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Switch {
    /// Disables it.
    Disable,
    /// Enables it.
    Enable,
}

/// Where a User stands with an Application, by its two lists. A
/// Contributor can open it too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// On its list of Contributors.
    Contributor,
    /// Not a Contributor, and it is shared with them. No reader asks for it
    /// today; it is kept because the three are the truth of the row.
    Opens,
    /// Neither.
    Neither,
}

impl Standing {
    pub fn is_contributor(self) -> bool {
        self == Self::Contributor
    }
}

/// What is asked to be added or removed: an entry, or a person by the
/// email the platform last read of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Asked {
    Entry(Named),
    Email(String),
}

/// A change of one list: made whole or not at all.
#[derive(Debug)]
pub struct Change {
    pub list: List,
    pub add: Vec<Asked>,
    pub remove: Vec<Asked>,
}

/// What a change of a list came to.
#[derive(Debug)]
pub enum Changed {
    /// Made: the Application as it is after, and what was added and
    /// removed (each as kept), in order. Both empty when nothing changed.
    Changed {
        application: Box<ApplicationRecord>,
        added: Vec<Entry>,
        removed: Vec<Entry>,
    },
    NoSuchApplication,
    NotAContributor,
    /// Nobody who signed in here has this email.
    UnknownEmail(String),
    /// More than one person has it.
    AmbiguousEmail(String),
    /// The same person in `add` and in `remove`, once the emails are
    /// resolved: by their id on one side and by email on the other.
    SameInBoth(String),
    /// The change would leave no Contributor: the entries it removed.
    LastContributor(Vec<Entry>),
    /// The list would pass its bound: the entries it added.
    TooMany(Vec<Entry>),
}

/// A Version as the registry reports it; the bundle itself is not in it.
#[derive(Debug)]
pub struct VersionRecord {
    pub application: String,
    pub number: u64,
    pub declared_access: Open,
    pub git_commit: String,
    pub bundle_sha256: String,
    /// `[ { name, sha256 } ]`, in order.
    pub migrations: Open,
    /// `{ "<resource>": "sha256:<hex>" }`: the fingerprint of each shared
    /// structure it was built against; `{}` for a Version sent without.
    pub structures: Open,
    pub created_by: String,
    /// RFC 3339, UTC.
    pub created_at: String,
}

/// What a Version is sent with.
#[derive(Debug)]
pub struct NewVersion {
    pub bundle: String,
    pub declared_access: DeclaredAccess,
    pub git_commit: String,
    /// The Application's whole history of migrations, in order.
    pub migrations: Vec<Migration>,
    /// The fingerprint of each shared structure it was built against, by
    /// Resource (each one it declares, as the API checked).
    pub structures: BTreeMap<String, String>,
}

/// The Resources a Version declares it uses, and how. Read by the API,
/// which refuses a Resource named twice.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DeclaredAccess {
    pub resources: BTreeMap<String, Resource>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Resource {
    /// A Declaration stored before Storage existed has none (absent or
    /// null): it is a database's.
    #[serde(default = "database", deserialize_with = "kind_or_database")]
    pub kind: ResourceKind,
    pub access: Access,
}

/// The kind a stored Declaration without one has.
fn database() -> ResourceKind {
    ResourceKind::Postgres
}

/// A kind that is null is a database's, as one that is absent.
fn kind_or_database<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<ResourceKind, D::Error> {
    Ok(Option::<ResourceKind>::deserialize(deserializer)?.unwrap_or_else(database))
}

/// One entry of a stored Declared access, read so that one that cannot be
/// read (a non-object, an unknown kind or access word) is `None` and the
/// others are still read.
struct StoredEntry(Option<Resource>);

impl<'de> Deserialize<'de> for StoredEntry {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Held open once so that a failed read leaves the others readable:
        // bounded by the one stored Declaration, read when a row loads.
        let open = crate::open::Open::deserialize(deserializer)?;
        Ok(Self(
            open.to::<crate::open::ObjectOnly<Resource>>()
                .ok()
                .map(|only| only.0),
        ))
    }
}

/// A Declared access as stored: `resources` may be missing.
#[derive(Deserialize)]
struct StoredDeclared {
    #[serde(default)]
    resources: BTreeMap<String, StoredEntry>,
}

impl DeclaredAccess {
    /// The Declared access as stored, read back: the ONE reader of a stored
    /// Declaration, for the serving path ([`declared_of`]) and for what is
    /// shown to administrators. A Resource whose entry cannot be read is
    /// left out: it is then not declared, and so refused. A kind not stored
    /// (none was, before Storage) is `postgres`. What is not a Declaration
    /// at all declares nothing.
    pub fn stored<'de, D: serde::Deserializer<'de>>(stored: D) -> Self {
        StoredDeclaration::deserialize(stored)
            .map(|read| read.0)
            .unwrap_or_default()
    }
}

/// A Declared access as a row holds it (a `jsonb` column), read as
/// [`DeclaredAccess::stored`] reads it: whatever the column holds, it is a
/// Declaration (an empty one when it is not one).
#[derive(Debug, Default)]
pub(crate) struct StoredDeclaration(DeclaredAccess);

impl<'de> Deserialize<'de> for StoredDeclaration {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // Held open once, so that a value that is no Declaration declares
        // nothing instead of failing the row: bounded by the one stored
        // Declaration, read when a row loads.
        let open = Open::deserialize(deserializer)?;
        let read = open
            .to::<crate::open::ObjectOnly<StoredDeclared>>()
            .ok()
            .map(|only| only.0);
        Ok(Self(DeclaredAccess {
            resources: read
                .into_iter()
                .flat_map(|read| read.resources)
                .filter_map(|(name, entry)| entry.0.map(|resource| (name, resource)))
                .collect(),
        }))
    }
}

impl StoredDeclaration {
    /// The Access level of each Resource it declares.
    pub(crate) fn levels(&self) -> Declared {
        self.0.levels()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Access {
    Structure,
    Read,
    Write,
}

impl Access {
    /// The word on the wire: what serde writes.
    #[must_use]
    pub fn word(self) -> &'static str {
        match self {
            Self::Structure => "structure",
            Self::Read => "read",
            Self::Write => "write",
        }
    }
}

impl From<AccessLevel> for Access {
    fn from(level: AccessLevel) -> Self {
        match level {
            AccessLevel::Structure => Self::Structure,
            AccessLevel::Read => Self::Read,
            AccessLevel::Write => Self::Write,
        }
    }
}

impl From<Access> for AccessLevel {
    fn from(access: Access) -> Self {
        match access {
            Access::Structure => Self::Structure,
            Access::Read => Self::Read,
            Access::Write => Self::Write,
        }
    }
}

impl DeclaredAccess {
    /// Each declared Resource's Access level.
    pub(super) fn levels(&self) -> Declared {
        self.resources
            .iter()
            .map(|(name, resource)| {
                (
                    name.clone(),
                    Declaration {
                        kind: resource.kind,
                        level: resource.access.into(),
                    },
                )
            })
            .collect()
    }
}

/// What the Authorization decision reads of a stored Declared access
/// ([`DeclaredAccess::stored`]).
#[cfg(test)]
pub(crate) fn declared_of<'de, D: serde::Deserializer<'de>>(stored: D) -> Declared {
    DeclaredAccess::stored(stored).levels()
}

/// What creating an Application came to.
#[derive(Debug)]
pub enum Created {
    Created(Box<ApplicationRecord>),
    NameTaken,
}

/// What going back came to.
#[derive(Debug)]
pub enum WentBack {
    /// Version `to` serves now, in place of `from`.
    WentBack {
        /// The migrations the latest Version has and `to` has not, in order.
        migrations_not_undone: Vec<String>,
    },
    /// The serving Version is not `from`: this one serves (or none).
    ServingChanged(Option<u64>),
    /// `from` serves and there is no Version before it.
    NoPreviousVersion,
}

/// What sending a Version came to.
#[derive(Debug)]
pub enum Sent {
    Sent(VersionRecord),
    NoSuchApplication,
    NotAContributor,
    /// Its migrations do not continue the previous Version's.
    Diverged,
    /// A migration failed in the database; nothing was applied or recorded.
    MigrationFailed {
        migration: String,
        code: String,
        message: String,
        /// The Version that was serving when it was sent, if one was.
        serving: Option<u64>,
    },
    /// A migration broke a rule of the platform's; nothing was applied or
    /// recorded.
    MigrationRefused {
        migration: String,
        rule: &'static str,
        message: String,
        /// The Version that was serving when it was sent, if one was.
        serving: Option<u64>,
    },
    /// Too many Versions are being sent at once in the program: nothing of
    /// this one was begun.
    Busy,
    /// The own database could not be made ready or reached: the step, and
    /// why (with Postgres's SQLSTATE if it gave one).
    OwnDatabaseUnavailable {
        step: crate::own_db::Step,
        cause: crate::platform_db::Cause,
    },
    /// The Application's own database is not served (no key, a value that
    /// does not open, a row still in clear): nothing of this Version was
    /// applied or recorded.
    OwnDatabaseNotServed,
    /// The program has no installation's key, and this Application has no
    /// own database: a first Version is refused `409` `no-secret-key`, and
    /// nothing of it is kept.
    NoSecretKey,
}

#[cfg(test)]
mod access_tests {
    use authz::AccessLevel;

    use super::Access;

    /// Each Access level has one word, written by serde and by `word`, and
    /// the Authorization decision's level converts both ways.
    #[test]
    fn an_access_is_the_decisions_level_and_one_word() {
        for (access, level, word) in [
            (Access::Structure, AccessLevel::Structure, "structure"),
            (Access::Read, AccessLevel::Read, "read"),
            (Access::Write, AccessLevel::Write, "write"),
        ] {
            assert_eq!(AccessLevel::from(access), level);
            assert_eq!(Access::from(level), access);
            assert_eq!(access.word(), word);
            assert_eq!(
                serde_json::to_value(access).expect("written"),
                serde_json::json!(word)
            );
            assert_eq!(crate::resources::level_name(level), word);
            assert_eq!(crate::resources::level_of(word), Some(level));
            assert_eq!(
                crate::resources::level_of(word).map(Access::from),
                Some(access)
            );
        }
    }
}

#[cfg(test)]
mod stored_declared_tests {
    use authz::AccessLevel;
    use serde_json::json;

    use super::{Declaration, DeclaredAccess, Resource, declared_of};
    use crate::resources::ResourceKind;

    fn rows() -> serde_json::Value {
        json!({"resources": {
            "a_no_kind": {"access": "read"},
            "b_null_kind": {"kind": null, "access": "write"},
            "c_storage": {"kind": "storage", "access": "structure"},
            "d_unknown_kind": {"kind": "redis", "access": "read"},
            "e_bad_access": {"kind": "postgres", "access": "root"},
            "f_not_an_object": 7,
            "g_extra": {"kind": "postgres", "access": "read", "note": [1]},
            "h_no_access": {"kind": "storage"},
            "i_kind_is_a_number": {"kind": 5, "access": "read"},
            "j_array_entry": ["postgres", "write"],
            "k_array_of_one": [{"access": "write"}]}})
    }

    /// What the serving path keeps of old rows: the readable entries, with
    /// the kind a database's where there is none.
    #[test]
    fn the_serving_path_keeps_the_readable_entries() {
        let declared = declared_of(rows());
        let words: Vec<(&str, ResourceKind, AccessLevel)> = declared
            .iter()
            .map(|(name, Declaration { kind, level })| (name.as_str(), *kind, *level))
            .collect();
        assert_eq!(
            words,
            vec![
                ("a_no_kind", ResourceKind::Postgres, AccessLevel::Read),
                ("b_null_kind", ResourceKind::Postgres, AccessLevel::Write),
                ("c_storage", ResourceKind::Storage, AccessLevel::Structure),
                ("g_extra", ResourceKind::Postgres, AccessLevel::Read),
            ]
        );
    }

    /// What administrators are shown is the same read: the same names, the
    /// same kinds and levels.
    #[test]
    fn what_administrators_see_is_the_same_read() {
        let shown = DeclaredAccess::stored(rows());
        let names: Vec<&str> = shown.resources.keys().map(String::as_str).collect();
        assert_eq!(names, ["a_no_kind", "b_null_kind", "c_storage", "g_extra"]);
        assert_eq!(shown.levels(), declared_of(rows()));
        let Resource { kind, .. } = &shown.resources["b_null_kind"];
        assert_eq!(*kind, ResourceKind::Postgres);
    }

    /// A sequence is not an object: serde's derived readers take one as a
    /// struct's members in order, and an entry or a Declaration stored so
    /// grants nothing.
    #[test]
    fn a_sequence_declares_nothing_at_either_level() {
        for stored in [
            json!([{"a": {"access": "read"}}]),
            json!([{"a": {"access": "read"}}, 1]),
            json!({"resources": [{"access": "read"}]}),
        ] {
            assert!(declared_of(&stored).is_empty(), "{stored}");
            assert!(DeclaredAccess::stored(&stored).resources.is_empty());
        }
        let entry = json!({"resources": {"a": ["postgres", "write"], "b": ["storage", "read"]}});
        assert!(declared_of(&entry).is_empty());
    }

    #[test]
    fn what_is_not_a_declaration_declares_nothing() {
        for stored in [
            json!({}),
            json!({"resources": null}),
            json!({"resources": []}),
            json!([]),
            json!(null),
            json!("x"),
        ] {
            assert!(declared_of(&stored).is_empty(), "{stored}");
            assert!(DeclaredAccess::stored(&stored).resources.is_empty());
        }
    }
}
