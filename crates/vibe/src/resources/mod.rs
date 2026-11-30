//! The Resource registry and Grants (ADR 0003): shared databases registered
//! by Platform administrators, and Grants as plain rows of Resource, Group
//! and Access level. No policy engine.
//!
//! Interface: [`Resources::load`] once at start; [`Resources::register`]
//! and [`Resources::grant`] for the API; [`Resources::get`] and
//! [`Resources::list`], which answer from memory, for the Operation gateway
//! and the API.
//!
//! As with Applications and Versions (crate::registry), memory holds every
//! Resource and Grant, and is changed only after the platform database has
//! committed, so operations are decided from memory, also while the
//! platform database cannot be reached. A write of a Grant is one
//! transaction whose first statement takes the Resource's row lock in
//! `FOR NO KEY UPDATE` (the weakest mode that conflicts with the `FOR SHARE`
//! of a read-back; the `FOR KEY SHARE` a foreign key takes does not), held
//! until its commit is done: so the writes of one Resource's Grants take
//! turns, and each takes its revision (from one sequence) under that lock,
//! so a Resource's revisions grow in the order its writes commit. Memory
//! keeps the higher revision of each Group's Grant, so two writes leave
//! memory as the database whatever order they report back in. Every write
//! of a Resource's Grants, a revoke included, also raises the Resource's
//! counter (`resources.grants_revision`) from the same sequence under that
//! lock, and memory keeps the latest: a reading of the row is ordered by
//! the counter, not by the Grants it finds, so a revoke that removed the
//! Grant written last does not leave the Resource unknown.
//!
//! A write of a Grant whose answer is lost may still be made after that
//! answer (its commit on its way): its COMMIT is sent only once the row's
//! lock is held, so if it lands at all it holds the lock from before the
//! answer was lost until it has landed. Memory forgets the Resource's
//! Grants at once ([`Grants::Unknown`]), reading nothing first; an
//! operation that would come to the check of a Grant is then refused
//! `grants-unknown` (crate::gateway), and the refused operation's own task,
//! once it has answered, reads the Grants back ([`Resources::read_back`]):
//! in one transaction, the row's share lock taken without waiting (so
//! while the write is on its way this fails at once), then the Grants read
//! in a second statement, whose snapshot is after the lock. The API's paths
//! that show Grants try the same, and are `503` while it fails. A read-back
//! begun before a forgetting (`epoch`) or whose row's counter is below a
//! revision reported since (`seen`) is not taken. At a start, Resources
//! whose row a write holds are skipped and their Grants held as not known.
//!
//! A Resource registered whose answer is lost may be registered after
//! that answer: nothing is kept of it. An API request that names a Resource
//! memory does not hold reads it ([`Resources::find`]), so it is known from
//! the next such request (registering it again, which is `name-taken`,
//! included).
//!
//! A Resource's connection and logins are held as a [`Connection`], which
//! never prints, and stored as the [`sealed`] module writes them, the one
//! place that knows the stored form: sealed under the installation's key
//! (crate::credentials) and bound to the Resource's id and name, so that a
//! value moved to another row does not open. A database Resource whose
//! stored value opens holds a pool per login (crate::executor): its read
//! pool, its write pool when it was registered with a write login, and its
//! structure pool when it was registered with a structure login (the
//! Structure puller's, crate::structure). A pool connects on first use.
//!
//! A database Resource whose value does not open, a Resource still in the
//! clear form of before (which the sealing at start did not reach), or a
//! platform database from which the key is missing, is **not served**
//! (blackbox/CONTRACT.md, "Resources and Grants in full: At start"): it is
//! in memory with its name, description, owner and contact, and every
//! operation on it is answered `unavailable` without anything sent to any
//! database. The program's log says why for each (`does-not-open`,
//! `not-sealed`, `no-secret-key`), once at start and then at most once a
//! minute for each while it lasts ([`Resource::mention_unserved`]).
//!
//! A Resource is of a kind (blackbox/CONTRACT.md, "Storage"): `postgres`, a
//! shared database as above, or `storage`, a named place of files, whose
//! location (crate::storage::Location) is stored where a database's
//! connection is and which holds its backend (crate::storage::Directory),
//! opened as it is loaded or registered, in place of pools.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use authz::AccessLevel;
use parking_lot::{Mutex, RwLock};

use tokio::sync::Semaphore;
use tokio_postgres::{Client, Row};

use crate::credentials::{NotServed, Vault};
use crate::executor;
use crate::log;
use crate::platform_db::{DbError, FromRow, PlatformDatabase, column, rfc3339};
use crate::storage::{Directory, Files, Location};

use self::connection::sealed;
use self::read_back::GrantOfResource;
use self::resource::{Database, Granted, Grants, Reach, ReportedOnce, Texts, unserved};

words! {
    /// The kinds of Resource there are, as the manifest, the API, the
    /// refusals and the `kind` column write them.
    ResourceKind {
        Postgres => "postgres",
        Storage => "storage",
    }
}

// No CHECK holds the column (`resources.kind`), but only these two words are
// ever written (`register.rs`); one outside them fails the read, it is not
// taken for a database.
sql_words!(
    ResourceKind,
    "a Resource of a kind the program does not know"
);

/// A Resource as [`RESOURCE_COLUMNS!`] read it, before the vault opens its
/// connection ([`Resources::resource_of`]).
pub(crate) struct StoredResource {
    id: i64,
    name: String,
    description: String,
    owner: String,
    contact: String,
    connection: Vec<u8>,
    created_by: String,
    created_at: String,
    kind: ResourceKind,
    grants_revision: i64,
}

impl FromRow for StoredResource {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "id")?,
            name: column(row, "name")?,
            description: column(row, "description")?,
            owner: column(row, "owner")?,
            contact: column(row, "contact")?,
            connection: column(row, "connection")?,
            created_by: column(row, "created_by")?,
            created_at: column(row, "created_at")?,
            kind: column(row, "kind")?,
            grants_revision: column(row, "grants_revision")?,
        })
    }
}

impl FromRow for StoredLevel {
    type Error = DbError;

    /// The column `access`.
    fn from_row(row: &Row) -> Result<Self, DbError> {
        column(row, "access")
    }
}

/// An Access level as a column stores it (`grants.access`): read through
/// `AccessLevel::of`, the one place its words are read; a word it does not
/// know fails the read.
pub(crate) type StoredLevel = crate::words::Stored<AccessLevel>;

/// A text that is no Resource's name.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("not 1 to 63 lower-case letters, digits and underscores, starting with a letter")]
pub struct NotAResourceName;

/// A Resource's name: 1 to 63 lower-case letters, digits and underscores,
/// starting with a letter. The field is private, so a value of this type is
/// a name that passed [`ResourceName::new`], the one place the rule is
/// written.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
#[serde(transparent)]
pub struct ResourceName(String);

impl ResourceName {
    pub fn new(text: &str) -> Result<Self, NotAResourceName> {
        Self::check(text)?;
        Ok(Self(text.to_owned()))
    }

    /// Whether `text` is a Resource's name, without making one (no
    /// allocation): for a test that keeps no proof.
    pub fn check(text: &str) -> Result<(), NotAResourceName> {
        let mut bytes = text.bytes();
        let fits = bytes.next().is_some_and(|b| b.is_ascii_lowercase())
            && text.len() <= crate::platform_db::IDENTIFIER_BYTES
            && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        if fits { Ok(()) } else { Err(NotAResourceName) }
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

impl std::fmt::Display for ResourceName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

sql_name!(ResourceName, ResourceName::new);

impl AsRef<str> for ResourceName {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl<'de> serde::Deserialize<'de> for ResourceName {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Self::new(&text).map_err(serde::de::Error::custom)
    }
}

mod check;
mod connection;
mod grants;
mod read_back;
mod register;
mod resource;
pub use check::{Checked, Evidence, Failure, Warning, WarningReason};
pub use connection::{Connection, DatabaseHost, Login, NotADatabaseHost};
pub use read_back::ReadBack;
pub(crate) use register::ResourceRemoved;
pub(crate) use resource::ResourceLocationChanged;
pub use resource::{GrantEntry, Logins, NewReach, NewResource, PULLS_AT_ONCE, Resource, Unsettled};

/// A change of a Storage Resource's location whose answer was lost: who
/// asked, and the place it was to.
#[derive(Clone, Debug)]
pub(crate) struct PendingLocation {
    pub by: String,
    pub path: std::path::PathBuf,
    /// What the change made in the new directory: its marker and/or its
    /// staging folder. A change found not to have landed removes exactly
    /// those, and nothing that was there before it.
    pub made: crate::storage::Made,
}

/// What changing a Storage Resource's location came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LocationChanged {
    Changed,
    /// The row already holds this place: nothing was written.
    Same,
    /// The row holds another place than the one memory found: nothing was
    /// written.
    ChangedMeanwhile,
    NoSuchResource,
}

/// What removing a Resource came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Removed {
    /// The row and its Grants are gone; `grants` went with it.
    Removed {
        grants: u64,
    },
    NoSuchResource,
}

/// What replacing a Resource's logins came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Replaced {
    /// Stored: the Resource serves by the new logins from now on.
    Replaced,
    NoSuchResource,
    /// The logins found when the request began are not the ones the row
    /// holds: nothing was changed.
    ChangedMeanwhile,
}

/// What registering came to.
#[derive(Debug)]
pub enum Registered {
    Registered(Arc<Resource>),
    NameTaken,
    /// The installation holds the 1,000 Resources it may hold.
    TooMany,
}

/// At most this many Resources are registered.
pub const MAX_RESOURCES: usize = 1_000;

/// What one registration's transaction came to.
enum Inserted {
    /// The row, or none when the name was taken.
    One(Option<Row>),
    TooMany,
}

/// At most this many Grants are held on one Resource
/// (blackbox/CONTRACT.md, "Resources and Grants in full: Grants in full").
pub const MAX_GRANTS: usize = 1_000;

/// The longest a write waits for the Resource's write turn.
const WRITE_TURN_WAIT: Duration = Duration::from_secs(10);

/// The whole of a write of a Resource's row: the 10 seconds of "What
/// Platform administrators see and stop: Bounds and costs".
pub const WRITE_ROW_WAIT: Duration = Duration::from_secs(10);

/// What setting or revoking a Grant changed: `was` is the level the Group
/// held just before, `None` for none.
#[derive(Debug, PartialEq, Eq)]
pub struct GrantChange {
    pub changed: bool,
    pub was: Option<AccessLevel>,
}

/// What writing a Grant came to.
#[derive(Debug, PartialEq, Eq)]
pub enum GrantWritten {
    /// The write is certainly made (or certainly changed nothing).
    Written(GrantChange),
    /// A Grant for a Group that held none, on a Resource that holds
    /// [`MAX_GRANTS`]: nothing was written.
    TooMany,
    NoSuchResource,
    /// The program is still finding the Resource out: nothing was sent.
    Unknown,
    /// Another change of the Resource held its write turn: nothing was
    /// sent.
    Busy,
}

/// What one write of a Grant's transaction came to.
enum WrittenGrant {
    Changed {
        was: Option<AccessLevel>,
        revision: i64,
        granted_at: String,
    },
    Unchanged {
        was: Option<AccessLevel>,
    },
    Revoked {
        was: Option<AccessLevel>,
        revision: i64,
    },
    TooMany,
    NoSuchResource,
}

/// A text that is no Group's name.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("not 1 to 256 bytes of UTF-8 without a control character")]
pub struct NotAGroup;

/// A Group's name, as a Grant holds it: 1 to 256 bytes, no control character.
/// The field is private; [`Group::new`] is the one place the rule is
/// written.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize)]
#[serde(transparent)]
pub struct Group(String);

impl Group {
    pub fn new(text: &str) -> Result<Self, NotAGroup> {
        Self::check(text)?;
        Ok(Self(text.to_owned()))
    }

    /// Whether `text` is a Group, without making one (no allocation).
    pub fn check(text: &str) -> Result<(), NotAGroup> {
        if fits_text(text, 256) {
            Ok(())
        } else {
            Err(NotAGroup)
        }
    }

    /// The Group of a text already owned (what a path's decoding made).
    pub fn from_owned(text: String) -> Result<Self, NotAGroup> {
        Self::check(&text)?;
        Ok(Self(text))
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

impl std::fmt::Display for Group {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

sql_name!(Group, Group::new);

impl AsRef<str> for Group {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl<'de> serde::Deserialize<'de> for Group {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let text = String::deserialize(d)?;
        Self::from_owned(text).map_err(serde::de::Error::custom)
    }
}

pub use crate::user::fits_text;

/// Whether a Resource of `kind` takes `level`: a Storage Resource has
/// read and write only (blackbox/CONTRACT.md, "Storage: Grants on it").
pub fn level_allowed(kind: ResourceKind, level: AccessLevel) -> bool {
    !(kind == ResourceKind::Storage && level == AccessLevel::Structure)
}

pub struct Resources {
    database: Arc<PlatformDatabase>,
    /// The installation's key, as the keys a Resource's connection is
    /// sealed and opened with; `None` when the program was started without
    /// it, and then no database Resource is served.
    vault: Option<Arc<Vault>>,
    limits: executor::Limits,
    /// The file threads Storage Resources' directories are opened on.
    files: Arc<Files>,
    /// The storage root the program was started with, from which each
    /// Storage Resource's directory is reached.
    root: Option<Arc<crate::storage::Root>>,
    /// By name. Held only for a lookup or an insert, never across an await.
    all: RwLock<BTreeMap<String, Arc<Resource>>>,
    /// The number of forgettings of Grants so far, each one's `epoch`.
    forgotten: AtomicU64,
    /// How many Resources in memory have their Grants forgotten now: one
    /// atomic load tells a request whether it has any to read back. Kept
    /// exact: it changes only on a change between known and forgotten,
    /// made under that Resource's `grants` lock in the same critical
    /// section ([`Resource::forget`], [`Resource::install_read`],
    /// [`Resource::let_go`]); a Resource taken out of memory is made
    /// `LetGo` under that lock, and `LetGo` is never forgotten again, so a
    /// write that still holds it cannot count it.
    unknown: AtomicUsize,
    /// The readings of what memory does not know (Applications and
    /// Grants), shared with crate::registry: at most [`READ_BACKS`].
    reading_back: Arc<Semaphore>,
}

/// The most readings of what memory does not know (an Application, a
/// Resource's Grants) at once in the program; one more is not made (what
/// it was for stays not known: a request gets the "meanwhile" answers, and
/// the next one tries again).
pub const READ_BACKS: usize = 4;

/// The longest the readings of one request (or one operation's, or one
/// API request's) may take together.
pub const READ_BACK_WAIT: Duration = Duration::from_secs(1);

/// The program's one bound on readings at once ([`READ_BACKS`]), given to
/// the registry and the Resources.
pub fn read_backs() -> Arc<Semaphore> {
    Arc::new(Semaphore::new(READ_BACKS))
}

/// The columns [`StoredResource`] reads, each by its label (`r` is the
/// `resources` table).
macro_rules! RESOURCE_COLUMNS {
    () => {
        concat!(
            "r.id, r.name, r.description, r.owner, r.contact, r.connection, r.created_by, ",
            rfc3339!("r.created_at"),
            " AS created_at, r.kind, r.grants_revision"
        )
    };
}
pub(super) use RESOURCE_COLUMNS;

impl Resources {
    /// Reads every Resource and Grant from the platform database. Each
    /// Resource's pool uses `limits`; each Storage Resource's directory is
    /// opened on `files`.
    ///
    /// In one transaction, every Resource's row share lock is taken
    /// without waiting for the rows a write of a Grant holds (`SKIP
    /// LOCKED`); then, in statements whose snapshot is after the locks, the
    /// Resources and the Grants. The Grants of a Resource whose row was
    /// skipped are held as not known: a write of them was on its way. So a
    /// waiting write keeps neither the start nor the other Resources back.
    pub async fn load(
        database: Arc<PlatformDatabase>,
        vault: Option<Arc<Vault>>,
        limits: executor::Limits,
        reading_back: Arc<Semaphore>,
        files: Arc<Files>,
        root: Option<Arc<crate::storage::Root>>,
    ) -> Result<Self, DbError> {
        let (locked, resources, grants) = database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                // Row locks only: nothing of this transaction must last, so
                // its commit need not wait to be flushed or replicated.
                transaction
                    .batch_execute("SET LOCAL synchronous_commit = off")
                    .await?;
                let locked = transaction
                    .query("SELECT id FROM resources FOR SHARE SKIP LOCKED", &[])
                    .await?;
                let resources = transaction
                    .query(
                        concat!(
                            "SELECT ",
                            RESOURCE_COLUMNS!(),
                            " FROM resources r ORDER BY r.name"
                        ),
                        &[],
                    )
                    .await?;
                let grants = transaction
                    .query(
                        concat!(
                            "SELECT g.resource_id, g.group_name, g.access, g.revision,
                                    g.granted_by, ",
                            rfc3339!("g.granted_at"),
                            " AS granted_at
                               FROM grants g"
                        ),
                        &[],
                    )
                    .await?;
                transaction.commit().await?;
                Ok((locked, resources, grants))
            })
            .await?;
        let locked: HashSet<i64> = locked
            .iter()
            .map(|row| column::<i64>(row, "id"))
            .collect::<Result<_, _>>()?;
        let this = Self {
            database,
            vault,
            limits,
            files,
            root,
            all: RwLock::new(BTreeMap::new()),
            forgotten: AtomicU64::new(0),
            unknown: AtomicUsize::new(0),
            reading_back,
        };
        let mut read: BTreeMap<i64, BTreeMap<String, Granted>> = BTreeMap::new();
        for row in &grants {
            let GrantOfResource { resource, grant } = GrantOfResource::from_row(row)?;
            read.entry(resource)
                .or_default()
                .insert(grant.group, grant.granted);
        }
        let mut unknown = Vec::new();
        let mut all = BTreeMap::new();
        for row in &resources {
            let resource = this.resource_of(StoredResource::from_row(row)?)?;
            // One record for each database Resource not served, at start.
            resource.mention_unserved(log::Mention::Always);
            let grants = read.remove(&resource.id).unwrap_or_default();
            // A Grant is not a credential and needs no key: a Resource that
            // is not served remembers its Grants as any other does, and a
            // row another session holds leaves them unknown as for any other
            // (blackbox/CONTRACT.md, "A write whose answer is lost"): a User
            // with a Grant is answered `unavailable`, one without `no-grant`,
            // and `grants-unknown` only while the Grants are not known.
            if locked.contains(&resource.id) {
                *resource.grants.write() = Grants::Known {
                    grants,
                    revision: resource.known_revision(),
                };
            } else {
                let epoch = this.forgotten.fetch_add(1, Ordering::Relaxed);
                resource.forget(epoch, &this.unknown);
                unknown.push(resource.name.clone());
            }
            all.insert(resource.name.clone(), Arc::new(resource));
        }
        if !unknown.is_empty() {
            log::report(&GrantsUnknown::of_many(unknown));
        }
        // The directories, opened together, waited for START_WAIT in all.
        let deadline = tokio::time::Instant::now() + crate::storage::directory::START_WAIT;
        let mut openings = tokio::task::JoinSet::new();
        for resource in all.values() {
            if let Some(directory) = resource.storage() {
                openings.spawn(directory.opening(deadline));
            }
        }
        // Each opening ends by the deadline; the set is drained here, and
        // what is left (none) ended with it.
        while openings.join_next().await.is_some() {}
        *this.all.write() = all;
        Ok(this)
    }

    /// The Resource of `row`; a Storage Resource's directory not opened yet
    /// ([`Directory::opening`]). A database Resource whose connection does
    /// not open, or with no key to open it, is [`Reach::Unserved`] and not
    /// an error: the Resource exists, and is not served.
    fn resource_of(&self, stored: StoredResource) -> Result<Resource, DbError> {
        let StoredResource {
            id,
            name,
            description,
            owner,
            contact,
            connection,
            created_by,
            created_at,
            kind,
            grants_revision,
        } = stored;
        let (kind, reach) = match kind {
            ResourceKind::Storage => {
                let location = sealed::open_location(&connection).ok_or_else(|| {
                    DbError::unexpected("a Storage Resource's stored location cannot be read")
                })?;
                let backend = match location {
                    Location::Directory { directory } => Directory::new(
                        &name,
                        std::path::Path::new(&directory),
                        self.root.as_ref().map(Arc::clone),
                        &self.files,
                    ),
                };
                (ResourceKind::Storage, Reach::Storage(RwLock::new(backend)))
            }
            ResourceKind::Postgres => {
                let stored = connection;
                let reach = match &self.vault {
                    Some(vault) if !crate::credentials::seal::is_sealed(&stored) => {
                        // The clear form of before, which the sealing at start
                        // did not reach in time: not served until a later
                        // start seals it (blackbox/CONTRACT.md, "Resources
                        // and Grants in full: At start").
                        unserved(NotServed::NotSealed)
                    }
                    Some(vault) => match sealed::open(&stored, vault, id, &name) {
                        Some(connection) => {
                            // Copied once, as the Resource is loaded: the
                            // logins memory holds beside the pools.
                            let kept = connection.clone();
                            let pools = connection.into_pools(&name, &self.limits);
                            Reach::Database(RwLock::new(Database::Served {
                                pools,
                                connection: kept,
                            }))
                        }
                        None => unserved(NotServed::DoesNotOpen),
                    },
                    None => unserved(NotServed::NoSecretKey),
                };
                (ResourceKind::Postgres, reach)
            }
        };
        Ok(Resource {
            id,
            kind,
            reach,
            name,
            texts: RwLock::new(Texts {
                description: Arc::from(description),
                owner: Arc::from(owner),
                contact: Arc::from(contact),
            }),
            created_by,
            created_at,
            grants: RwLock::new(Grants::Known {
                grants: BTreeMap::new(),
                revision: grants_revision,
            }),
            writes: tokio::sync::Mutex::new(()),
            pulls: Semaphore::new(PULLS_AT_ONCE),
            removal: Mutex::new(None),
            removal_reported: ReportedOnce::default(),
            location_change: Mutex::new(None),
        })
    }

    /// The Resource `name`, if one is registered. From memory.
    pub fn get(&self, name: &str) -> Option<Arc<Resource>> {
        self.all.read().get(name).map(Arc::clone)
    }

    /// The directories of the Storage Resources registered, for the check
    /// that a new one is not one of them, inside one or holding one. From
    /// memory.
    pub fn storage_taken(&self) -> Vec<crate::storage::directory::Taken> {
        self.all
            .read()
            .values()
            .filter_map(|resource| resource.storage().map(|directory| directory.taken()))
            .collect()
    }

    /// Every Resource, by name. From memory.
    pub fn list(&self) -> Vec<Arc<Resource>> {
        self.all.read().values().map(Arc::clone).collect()
    }

    /// Whether this program was started with the installation's key: a
    /// database Resource cannot be registered without it.
    pub fn has_vault(&self) -> bool {
        self.vault.is_some()
    }
}

log::record_type! {
    /// Grants are not known until they are read back: of several Resources
    /// (`resources`), of one (`resource`), or of one whose read back failed
    /// (`resource` with `error`, the database's own words).
    GrantsUnknown<'a> = "grants-unknown", Warn {
        #[serde(skip_serializing_if = "Option::is_none")]
        resources: Option<Vec<String>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        resource: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    }
}

impl<'a> GrantsUnknown<'a> {
    /// Several Resources.
    pub(crate) fn of_many(resources: Vec<String>) -> Self {
        Self {
            resources: Some(resources),
            resource: None,
            error: None,
        }
    }

    /// One Resource.
    pub(crate) fn of_one(resource: &'a str) -> Self {
        Self {
            resources: None,
            resource: Some(resource),
            error: None,
        }
    }

    /// One Resource whose read back failed with `error`.
    pub(crate) fn failed(resource: &'a str, error: String) -> Self {
        Self {
            resources: None,
            resource: Some(resource),
            error: Some(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::resource::reading_wins;
    use super::*;
    use crate::platform_db::testing::{fresh_address, limits};
    use crate::platform_db::{Cause, PlatformDatabase};

    #[tokio::test(flavor = "multi_thread")]
    async fn a_resource_kind_reads_from_a_real_row_and_an_unknown_word_is_the_error_of_its_reader()
    {
        let database = PlatformDatabase::connect(&fresh_address(), &limits())
            .await
            .unwrap();
        let read = async |word: &'static str| {
            let row = database
                .pool()
                .run(async move |client: &mut Client| {
                    client
                        .query_one("SELECT $1::text AS kind", &[&word])
                        .await
                        .map_err(DbError::from)
                })
                .await
                .unwrap();
            column::<ResourceKind>(&row, "kind")
        };
        assert_eq!(read("storage").await.unwrap(), ResourceKind::Storage);
        assert_eq!(read("postgres").await.unwrap(), ResourceKind::Postgres);
        let error = read("redis").await.unwrap_err();
        assert_eq!(
            error.to_string(),
            "unexpected answer from the platform database: a Resource of a kind the program does not know"
        );
        assert_eq!(error.cause(), &Cause::Server(None));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn an_access_level_reads_from_a_real_row_and_an_unknown_word_is_the_error_of_its_reader()
    {
        let database = PlatformDatabase::connect(&fresh_address(), &limits())
            .await
            .unwrap();
        let read = async |word: &'static str| {
            let row = database
                .pool()
                .run(async move |client: &mut Client| {
                    client
                        .query_one("SELECT $1::text AS access", &[&word])
                        .await
                        .map_err(DbError::from)
                })
                .await
                .unwrap();
            StoredLevel::from_row(&row)
        };
        assert_eq!(read("write").await.unwrap().0, AccessLevel::Write);
        assert_eq!(read("structure").await.unwrap().0, AccessLevel::Structure);
        let error = read("admin").await.err().unwrap();
        assert_eq!(
            error.to_string(),
            "unexpected answer from the platform database: a Grant of an unknown Access level"
        );
        assert_eq!(error.cause(), &Cause::Server(None));
    }

    #[test]
    fn a_kind_is_read_from_the_name_it_writes_and_from_no_other() {
        for kind in [ResourceKind::Postgres, ResourceKind::Storage] {
            assert_eq!(ResourceKind::of(kind.word()), Some(kind));
        }
        for other in ["", "Postgres", "STORAGE", "postgres ", "directory"] {
            assert_eq!(ResourceKind::of(other), None, "{other:?}");
        }
    }

    #[test]
    fn resource_names_are_lower_case_letters_digits_and_underscores_from_a_letter() {
        let longest = format!("a{}", "b".repeat(62));
        for name in ["a", "devops", "x9_", "a_1_b", longest.as_str()] {
            assert_eq!(
                ResourceName::new(name).map(ResourceName::into_string),
                Ok(name.to_owned()),
                "{name}"
            );
        }
        let too_long = format!("a{}", "b".repeat(63));
        for name in [
            "",
            "Devops",
            "1a",
            "_a",
            "dev-ops",
            "dev ops",
            "dévops",
            too_long.as_str(),
        ] {
            assert_eq!(ResourceName::new(name), Err(NotAResourceName), "{name}");
        }
    }

    /// The rule of a Group, as `is_group` had it before the Group became a
    /// type.
    #[test]
    fn a_group_is_one_to_256_bytes_without_a_control_character() {
        let longest = "g".repeat(256);
        for name in ["a", "devs", "ops team", "dévs", "a-b/c", longest.as_str()] {
            assert_eq!(
                Group::new(name).map(Group::into_string),
                Ok(name.to_owned()),
                "{name}"
            );
        }
        let too_long = "g".repeat(257);
        for name in ["", "a\nb", "a\u{7}", "\t", too_long.as_str()] {
            assert_eq!(Group::new(name), Err(NotAGroup), "{name:?}");
            assert_eq!(
                Group::from_owned(name.to_owned()),
                Err(NotAGroup),
                "{name:?}"
            );
        }
    }

    #[test]
    fn a_reading_is_taken_only_in_its_forgetting_and_with_every_revision_since() {
        let unknown = Grants::Unknown { seen: 3, epoch: 7 };
        assert!(reading_wins(&unknown, 7, 3));
        assert!(reading_wins(&unknown, 7, 4));
        assert!(!reading_wins(&unknown, 7, 2));
        assert!(!reading_wins(&unknown, 8, 4));
        let known = Grants::Known {
            grants: BTreeMap::new(),
            revision: 9,
        };
        assert!(!reading_wins(&known, 7, 4));
        assert!(!reading_wins(&Grants::LetGo, 7, 4));
    }

    #[test]
    fn a_connection_never_prints_and_survives_being_stored() {
        let connection = Connection::new(
            DatabaseHost::new("db.example").expect("a host"),
            6543,
            "secret_db".into(),
            Login::new("secret_role".into(), "secret-password".into()),
            Some(Login::new(
                "secret_writer".into(),
                "secret-write-password".into(),
            )),
            Some(Login::new(
                "secret_structure".into(),
                "secret-structure-password".into(),
            )),
        );
        let shown = format!("{connection:?}");
        for password in [
            "secret-password",
            "secret-write-password",
            "secret-structure-password",
        ] {
            assert!(!shown.contains(password), "{shown}");
        }
        let key = crate::credentials::key::InstallationKey::random().unwrap();
        let vault = Vault::new(&key).unwrap();
        let stored = sealed::seal(&connection, &vault, 7, "devops").unwrap();
        let opened = sealed::open(&stored, &vault, 7, "devops").unwrap();
        assert_eq!(opened.port, 6543);
        assert_eq!(opened.read.role, "secret_role");
        assert_eq!(
            opened.write.map(|w| w.role).as_deref(),
            Some("secret_writer")
        );
        assert_eq!(
            opened.structure.map(|s| s.role).as_deref(),
            Some("secret_structure")
        );
        assert!(sealed::open(b"not what was stored", &vault, 7, "devops").is_none());
        // A value sealed for one row does not open in another.
        assert!(sealed::open(&stored, &vault, 8, "devops").is_none());
        assert!(sealed::open(&stored, &vault, 7, "ledger").is_none());
        // What was stored before this ticket, in clear, does not open.
        let older = br#"{"host":"h","port":1,"database":"d","read":{"role":"r","password":"p"}}"#;
        assert!(sealed::open(older, &vault, 7, "devops").is_none());
    }
}
