use crate::platform_groups::{Membership, Reach};
use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use crate::calendar::Timestamp;
use crate::open::Open;
use authz::AccessLevel;
use serde::{Deserialize, Serialize};

use crate::own_db::Migration;
use crate::resource_name::Group;
use crate::resources::ResourceKind;
use crate::user::{User, UserId};

pub use crate::application_name::{ApplicationName, NameProblem, is_dns_label};

/// One snapshot of both namespaces, shared by the requests of a Version.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Declared {
    pub resources: BTreeMap<String, Declaration>,
    pub(crate) secrets: crate::resource_name::Names,
    pub(crate) jobs: crate::resource_name::Names,
}

impl Declared {
    pub(crate) fn iter(&self) -> std::collections::btree_map::Iter<'_, String, Declaration> {
        self.resources.iter()
    }

    pub fn is_empty(&self) -> bool {
        self.resources.is_empty() && self.secrets.is_empty() && self.jobs.is_empty()
    }
}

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
    /// Shared with every request running it (`ApplicationName`'s text is an
    /// `Arc`'s).
    pub application: crate::application_name::ApplicationName,
    pub version: u64,
    /// One classic script that registers
    /// `globalThis.default = { fetch(request, ctx) }`.
    pub bundle: Arc<str>,
    /// Its Declared access.
    pub declared: Arc<Declared>,
    /// Its static files, when it has any: matched in memory at each
    /// request (blackbox/CONTRACT.md, "Static files").
    pub site: Option<Arc<crate::static_site::Site>>,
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
/// Groups, whatever the length of the lists, and one look-up of membership
/// for each Group of the platform the lists name.
#[derive(Debug, Default)]
pub struct Lists {
    /// The Application's `lists_generation` this was read at.
    pub(super) generation: i64,
    pub(super) users: HashSet<UserId>,
    pub(super) groups: HashSet<Group>,
    /// The Groups of the platform named.
    pub(super) platform_groups: Vec<Group>,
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
            Named::PlatformGroup(group) => {
                if !self.platform_groups.contains(group) {
                    self.platform_groups.push(group.clone());
                }
            }
            Named::Everyone => self.everyone = true,
            Named::Pending(_)
            | Named::OddUser(_)
            | Named::OddGroup(_)
            | Named::OddPlatformGroup(_)
            | Named::OddPending(_) => {}
        }
    }

    /// Whether they name `user`: their id, one of their Groups from the
    /// directory, a Group of the platform `membership` says they are in,
    /// or everyone; unknown when only a Group of the platform whose members
    /// memory does not know could.
    fn open_to(&self, user: &User, membership: &Membership) -> Reach {
        if self.everyone
            || self.users.contains(user.id.as_str())
            || user.groups.iter().any(|g| self.groups.contains(g.as_str()))
        {
            return Reach::In;
        }
        let mut reach = Reach::Out;
        let person = membership.person(user.id.as_str());
        for group in &self.platform_groups {
            match person.reach(group) {
                Reach::In => return Reach::In,
                Reach::Unknown => reach = Reach::Unknown,
                Reach::Out => {}
            }
        }
        reach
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
    /// Whether `user` may open it: a Contributor, or shared with them;
    /// unknown while it hangs on the members of a Group of the platform
    /// memory does not know.
    pub fn opens(&self, user: &User, membership: &Membership) -> Reach {
        self.lists.open_to(user, membership)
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

    /// Fires it, as a disable does: for the races below the seam
    /// (`runner::race_tests`).
    #[cfg(test)]
    pub(crate) fn fire_in_tests(&self) {
        self.fire();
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

words! {
    /// Which of an Application's two lists, as `application_entries.list`
    /// stores it.
    List {
        /// Who may change and deploy it.
        Contributors => "contributors",
        /// Who may open it.
        SharedWith => "shared_with",
    }
}

sql_words!(List, "an entry of an unknown list");

impl List {
    /// The most entries it holds.
    pub(super) fn bound(self) -> i64 {
        match self {
            Self::Contributors => MAX_CONTRIBUTORS,
            Self::SharedWith => MAX_SHARED_WITH,
        }
    }
}

pub use crate::who::{Entry, EntryKind, Named};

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
    pub created_at: Timestamp,
    /// Since when, and by whom, it is disabled; `None` when it is not.
    pub disabled: Option<Disabled>,
}

/// A disable in force: when it was made (RFC 3339, UTC) and by which
/// Platform administrator.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Disabled {
    pub since: Timestamp,
    pub by: String,
}

impl ApplicationRecord {
    /// Whether `user` is one of its Contributors (by their id or a Group
    /// of either source): [`Reach::Unknown`] when only an entry naming a
    /// Group of the platform whose members memory does not know could say.
    pub fn contributes(&self, user: &User, membership: &Membership) -> Reach {
        reach_of(self.contributors.iter(), user, membership)
    }

    /// Whether `user` can open it: a Contributor, or shared with them;
    /// unknown as [`ApplicationRecord::contributes`] is.
    pub fn opens_to(&self, user: &User, membership: &Membership) -> Reach {
        reach_of(
            self.contributors.iter().chain(self.shared_with.iter()),
            user,
            membership,
        )
    }
}

/// Whether one of `entries` names `user`: [`Reach::In`] as soon as one
/// does, else unknown when one hangs on members memory does not know.
fn reach_of<'a>(
    entries: impl Iterator<Item = &'a Entry>,
    user: &User,
    membership: &Membership,
) -> Reach {
    let mut reach = Reach::Out;
    let person = membership.person(user.id.as_str());
    for entry in entries {
        match entry.named.reach(user, person) {
            Reach::In => return Reach::In,
            Reach::Unknown => reach = Reach::Unknown,
            Reach::Out => {}
        }
    }
    reach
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
    pub disabled_since: Option<Timestamp>,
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
    /// Not on it.
    NotAContributor,
    /// No entry names them by themselves, a Group from the directory or
    /// everyone, and one names a Group of the platform whose members memory
    /// does not know now: not decided (`503`).
    GroupsUnknown,
}

impl Standing {
    /// Whether they are a Contributor; [`GroupsUnknown`] when that is not
    /// decided now.
    pub fn is_contributor(self) -> Result<bool, GroupsUnknown> {
        match self {
            Self::Contributor => Ok(true),
            Self::NotAContributor => Ok(false),
            Self::GroupsUnknown => Err(GroupsUnknown),
        }
    }
}

/// A decision that names a Group of the platform while memory does not know
/// its members (crate::platform_groups): the API's `503` `unavailable`.
#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error("the members of the Groups of the platform are not known now")]
pub struct GroupsUnknown;

pub use crate::who::Asked;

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
    /// Whether the one asking is a Contributor names a Group of the
    /// platform whose members memory does not know now.
    GroupsUnknown,
    /// More than one person has it.
    AmbiguousEmail(String),
    /// The same person in `add` and in `remove`, once the emails are
    /// resolved: by their id on one side and by email on the other.
    SameInBoth(String),
    /// The change would leave no Contributor: the entries it removed.
    LastContributor(Vec<Entry>),
    /// The list would pass its bound: the entries it added.
    TooMany(Vec<Entry>),
    /// A Group of the platform named that is not there.
    UnknownGroup(Named),
}

/// A Version as the registry reports it; the bundle itself is not in it.
#[derive(Debug)]
pub struct VersionRecord {
    pub application: ApplicationName,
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
    pub created_at: Timestamp,
    /// What it says of its static files, when it has any.
    pub static_files: Option<StaticSummary>,
}

/// What a Version's record says of its static files: what a path that no
/// file answers does, how many files and how many bytes they are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StaticSummary {
    pub not_found: crate::static_site::NotFound,
    pub files: u64,
    pub bytes: u64,
}

/// The static files a Version is sent with: what a path no file answers
/// does, and the files by path, each sent before the Version.
#[derive(Debug)]
pub struct NewStatic {
    pub not_found: crate::static_site::NotFound,
    pub files: Vec<crate::static_site::Listed>,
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
    pub structures: BTreeMap<String, crate::structure::Fingerprint>,
    /// Its static files, when it has any.
    pub static_files: Option<NewStatic>,
}

/// The Resources a Version declares it uses, and how. Read by the API,
/// which refuses a Resource named twice.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DeclaredAccess {
    pub resources: BTreeMap<String, Resource>,
    #[serde(default, skip_serializing_if = "crate::resource_name::Names::absent")]
    pub(crate) secrets: crate::resource_name::Names,
    #[serde(default, skip_serializing_if = "crate::resource_name::Names::absent")]
    pub(crate) jobs: crate::resource_name::Names,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Resource {
    /// A Declaration stored before Storage existed has none (absent or
    /// null): it is a database's.
    #[serde(default = "database", deserialize_with = "kind_or_database")]
    pub kind: ResourceKind,
    pub access: AccessLevel,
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
#[derive(Deserialize)]
#[serde(from = "EntryRead")]
struct StoredEntry(Option<Resource>);

/// What an entry is read as before it is a [`StoredEntry`].
type EntryRead = crate::open::Member<crate::open::ObjectOnly<Resource>>;

impl From<EntryRead> for StoredEntry {
    fn from(read: crate::open::Member<crate::open::ObjectOnly<Resource>>) -> Self {
        Self(read.into_is().map(|only| only.0))
    }
}

/// A Declared access as stored: `resources` may be missing.
#[derive(Deserialize)]
struct StoredDeclared {
    #[serde(default)]
    resources: BTreeMap<String, StoredEntry>,
    #[serde(default)]
    secrets: crate::resource_name::Names,
    #[serde(default)]
    jobs: crate::resource_name::Names,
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
#[derive(Debug, Default, Deserialize)]
#[serde(from = "DeclarationRead")]
pub(crate) struct StoredDeclaration(DeclaredAccess);

/// What the column is read as before it is a [`StoredDeclaration`].
type DeclarationRead = crate::open::Member<crate::open::ObjectOnly<StoredDeclared>>;

impl From<DeclarationRead> for StoredDeclaration {
    /// A value that is no Declaration declares nothing instead of failing
    /// the row.
    fn from(read: crate::open::Member<crate::open::ObjectOnly<StoredDeclared>>) -> Self {
        let Some(crate::open::ObjectOnly(stored)) = read.into_is() else {
            return Self::default();
        };
        Self(DeclaredAccess {
            secrets: stored.secrets,
            jobs: stored.jobs,
            resources: stored
                .resources
                .into_iter()
                .filter_map(|(name, entry)| entry.0.map(|resource| (name, resource)))
                .collect(),
        })
    }
}

impl StoredDeclaration {
    /// The Access level of each Resource it declares.
    pub(crate) fn levels(&self) -> Declared {
        self.0.levels()
    }

    /// The Declared access read.
    pub(crate) fn into_declared(self) -> DeclaredAccess {
        self.0
    }
}

impl DeclaredAccess {
    /// Each declared Resource's Access level.
    pub(super) fn levels(&self) -> Declared {
        let resources = self
            .resources
            .iter()
            .map(|(name, resource)| {
                (
                    name.clone(),
                    Declaration {
                        kind: resource.kind,
                        level: resource.access,
                    },
                )
            })
            .collect();
        // Copied once per serving Version, never per request.
        Declared {
            resources,
            secrets: self.secrets.clone(),
            jobs: self.jobs.clone(),
        }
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
    /// Whether the sender is a Contributor names a Group of the platform
    /// whose members memory does not know now.
    GroupsUnknown,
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
    /// The bundle does not load: nothing was applied or recorded.
    NotLoaded(crate::load::Refusal),
    /// The bundle could not be loaded now: nothing was applied or recorded.
    LoadUnavailable,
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
    /// The list of static files breaks a rule: nothing was made.
    StaticRefused(crate::static_site::Refused),
    /// A file the Version lists is not held for the Application's name (the
    /// first in the list's order): nothing was made.
    StaticFileMissing {
        digest: crate::static_site::Digest,
        path: String,
    },
}

#[cfg(test)]
mod access_tests {
    use authz::AccessLevel;

    /// The words of an Access level are contract (Manifest, API, log, Grants'
    /// column): written by `word` and by serde, read by `of`, as they were.
    #[test]
    fn an_access_level_is_one_word_in_every_place() {
        let words = ["structure", "read", "write"];
        assert_eq!(AccessLevel::ALL.len(), words.len());
        for (level, word) in AccessLevel::ALL.iter().copied().zip(words) {
            assert_eq!(level.word(), word);
            assert_eq!(AccessLevel::of(word), Some(level));
            assert_eq!(
                serde_json::to_value(level).expect("written"),
                serde_json::json!(word)
            );
            assert_eq!(
                serde_json::from_value::<AccessLevel>(serde_json::json!(word)).ok(),
                Some(level)
            );
        }
        assert_eq!(AccessLevel::of("Read"), None);
        assert_eq!(AccessLevel::of(""), None);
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

#[cfg(test)]
mod lists_tests {
    use super::*;

    #[test]
    fn a_stored_name_that_breaks_its_rule_is_kept_as_written_and_names_nobody() {
        let odd_user = Named::of_stored(EntryKind::User, "bad\u{7}id".to_owned());
        let odd_group = Named::of_stored(EntryKind::Group, String::new());
        assert_eq!(odd_user, Named::OddUser("bad\u{7}id".to_owned()));
        assert_eq!(odd_group, Named::OddGroup(String::new()));
        assert_eq!(odd_user.stored_kind(), EntryKind::User);
        assert_eq!(odd_user.stored_name(), "bad\u{7}id");
        assert_eq!(odd_group.stored_kind(), EntryKind::Group);
        assert_eq!(odd_group.stored_name(), "");
        let user = User::new(
            UserId::new("ada").expect("a user id"),
            vec![ProviderGroup::from("")],
        );
        assert_eq!(
            odd_user.reach(
                &user,
                crate::platform_groups::Membership::none().person("u")
            ),
            Reach::Out
        );
        assert_eq!(
            odd_group.reach(
                &user,
                crate::platform_groups::Membership::none().person("u")
            ),
            Reach::Out
        );
        let mut lists = Lists::default();
        lists.add(&odd_user);
        assert!(lists.users.is_empty() && lists.groups.is_empty());
        assert_eq!(
            Named::of_stored(EntryKind::User, "ada".to_owned()),
            Named::User("ada".into())
        );
    }
    use crate::user::{ProviderGroup, UserId};

    fn user(id: &str, groups: &[&str]) -> User {
        User::new(
            UserId::new(id).expect("a user id"),
            groups.iter().map(|g| ProviderGroup::from(*g)).collect(),
        )
    }

    /// `open_to` is a lookup in the hash sets whatever their size: the
    /// answer is the same as a scan's, with 1,100 names in the lists.
    #[test]
    fn a_list_names_a_user_by_id_by_group_or_everyone() {
        use crate::platform_groups::{Membership, Reach};
        let none = Membership::none();
        let mut lists = Lists::default();
        for n in 0..1000 {
            lists.add(&Named::User(format!("user-{n}").as_str().into()));
        }
        lists.add(&Named::Group("builders".into()));
        assert_eq!(lists.open_to(&user("user-999", &[]), &none), Reach::In);
        assert_eq!(lists.open_to(&user("user-1000", &[]), &none), Reach::Out);
        assert_eq!(
            lists.open_to(&user("someone", &["x", "builders"]), &none),
            Reach::In
        );
        assert_eq!(lists.open_to(&user("someone", &["x"]), &none), Reach::Out);
        lists.add(&Named::Everyone);
        assert_eq!(lists.open_to(&user("anyone", &[]), &none), Reach::In);
    }
}
