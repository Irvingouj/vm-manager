use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use authz::AccessLevel;
use parking_lot::{Mutex, RwLock};
use serde::{Deserialize, Serialize};
use tokio::sync::{Semaphore, SemaphorePermit};

use crate::calendar::Timestamp;
use crate::credentials::NotServed;
use crate::executor;
use crate::log;
use crate::storage::{Directory, Location};
use crate::throttle::Throttle;

use super::connection::{Connection, ConnectionState, HeldPools, Pools};
use super::holders::{HeldBy, Holders};
use super::read_back::ReachRead;
use super::register::StoredTexts;
use super::{PendingLocation, ResourceKind, ResourceName, Resources};
use crate::who::{HolderView, Named};

/// A Resource being registered.
#[derive(Debug)]
pub struct NewResource {
    pub name: ResourceName,
    pub description: String,
    pub owner: String,
    pub contact: String,
    pub reach: NewReach,
}

/// How a Resource being registered is reached.
#[derive(Debug)]
pub enum NewReach {
    /// A shared database.
    Database(Connection),
    /// A place of files: its location as stored, and its backend, opened.
    Storage {
        location: Location,
        backend: Directory,
    },
}

/// How a Resource is reached: by its pools, by its backend, or not at all.
#[derive(Debug)]
#[expect(
    clippy::large_enum_variant,
    reason = "one per Resource, inside its Arc, never moved after it is made"
)]
pub(super) enum Reach {
    /// Its pools, or why it is not served. Held only for a lookup or a
    /// change of its logins, never across an await.
    Database(RwLock<Database>),
    /// A place of files. Swapped whole by a change of location: an
    /// operation already under way keeps the one it took and finishes
    /// there.
    Storage(RwLock<Directory>),
}

/// The exact Resource and login state used to check a replacement.
/// Only a database Resource can issue a snapshot.
pub(crate) struct ConnectionSnapshot<'a> {
    resource: &'a Resource,
    before: ConnectionState,
}

impl ConnectionSnapshot<'_> {
    pub(crate) fn served(&self) -> Option<&Connection> {
        match &self.before {
            ConnectionState::Served(connection) => Some(connection),
            ConnectionState::Unserved(_) => None,
        }
    }

    pub(super) fn resource(&self) -> &Resource {
        self.resource
    }

    pub(super) fn unchanged(&self, stored: &[u8], vault: &crate::credentials::Vault) -> bool {
        let current =
            ConnectionState::read(stored, Some(vault), self.resource.id, &self.resource.name);
        self.before.as_ref().same(current.as_ref())
    }
}

/// A database Resource as memory holds it now.
#[derive(Debug)]
pub(super) enum Database {
    Served {
        pools: Pools,
        /// The logins as memory holds them, for a replacement that leaves
        /// some out: copied once per registration, load or replacement.
        connection: Connection,
    },
    /// Its connection is not served now: no key, a value that does not
    /// open, or a clear value that could not be sealed. Its name and what
    /// everyone may see are as any Resource's.
    Unserved(Unserved),
}

/// A database Resource that is not served, for this problem.
pub(super) fn unserved(problem: NotServed) -> Reach {
    Reach::Database(RwLock::new(Database::Unserved(Unserved {
        problem,
        said: Throttle::default(),
    })))
}

/// Why a database Resource is not served, and when its problem was last
/// written to the program's log.
#[derive(Debug)]
pub(super) struct Unserved {
    /// `no-secret-key`, `does-not-open` or `not-sealed`
    /// (blackbox/CONTRACT.md, "Resources and Grants in full: At start").
    pub(super) problem: NotServed,
    /// Held only for a check and a write, never across an await.
    pub(super) said: Throttle,
}

#[derive(Clone, Debug)]
pub(crate) struct Granted {
    pub(super) level: AccessLevel,
    pub(super) revision: i64,
    /// The Platform administrator whose write last changed it, and when
    /// (blackbox/CONTRACT.md, "Resources and Grants in full: Grants in
    /// full"); `None` for a Grant from before that stage.
    pub(super) granted_by: Option<Arc<str>>,
    pub(super) granted_at: Option<Timestamp>,
}

/// A bounded page of Grants and how many more there are.
pub struct GrantsPage {
    pub entries: Vec<GrantEntry>,
    pub more: usize,
}

/// One Grant as the API shows it: its holder, level, who set it last and
/// when.
#[derive(Clone, Debug)]
pub struct GrantEntry {
    pub holder: Named,
    pub level: AccessLevel,
    pub granted_by: Option<Arc<str>>,
    pub granted_at: Option<Timestamp>,
}

impl GrantEntry {
    fn of(held: &HeldBy<'_>) -> Self {
        Self {
            holder: held.named(),
            level: held.granted.level,
            granted_by: held.granted.granted_by.as_ref().map(Arc::clone),
            granted_at: held.granted.granted_at,
        }
    }
}

/// What memory holds of a Resource's Grants.
#[derive(Debug)]
pub(super) enum Grants {
    /// By holder, and the Resource's counter after the last write of them
    /// memory saw: the row's `grants_revision`, raised by every write of
    /// its Grants, a revoke included.
    Known { grants: Holders, revision: i64 },
    /// Forgotten: a write of a Grant whose answer was lost may still land.
    /// `seen` is the highest revision of the Resource's counter memory
    /// held or a write reported since; `epoch` tells a read-back begun
    /// before this forgetting from one begun after.
    Unknown { seen: i64, epoch: u64 },
    /// Taken out of memory ([`Resources::unregister`]): no Grant, and
    /// final. Nothing forgets it, makes it known or installs into it, so a
    /// write or a read-back that still holds it cannot bring it back into
    /// [`Resources::unknown`].
    LetGo,
}

/// What [`Grants::install`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub(super) enum Install {
    /// Taken, or memory already had it or a later Grant of the holder, or
    /// memory does not know the Grants.
    Taken,
    /// A write of the Resource at a later revision was put in memory
    /// first, and memory has no Grant of the holder at this revision or
    /// later: that write may have removed what this one granted (a removal
    /// of the Group, a binding, which take no write turn), so nothing is
    /// put in, and the Resource must be forgotten and read back.
    Overtaken,
}

impl Grants {
    /// Takes what a write committed: `granted` for `holder` unless memory
    /// already has a later revision for it, and the Resource's counter
    /// `revision`; over forgotten Grants it only raises `seen`, since a
    /// lost write may have gone further. Every write of a Resource's Grants
    /// takes its revision under the Resource's row lock, so a revision
    /// below the counter memory holds, for a holder memory has no Grant of,
    /// is a write that a later one overtook on its way to memory.
    pub(super) fn install(&mut self, holder: &Named, granted: Granted, revision: i64) -> Install {
        match self {
            Self::Known {
                grants,
                revision: known,
            } => {
                match grants.get_mut(holder) {
                    Some(current) if current.revision >= granted.revision => {}
                    Some(current) => *current = granted,
                    None if granted.revision < *known => return Install::Overtaken,
                    None => grants.insert(holder.clone(), granted),
                }
                *known = (*known).max(revision);
            }
            Self::Unknown { seen, .. } => *seen = (*seen).max(revision),
            Self::LetGo => {}
        }
        Install::Taken
    }

    /// Takes what a revoke (or a binding) committed: `holder`'s Grant is
    /// gone unless memory holds a later one for it, and the Resource's
    /// counter is `revision`; over forgotten Grants it only raises `seen`.
    pub(super) fn uninstall(&mut self, holder: &Named, revision: i64) {
        match self {
            Self::Known {
                grants,
                revision: known,
            } => {
                if grants
                    .get(holder)
                    .is_some_and(|current| current.revision < revision)
                {
                    grants.remove(holder);
                }
                *known = (*known).max(revision);
            }
            Self::Unknown { seen, .. } => *seen = (*seen).max(revision),
            Self::LetGo => {}
        }
    }
}

/// A registered Resource. Its public face is what every signed-in User may
/// see; its connection is only in its pool.
#[derive(Debug)]
pub struct Resource {
    pub(super) id: i64,
    pub name: ResourceName,
    /// Its description, owner and contact: changed in place, so that the
    /// very next refusal names the new contact.
    pub(super) texts: RwLock<Texts>,
    pub created_by: String,
    pub created_at: Timestamp,
    pub kind: ResourceKind,
    /// A database's pools, one per login (a connection of one never serves
    /// the other); or a place of files' backend.
    pub(super) reach: Reach,
    /// Held only for a lookup or a change, never across an await.
    pub(super) grants: RwLock<Grants>,
    /// One turn for the writes of what the Resource is reached by and its
    /// texts, from before the row's transaction until memory is what was
    /// written, so that memory never ends older than the row.
    pub(super) writes: tokio::sync::Mutex<()>,
    /// The pulls of its structure running now: at most [`PULLS_AT_ONCE`].
    pub(super) pulls: Semaphore,
    /// Who asked for its removal whose answer was lost, until a reading
    /// finds the row gone and the record `resource-removed` is written.
    pub(super) removal: Mutex<Option<String>>,
    /// Whether `resource-removed` was written for this Resource: whoever
    /// finds the removal in force first (the API when it knows the answer,
    /// a reading when it was lost) writes it, the other does not.
    pub(super) removal_reported: ReportedOnce,
    /// Who asked for a change of its location whose answer was lost, and
    /// where it was to, until a reading finds what became of it.
    pub(super) location_change: Mutex<Option<PendingLocation>>,
}

/// Where a pull of a Resource's structure goes: the pool it uses and the
/// names of the read and write roles it asks Postgres about.
pub struct PullTarget {
    pub pool: Arc<executor::Pool>,
    pub read_role: String,
    pub write_role: Option<String>,
}

/// What of a Resource a Platform administrator may change without touching
/// its logins.
#[derive(Debug)]
pub(super) struct Texts {
    pub(super) description: Arc<str>,
    pub(super) owner: Arc<str>,
    pub(super) contact: Arc<str>,
}

impl Texts {
    fn of(stored: StoredTexts) -> Self {
        Self {
            description: Arc::from(stored.description),
            owner: Arc::from(stored.owner),
            contact: Arc::from(stored.contact),
        }
    }
}

/// Which logins a Resource that is served has, and nothing else of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Logins {
    pub read: bool,
    pub write: bool,
    pub structure: bool,
}

/// At most this many pulls of one Resource's structure run at once
/// (blackbox/CONTRACT.md, "What a pull reads"), so that pulls, which may
/// share the read login's pool with Applications, never hold more of its
/// connections than this.
pub const PULLS_AT_ONCE: usize = 2;

impl Resource {
    /// Its row's id, which every write of it locks and changes by.
    pub fn id(&self) -> i64 {
        self.id
    }

    /// Its description, as memory holds it now.
    pub fn description(&self) -> Arc<str> {
        Arc::clone(&self.texts.read().description)
    }

    /// Its owner, as memory holds it now.
    pub fn owner(&self) -> Arc<str> {
        Arc::clone(&self.texts.read().owner)
    }

    /// Whom to ask for access, as memory holds it now.
    pub fn contact(&self) -> Arc<str> {
        Arc::clone(&self.texts.read().contact)
    }

    /// Takes new texts, as a change of them committed.
    pub fn set_texts(&self, texts: StoredTexts) {
        *self.texts.write() = Texts::of(texts);
    }

    /// Why this database Resource is not served now; `None` for one that
    /// is, and for a Storage Resource.
    pub fn unserved(&self) -> Option<&'static str> {
        match &self.reach {
            Reach::Database(state) => match &*state.read() {
                Database::Unserved(unserved) => Some(unserved.problem.word()),
                Database::Served { .. } => None,
            },
            Reach::Storage(_) => None,
        }
    }

    /// Writes the `resource-unusable` record of this Resource now, unless
    /// it was written less than a minute ago; and [`log::Mention::Always`]
    /// writes it whatever was written before (the start's record, for each).
    pub fn mention_unserved(&self, how: log::Mention) {
        let Reach::Database(state) = &self.reach else {
            return;
        };
        let state = state.read();
        let Database::Unserved(unserved) = &*state else {
            return;
        };
        let problem = unserved.problem;
        if !how.claim(&unserved.said) {
            return;
        }
        drop(state);
        log::report(&ResourceUnusable {
            resource: self.name.as_str(),
            problem: problem.word(),
        });
    }

    /// The pool of the read login; `None` for a Resource that is not
    /// served, and for one that is no database. Shared with the operation
    /// that takes it, so that replacing the logins does not take it away.
    pub fn read_pool(&self) -> Option<Arc<executor::Pool>> {
        self.served().map(|pools| pools.read)
    }

    /// The pool of the write login, if the Resource is a database and has
    /// one.
    pub fn write_pool(&self) -> Option<Arc<executor::Pool>> {
        self.served().and_then(|pools| pools.write)
    }

    /// The pools of a Resource that is served now (its read, write and
    /// structure login's); the guard is let go before this returns, and
    /// each pool is shared.
    fn served(&self) -> Option<HeldPools> {
        let Reach::Database(state) = &self.reach else {
            return None;
        };
        let state = state.read();
        match &*state {
            Database::Served { pools, .. } => Some(HeldPools {
                read: Arc::clone(&pools.read),
                write: pools.write.as_ref().map(Arc::clone),
                structure: pools.structure.as_ref().map(Arc::clone),
            }),
            Database::Unserved(_) => None,
        }
    }

    /// The pool a pull uses (the structure login's, else the read login's),
    /// and the read and write role names the pull asks Postgres about, in
    /// one look under the Resource's lock; nothing of the connection but
    /// the two names is copied.
    pub fn structure_and_roles(&self) -> Option<PullTarget> {
        let Reach::Database(state) = &self.reach else {
            return None;
        };
        let state = state.read();
        match &*state {
            Database::Served { pools, connection } => {
                let pool = pools.structure.as_ref().unwrap_or(&pools.read);
                Some(PullTarget {
                    pool: Arc::clone(pool),
                    read_role: connection.read_login().role().to_owned(),
                    write_role: connection
                        .write_login()
                        .map(|login| login.role().to_owned()),
                })
            }
            Database::Unserved(_) => None,
        }
    }

    pub(crate) fn connection_snapshot(&self) -> Option<ConnectionSnapshot<'_>> {
        let Reach::Database(state) = &self.reach else {
            return None;
        };
        // The probe must release the lock and retain the original logins
        // for comparison even if another request replaces them.
        let before = match &*state.read() {
            Database::Served { connection, .. } => ConnectionState::Served(connection.clone()),
            Database::Unserved(unserved) => ConnectionState::Unserved(unserved.problem),
        };
        Some(ConnectionSnapshot {
            resource: self,
            before,
        })
    }

    /// Compare a reading with memory without copying the logins.
    pub(super) fn reached_as(&self, read: &ConnectionState) -> bool {
        let Reach::Database(state) = &self.reach else {
            return false;
        };
        let held = state.read();
        let current = match &*held {
            Database::Served { connection, .. } => ConnectionState::Served(connection),
            Database::Unserved(unserved) => ConnectionState::Unserved(unserved.problem),
        };
        current.same(read.as_ref())
    }

    /// Which logins it has, for a Platform administrator: `None` for a
    /// Resource that is not served, and for a Storage Resource.
    pub fn logins(&self) -> Option<Logins> {
        self.served().map(|pools| Logins {
            read: true,
            write: pools.write.is_some(),
            structure: pools.structure.is_some(),
        })
    }

    /// Takes these pools as the Resource's from now on: every operation
    /// sent after this takes them, and the old ones close as their last
    /// operation lets go.
    pub(super) fn replace_pools(&self, pools: Pools, connection: Connection) {
        let Reach::Database(state) = &self.reach else {
            return;
        };
        *state.write() = Database::Served { pools, connection };
    }

    /// The backend of a Storage Resource; `None` for a database.
    pub fn storage(&self) -> Option<Directory> {
        match &self.reach {
            Reach::Storage(backend) => Some(backend.read().clone()),
            Reach::Database(_) => None,
        }
    }

    /// Takes a new place of files, as a change of location committed.
    pub(crate) fn install_location(&self, backend: Directory) {
        if let Reach::Storage(state) = &self.reach {
            *state.write() = backend;
        }
    }

    /// A removal of this Resource was asked for and its answer lost: when
    /// a reading finds the row gone, `resource-removed` names `by`.
    pub(crate) fn expect_removal(&self, by: &str) {
        *self.removal.lock() = Some(by.to_owned());
    }

    /// A removal whose answer is certain: no record is owed by a reading.
    pub(crate) fn clear_removal(&self) {
        *self.removal.lock() = None;
    }

    /// Writes `resource-removed` naming `by`, unless it was written for this
    /// Resource already; `true` when this call wrote it. A removal is in
    /// force once, so the one answer is all the record there is.
    pub(crate) fn report_removal(&self, by: &str) -> bool {
        self.removal_reported.once(|| {
            log::report(&super::ResourceRemoved {
                resource: &self.name,
                by,
            })
        })
    }

    pub(super) fn take_removal(&self) -> Option<String> {
        self.removal.lock().take()
    }

    /// Sets this change's pending only when none is pending for the same
    /// place: a request asking again what an earlier lost request asked
    /// keeps that request's `by` and what it made. Answers whether this
    /// request's own was set.
    pub(crate) fn expect_location_change_if_none_for(
        &self,
        by: &str,
        path: std::path::PathBuf,
        made: crate::storage::Made,
    ) -> bool {
        let mut pending = self.location_change.lock();
        if pending
            .as_ref()
            .is_some_and(|existing| existing.path == path)
        {
            return false;
        }
        *pending = Some(PendingLocation {
            by: by.to_owned(),
            path,
            made,
        });
        true
    }

    /// A change whose answer is certain: no record is owed by a reading.
    pub(crate) fn clear_location_change(&self) {
        *self.location_change.lock() = None;
    }

    pub(crate) fn take_location_change(&self) -> Option<PendingLocation> {
        self.location_change.lock().take()
    }

    pub(super) fn pending_location(&self) -> Option<PendingLocation> {
        self.location_change.lock().clone()
    }

    /// This Resource's turn for a write: held from before its row's
    /// transaction until memory is what was written, within `within`;
    /// `None` when another write holds it that long.
    pub(crate) async fn writing(
        &self,
        within: Duration,
    ) -> Option<tokio::sync::MutexGuard<'_, ()>> {
        tokio::time::timeout(within, self.writes.lock()).await.ok()
    }

    /// A place among the pulls of this Resource running now, held until it
    /// is dropped (however the pull ends, its request's future dropped
    /// included); `None` when [`PULLS_AT_ONCE`] are running. Never waits.
    pub fn pulling(&self) -> Option<SemaphorePermit<'_>> {
        self.pulls.try_acquire().ok()
    }

    /// Runs `decide` with the Grants on this Resource that reach the User
    /// `user` in `groups` and, by `membership`, in the Groups of the
    /// platform (their own, their Groups' of both kinds, everyone's: one
    /// look-up each, [`Holders::reaching`]), as the Authorization decision
    /// takes them, and the names of the Groups of the platform among them
    /// (the decision's `platform_groups`); `None`, without running it,
    /// while memory does not know them, or does not know the members of a
    /// Group of the platform that holds one. Two allocations, of at most
    /// two more than their Groups and the Groups of the platform holding a
    /// Grant here.
    pub fn with_grants<T>(
        &self,
        user: &str,
        groups: &[&str],
        membership: &crate::platform_groups::Membership,
        decide: impl FnOnce(&[authz::Grant<'_>], &[&str]) -> T,
    ) -> Option<T> {
        let grants = self.grants.read();
        let grants = match &*grants {
            Grants::Known { grants, .. } => grants,
            Grants::LetGo => return Some(decide(&[], &[])),
            Grants::Unknown { .. } => return None,
        };
        let platform_count = grants.platform_group_count();
        let mut reaching = Vec::with_capacity(
            groups
                .len()
                .saturating_add(2)
                .saturating_add(platform_count),
        );
        let mut platform = Vec::with_capacity(platform_count);
        grants.reaching(user, groups, membership, &mut reaching, &mut platform)?;
        Some(decide(&reaching, &platform))
    }

    /// Whether memory knows the Grants on this Resource now.
    pub fn grants_known(&self) -> bool {
        matches!(*self.grants.read(), Grants::Known { .. } | Grants::LetGo)
    }

    /// At most `limit` Grants, in the API's order, and how many more; only
    /// that many are copied. `None` while memory does not know them.
    pub fn grants_page(&self, limit: usize) -> Option<GrantsPage> {
        let grants = self.grants.read();
        match &*grants {
            Grants::Known { grants, .. } => {
                let mut page: Vec<GrantEntry> = Vec::with_capacity(limit.min(grants.len()));
                for held in grants.each().take(limit) {
                    page.push(GrantEntry::of(&held));
                }
                let more = grants.len().saturating_sub(page.len());
                Some(GrantsPage {
                    entries: page,
                    more,
                })
            }
            Grants::LetGo => Some(GrantsPage {
                entries: Vec::new(),
                more: 0,
            }),
            Grants::Unknown { .. } => None,
        }
    }

    /// Each Grant, in the API's order; `None` while memory does not know
    /// them.
    pub fn grants(&self) -> Option<Vec<GrantEntry>> {
        self.grants_page(usize::MAX).map(|page| page.entries)
    }

    /// The Grant `holder` holds, if any; `None` while memory does not know
    /// them.
    pub fn grant_named(&self, holder: &Named) -> Option<Option<GrantEntry>> {
        match &*self.grants.read() {
            Grants::Known { grants, .. } => Some(grants.get(holder).map(|granted| GrantEntry {
                holder: holder.clone(),
                level: granted.level,
                granted_by: granted.granted_by.as_ref().map(Arc::clone),
                granted_at: granted.granted_at,
            })),
            Grants::LetGo => Some(None),
            Grants::Unknown { .. } => None,
        }
    }

    /// Takes what a write committed ([`Grants::install`]). An install that
    /// a later write of the Resource overtook is [`Install::Overtaken`]:
    /// the caller forgets the Resource, to be read back.
    pub(super) fn install(&self, holder: &Named, granted: Granted, revision: i64) -> Install {
        self.grants.write().install(holder, granted, revision)
    }

    /// Takes what a revoke (or a binding) committed ([`Grants::uninstall`]).
    pub(super) fn uninstall(&self, holder: &Named, revision: i64) {
        self.grants.write().uninstall(holder, revision);
    }

    /// The Resource's counter as memory last saw it, 0 when it knows none.
    pub(super) fn known_revision(&self) -> i64 {
        match &*self.grants.read() {
            Grants::Known { revision, .. } => *revision,
            Grants::Unknown { seen, .. } => *seen,
            Grants::LetGo => 0,
        }
    }

    /// Forgets the Grants, as of `epoch`, keeping the highest revision
    /// memory held as `seen`. `unknown` counts the Resources in memory
    /// whose Grants are forgotten: one more when these were known, under
    /// the lock that changes them. It is exact because every change in or
    /// out of `Unknown` is made under that lock together with the count's
    /// change, and a Resource taken out of memory is `LetGo` first (also
    /// under it), which nothing forgets again.
    pub(super) fn forget(&self, epoch: u64, unknown: &AtomicUsize) {
        let mut grants = self.grants.write();
        let seen = match &*grants {
            Grants::Known { revision, .. } => {
                unknown.fetch_add(1, Ordering::SeqCst);
                *revision
            }
            Grants::Unknown { seen, .. } => *seen,
            Grants::LetGo => return,
        };
        *grants = Grants::Unknown { seen, epoch };
    }

    /// For a Resource taken out of memory: `LetGo`, so that `unknown` no
    /// longer counts it and nothing counts it again.
    pub(super) fn let_go(&self, unknown: &AtomicUsize) {
        let mut grants = self.grants.write();
        if let Grants::Unknown { .. } = &*grants {
            unknown.fetch_sub(1, Ordering::SeqCst);
        }
        *grants = Grants::LetGo;
    }

    /// The epoch of the forgetting memory is in; `None` when it knows the
    /// Grants.
    pub(super) fn forgotten_at(&self) -> Option<u64> {
        match &*self.grants.read() {
            Grants::Known { .. } | Grants::LetGo => None,
            Grants::Unknown { epoch, .. } => Some(*epoch),
        }
    }

    /// Takes what a read-back begun in the forgetting `epoch` read: only
    /// if memory is still in that forgetting, and the row's counter
    /// `revision` is at least every revision reported since.
    /// `unknown` is one less when they become known, under the same lock.
    pub(super) fn install_read(
        &self,
        read: Holders,
        texts: StoredTexts,
        reach: Option<ReachRead>,
        revision: i64,
        began: u64,
        unknown: &AtomicUsize,
    ) -> bool {
        let mut grants = self.grants.write();
        if !reading_wins(&grants, began, revision) {
            return false;
        }
        *grants = Grants::Known {
            grants: read,
            revision,
        };
        unknown.fetch_sub(1, Ordering::SeqCst);
        // The row whole, taken together with its Grants: its texts, and its
        // logins (the pools of its opened connection, or why it is not
        // served).
        *self.texts.write() = Texts::of(texts);
        let storage_changed = matches!(reach, Some(ReachRead::Storage(_)));
        match (&self.reach, reach) {
            (Reach::Database(state), Some(ReachRead::Database(database))) => {
                *state.write() = database;
            }
            (Reach::Storage(state), Some(ReachRead::Storage(directory))) => {
                *state.write() = directory;
            }
            _ => {}
        }
        if storage_changed && let Some(pending) = self.take_location_change() {
            log::report(&ResourceLocationChanged {
                resource: &self.name,
                by: &pending.by,
            });
        }
        true
    }
}

/// Whether a reading begun in the forgetting `began` is taken: only while
/// memory is still in that forgetting, and the row's counter is at least
/// every revision reported since. The one place that decides which of two
/// readings wins.
pub(super) fn reading_wins(grants: &Grants, began: u64, revision: i64) -> bool {
    match grants {
        Grants::Unknown { seen, epoch } => *epoch == began && *seen <= revision,
        Grants::Known { .. } | Grants::LetGo => false,
    }
}

/// A write of a Resource's row whose answer may be lost: armed before the
/// statement is sent, disarmed once memory is what the database has. A
/// future dropped while armed (the administrator's connection closed, the
/// request given up, a timeout) forgets what memory knows of the Resource,
/// so that nothing is sent through a login or a text it may no longer
/// have; the existing read-back then finds the row whole. It only
/// signals: it spawns nothing.
pub struct Unsettled<'a> {
    resources: &'a Resources,
    resource: &'a Resource,
    armed: bool,
}

impl<'a> Unsettled<'a> {
    pub fn new(resources: &'a Resources, resource: &'a Resource) -> Self {
        Self {
            resources,
            resource,
            armed: true,
        }
    }

    pub fn settled(&mut self) {
        self.armed = false;
    }
}

impl Drop for Unsettled<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.resources.write_failed(self.resource);
        }
    }
}

/// A write of a Grant whose outcome the program does not know: a future
/// dropped while the statement was on its way (a timeout, the answer lost,
/// the sender gone). It forgets what memory knows of the Resource and
/// writes the record `grant-unsettled` with who asked, once, at once;
/// nothing more is written when the program finds out
/// (blackbox/CONTRACT.md, "A write whose answer is lost"). It only
/// signals: it spawns nothing.
pub(super) struct GrantUnsettled<'a> {
    resources: &'a Resources,
    resource: &'a Resource,
    holder: &'a Named,
    /// `set` or `revoke`.
    asked: &'static str,
    access: Option<AccessLevel>,
    by: Option<&'a str>,
    armed: bool,
}

impl<'a> GrantUnsettled<'a> {
    pub(super) fn new(
        resources: &'a Resources,
        resource: &'a Resource,
        holder: &'a Named,
        asked: &'static str,
        access: Option<AccessLevel>,
        by: Option<&'a str>,
    ) -> Self {
        Self {
            resources,
            resource,
            holder,
            asked,
            access,
            by,
            // Armed by the write itself, once its transaction is open and
            // just before its statement: a connection that fails before
            // that sent nothing, and writes no record.
            armed: false,
        }
    }

    /// The statement is about to be sent: from here an answer lost is the
    /// outcome not known.
    pub(super) fn arm(&mut self) {
        self.armed = true;
    }

    pub(super) fn settled(&mut self) {
        self.armed = false;
    }
}

impl Drop for GrantUnsettled<'_> {
    fn drop(&mut self) {
        if self.armed {
            self.resources.write_failed(self.resource);
            log::report(&GrantUnsettledRecord {
                resource: &self.resource.name,
                holder: HolderView::bare(self.holder),
                asked: self.asked,
                access: self.access,
                by: self.by,
            });
        }
    }
}

/// Something done once, by whoever comes first, however they come.
#[derive(Debug, Default)]
pub(super) struct ReportedOnce(AtomicBool);

impl ReportedOnce {
    /// Runs `report` when nothing has yet; `true` when it ran.
    pub(super) fn once(&self, report: impl FnOnce()) -> bool {
        if self.0.swap(true, Ordering::AcqRel) {
            return false;
        }
        report();
        true
    }
}

log::record_type! {
    /// A Resource cannot be used.
    ResourceUnusable<'a> = "resource-unusable", Warn { resource: &'a str, problem: &'a str }
}

log::record_type! {
    /// A Resource's location change is in force.
    ResourceLocationChanged<'a> = "resource-location-changed", Info { resource: &'a ResourceName, by: &'a str }
}

log::record_type! {
    /// A Grant's write ended without an answer: what it came to is not known.
    GrantUnsettledRecord<'a> = "grant-unsettled", Warn {
        resource: &'a ResourceName,
        #[serde(flatten)]
        holder: HolderView<'a>,
        asked: &'static str,
        access: Option<AccessLevel>,
        by: Option<&'a str>,
    }
}

#[cfg(test)]
mod install_tests {
    use super::{Granted, Grants, Install};
    use crate::resource_name::Group;
    use crate::resources::holders::Holders;
    use crate::who::Named;
    use authz::AccessLevel;

    fn granted(revision: i64) -> Granted {
        Granted {
            level: AccessLevel::Read,
            revision,
            granted_by: None,
            granted_at: None,
        }
    }

    #[test]
    fn an_install_that_a_later_removal_overtook_puts_nothing_back() {
        let group = Named::PlatformGroup(Group::new("crew").unwrap());
        let mut grants = Grants::Known {
            grants: Holders::default(),
            revision: 0,
        };
        // The removal of the Group commits r2 and reaches memory first: it
        // finds no Grant of the Group, and raises the counter.
        grants.uninstall(&group, 2);
        // The Grant set at r1, before the removal, reaches memory after.
        assert_eq!(grants.install(&group, granted(1), 1), Install::Overtaken);
        let Grants::Known {
            grants: held,
            revision,
        } = &grants
        else {
            panic!("known");
        };
        assert!(held.get(&group).is_none(), "nothing put back");
        assert_eq!(*revision, 2);
    }

    #[test]
    fn an_install_that_a_later_binding_overtook_puts_nothing_back() {
        let pending = Named::of_stored(crate::who::EntryKind::Email, "p@x.test".to_owned());
        let mut grants = Grants::Known {
            grants: Holders::default(),
            revision: 0,
        };
        // A binding of the address commits r2 (it takes the pending Grant
        // away) and reaches memory before the set of that pending Grant, r1.
        grants.uninstall(&pending, 2);
        assert_eq!(grants.install(&pending, granted(1), 1), Install::Overtaken);
        // In order, the set is taken and the binding takes it away.
        let mut grants = Grants::Known {
            grants: Holders::default(),
            revision: 0,
        };
        assert_eq!(grants.install(&pending, granted(1), 1), Install::Taken);
        grants.uninstall(&pending, 2);
        let Grants::Known { grants: held, .. } = &grants else {
            panic!("known");
        };
        assert!(held.get(&pending).is_none());
        // A later Grant of a holder memory has is taken over an earlier one.
        assert_eq!(grants.install(&pending, granted(3), 3), Install::Taken);
        assert_eq!(grants.install(&pending, granted(2), 2), Install::Taken);
    }
}

#[cfg(test)]
mod reported_once_tests {
    use super::ReportedOnce;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn the_record_is_written_once_in_either_order_and_when_both_come_together() {
        // The API first, then a reading.
        let once = ReportedOnce::default();
        let written = AtomicUsize::new(0);
        let write = || {
            written.fetch_add(1, Ordering::SeqCst);
        };
        assert!(once.once(write));
        assert!(!once.once(write));
        assert_eq!(written.load(Ordering::SeqCst), 1);
        // A reading first, then the API.
        let once = ReportedOnce::default();
        let written = AtomicUsize::new(0);
        assert!(once.once(|| {
            written.fetch_add(1, Ordering::SeqCst);
        }));
        assert!(!once.once(|| {
            written.fetch_add(1, Ordering::SeqCst);
        }));
        assert_eq!(written.load(Ordering::SeqCst), 1);
        // Both at once, many times over.
        for _ in 0..200 {
            let once = Arc::new(ReportedOnce::default());
            let written = Arc::new(AtomicUsize::new(0));
            let threads: Vec<_> = (0..2)
                .map(|_| {
                    let once = Arc::clone(&once);
                    let written = Arc::clone(&written);
                    std::thread::spawn(move || {
                        once.once(|| {
                            written.fetch_add(1, Ordering::SeqCst);
                        })
                    })
                })
                .collect();
            let ran = threads
                .into_iter()
                .map(|t| t.join().unwrap_or(false))
                .filter(|ran| *ran)
                .count();
            assert_eq!(ran, 1);
            assert_eq!(written.load(Ordering::SeqCst), 1);
        }
    }
}
