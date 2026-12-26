//! The Application registry: Applications, their Contributors, their
//! Versions, and which Version serves, kept in the platform database.
//!
//! Interface: [`Registry::load`] once at start; then the API's calls
//! ([`Registry::create_application`], [`Registry::send_version`], and the
//! reads), and Ingress's [`Registry::serving`], which answers from memory.
//!
//! What memory holds of each Application ([`Kept`]): which Version serves
//! it and its two lists. One program serves an installation (ADR 0015), so
//! memory is the database's copy and is only ever changed after the
//! database: a write commits, then memory is changed, then the API answers.
//! So once the answer has been received every new request finds what it
//! wrote, without a round trip to Postgres per request. A request already
//! running holds an `Arc` of the Version it started on and finishes on it.
//!
//! Every write of what serves (a Version sent, a go-back) and of the lists
//! (a creation, a change of a list) is one transaction that holds the
//! Application's row lock from its first statement that writes or locks
//! until its commit is done, and adds one to the Application's
//! `serving_generation` or `lists_generation` under it; memory only ever
//! moves to a higher generation, so writes at once leave memory as the
//! database's last whatever order they report back in.
//!
//! A write whose answer is lost may still be made after that answer (its
//! commit on its way). Its COMMIT is sent only once the statement that
//! takes the row's lock has answered, so if it lands at all it held the
//! lock from before the answer was lost until it landed. So memory forgets
//! the Application at once ([`Held::Unknown`]), reading nothing first that
//! could be earlier than the write, and a request to it reads it back
//! ([`Registry::read_back`]): in one transaction, the row's share lock
//! taken without waiting (while the write is on its way this fails at once
//! and the request is `503`), then, in a second statement whose snapshot is
//! after the lock, the generations, the serving Version with its bundle,
//! and the lists. A read-back begun before a forgetting (`epoch`), or that
//! misses a generation a write reported since (`seen`), is not taken. At a
//! start, Applications whose row a write holds are skipped and held as not
//! known. Nothing is served or let in on a guess. Forgetting only ever
//! replaces what memory holds of an Application, or adds one for an
//! Application the database has, so memory holds at most one entry per
//! Application.
//!
//! Who may change an Application and who may open it (blackbox/CONTRACT.md,
//! "Contributors and sharing") is one table, `application_entries`: an
//! entry of the Contributors or of the sharing names a user id, a Group or
//! (for the sharing) everyone. A change of a list ([`Registry::change`]) is
//! one transaction under the Application's row lock: the emails resolved,
//! the removals and additions made, then the last-Contributor rule and the
//! list's bound checked, and the whole rolled back if either fails. A
//! list holds at most [`MAX_CONTRIBUTORS`] or [`MAX_SHARED_WITH`] entries;
//! a change past that is refused and changes nothing. The API asks the
//! database whether a User is a Contributor (`is_contributor!`), with the
//! Groups of the platform they are in as memory holds them, never a read of
//! those Groups' members. Who may open an Application is decided at each
//! request from memory, like Grants (crate::resources).
//!
//! List changes lock named Groups of the platform first. For each list
//! change, go-back or Version recording, `contributor` locks the Application,
//! takes current platform membership from memory and checks standing in a
//! fresh statement. Only then does [`Registry::go_back`] compare the locked
//! serving Version to the one the caller saw. Two concurrent go-backs from
//! the same Version leave the second caller with a conflict.
//!
//! Sending a Version (blackbox/CONTRACT.md, "What happens when a Version is
//! sent"): its migrations must continue the previous Version's (else
//! diverged, before anything is changed); then the Application's own
//! database is made ready and the pending migrations applied
//! (crate::own_db). The platform transaction starts after that work. Its
//! check of standing also reads the latest Version's migrations to check
//! continuity again. A refusal leaves committed own database changes intact.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::platform_db::Client;
use parking_lot::{Mutex, RwLock};
use tokio::sync::Semaphore;

use crate::log;
use crate::own_db::OwnDatabases;
use crate::platform_db::{DbError, FromRow, PlatformDatabase, column};
use crate::storage::PrivateRoot;

/// SQL: whether the entry `e` (of `application_entries`) names the person
/// whose id is `$user`, whose Groups from the directory are `$groups` and
/// whose Groups of the platform are `$platform` (both `text[]`; `$platform`
/// as memory holds them, crate::platform_groups, `NULL` while memory does
/// not know them): them, one of their Groups, or everyone. Compared exactly,
/// byte for byte. An entry of a Group of the platform is `NULL` (not known)
/// while `$platform` is: the platform database's members are never read for
/// a request (blackbox/CONTRACT.md, "What a decision costs").
macro_rules! names_person {
    ($user:literal, $groups:literal, $platform:literal) => {
        concat!(
            "(e.kind = 'everyone' OR (e.kind = 'user' AND e.name = ",
            $user,
            ") OR (e.kind = 'group' AND e.name = ANY (",
            $groups,
            ")) OR (e.kind = 'platform-group' AND e.name = ANY (",
            $platform,
            ")))"
        )
    };
}

/// SQL: whether that person is a Contributor of the Application `$app`:
/// `true` when an entry of its Contributors names them, `NULL` when none
/// does and one names a Group of the platform whose members memory does not
/// know now, else `false`. The Contributors are a bounded list, read whole.
macro_rules! is_contributor {
    ($app:literal, $user:literal, $groups:literal, $platform:literal) => {
        concat!(
            "(SELECT CASE WHEN bool_or(n IS TRUE) THEN true WHEN bool_or(n IS NULL) THEN NULL ELSE false END
                FROM (SELECT ",
            crate::registry::names_person!($user, $groups, $platform),
            " AS n FROM application_entries e WHERE e.application_id = ",
            $app,
            " AND e.list = 'contributors') named)"
        )
    };
}

pub(crate) use names_person;

mod admin;
mod applications;
mod commands;
mod contributor;
pub(crate) mod drift;
mod git_bindings;
mod memory;
mod retention;
mod rows;
mod static_files;
mod types;
mod versions;
mod visibility;

use rows::{Loaded, LoadedEntry};
use types::Lists;

pub use admin::{AdminApplication, SwitchChange, Switched};
pub use applications::BoundLists;
pub(crate) use commands::{Attempt, Editor, Push};
pub(crate) use contributor::Decision;
pub use contributor::Denied;
pub use memory::{ForRequest, Known};
pub use static_files::{PIECE_BYTES, ReceiveError, Received, STALLED_AFTER, VersionStatic};
pub use types::{
    ApplicationName, ApplicationRecord, Asked, Change, Changed, Created, Declaration, Declared,
    DeclaredAccess, Disabled, Entry, Found, GroupsUnknown, Held, Kept, List, ListedApplication,
    Listing, MAX_CONTRIBUTORS, MAX_SHARED_WITH, NameProblem, Named, NewStatic, NewVersion,
    Resource, Seen, Sent, Serving, ShownApplication, ShownPerson, Standing, StaticSummary, Stop,
    Switch, VersionRecord, WentBack, is_dns_label,
};
pub(crate) use visibility::{Summary, Viewing};

async fn git_namespace(db: &impl crate::platform_db::Prepared) -> Result<Option<String>, DbError> {
    db.query_opt("SELECT namespace FROM hosted_git_store WHERE scope=0", &[])
        .await?
        .map(|row| crate::platform_db::column(&row, "namespace"))
        .transpose()
}

async fn ensure_git_namespace(
    client: &impl crate::platform_db::Prepared,
) -> Result<String, DbError> {
    if let Some(existing) = git_namespace(client).await? {
        return Ok(existing);
    }
    let candidate = crate::random::hex::<16>()
        .map_err(|_| DbError::unexpected("no randomness for Git storage"))?;
    client
        .execute(
            "INSERT INTO hosted_git_store (namespace) VALUES ($1) ON CONFLICT DO NOTHING",
            &[&candidate],
        )
        .await?;
    git_namespace(client)
        .await?
        .ok_or_else(|| DbError::unexpected("missing Git namespace"))
}

/// Shared by every Version and retained across deletion until restoration
/// is permanently closed. A late Logs write holds only its original counts.
#[derive(Debug)]
pub(crate) struct LogCounts {
    pub id: i64,
    pub queue_drops: Mutex<u64>,
    pub writer: Mutex<LogProgress>,
}

#[derive(Debug, Default)]
pub(crate) struct LogProgress {
    pub unwritten: u64,
    pub since_trim: Option<u64>,
}

pub struct Registry {
    pub(crate) source_installation: String,
    bindings: std::sync::OnceLock<std::collections::BTreeMap<i64, git_bindings::Active>>,
    git: crate::hosted_git::Repositories,
    issuer: crate::serving::Issuer,
    database: Arc<PlatformDatabase>,
    own: Arc<OwnDatabases>,
    /// What memory holds of every Application, by name: one entry per
    /// Application. Held only for a lookup or an insert, never across an
    /// await.
    held: RwLock<HashMap<Arc<ApplicationName>, Held>>,
    /// The number of forgettings so far, each one's `epoch`.
    forgotten: AtomicU64,
    /// The readings of what memory does not know under way, shared with
    /// crate::resources: at most [`crate::resources::READ_BACKS`] in the
    /// program. A request that finds them all taken is `503` at once.
    reading_back: Arc<Semaphore>,
    /// One per Application with requests or a pending deletion. Taken only while
    /// [`Registry::held`] is held (read or written), after it, and never
    /// across an await.
    requests: Mutex<HashMap<Arc<ApplicationName>, memory::Requests>>,
    /// At most one per live or restorable Application. Insert only during
    /// lookup under `held`, before deletion can invalidate the snapshot.
    log_counts: Mutex<HashMap<i64, Arc<LogCounts>>>,
    /// Who is in each Group of the platform (crate::administrators follows
    /// it): what an opening is decided with, taken at each request.
    groups: Arc<crate::platform_groups::GroupsMemory>,
    /// The installation's retention period for future deletions, from memory.
    retention: Arc<crate::retention::Installation>,
    /// The bound private Storage root, for deleting an expired
    /// Application's private namespaces.
    private_root: Arc<PrivateRoot>,
    /// What loads a bundle sent to be a Version (the runner, given once it is
    /// started by `platform`). Until then a Version cannot be loaded, and
    /// is not made ("A Version is never made unchecked").
    loader: std::sync::OnceLock<Arc<dyn crate::load::Loader>>,
}

/// The local run can create its Application, send a Version and prune
/// older bundles on the same project database.
pub(crate) struct ProjectVersions<'a>(&'a Arc<Registry>);

impl ProjectVersions<'_> {
    pub(crate) async fn latest(
        &self,
        name: &ApplicationName,
        description: Option<&str>,
        builder: &str,
    ) -> Result<Option<VersionRecord>, DbError> {
        let Some(record) = self.0.application(name).await? else {
            self.0
                .create_application(name, description, builder)
                .await?;
            return Ok(None);
        };
        match record
            .latest_version
            .and_then(|number| crate::version_number::VersionNumber::new(number).ok())
        {
            Some(number) => self.0.version(name, number).await,
            None => Ok(None),
        }
    }

    pub(crate) async fn send(
        &self,
        name: &ApplicationName,
        version: NewVersion,
        builder: &crate::user::User,
        keep: u32,
    ) -> Result<Sent, DbError> {
        let sent = match self.0.edit(name, builder).await? {
            Decision::Allowed(editor) => editor.send(version).await?,
            Decision::Refused(why) => Sent::Denied(why),
        };
        if matches!(sent, Sent::Sent(_)) {
            self.0.forget_versions(name, keep).await?;
        }
        Ok(sent)
    }
}

impl Registry {
    pub(crate) async fn stop_git(&self, limit: std::time::Duration) {
        self.git.stop(limit).await;
    }

    pub(crate) fn project_versions<'a>(
        self: &'a Arc<Self>,
        project: &'a crate::platform_db::project::Project,
    ) -> Result<ProjectVersions<'a>, DbError> {
        project.check(&self.database)?;
        Ok(ProjectVersions(self))
    }
}

impl Registry {
    pub(crate) fn verifier(&self) -> crate::serving::Verifier {
        self.issuer.verifier()
    }

    /// Gives the registry what loads a bundle sent to be a Version; the
    /// first one given stays.
    pub(crate) fn use_loader(&self, loader: Arc<dyn crate::load::Loader>) {
        drop(self.loader.set(loader));
    }

    /// The Groups of the platform as memory knows them now.
    pub fn membership(&self) -> crate::platform_groups::Membership {
        self.groups.now()
    }

    /// Reads every Application, its serving Version and its lists from the
    /// platform database.
    ///
    /// In one transaction, every Application's row share lock is taken
    /// without waiting for the rows a write holds (`SKIP LOCKED`); then, in
    /// statements whose snapshot is after the locks, the generations, the
    /// serving Versions and the lists. An Application whose row was skipped
    /// is held as not known: a write of it was on its way; it is read back
    /// at a request once the write is settled. So one Application's waiting
    /// write keeps neither the start nor the others back.
    pub async fn load(
        database: Arc<PlatformDatabase>,
        own: Arc<OwnDatabases>,
        reading_back: Arc<Semaphore>,
        groups: Arc<crate::platform_groups::GroupsMemory>,
        retention: Arc<crate::retention::Installation>,
        private_root: Arc<PrivateRoot>,
    ) -> Result<Self, DbError> {
        let namespace = database
            .pool()
            .run(async |client: &mut Client| ensure_git_namespace(client).await)
            .await?;
        let source_installation =
            crate::hex::sha256(format!("vibe-source-installation-v2\0{namespace}").as_bytes());
        let (applications, entries, mut files) = database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                // Row locks only: nothing of this transaction must last, so
                // its commit need not wait to be flushed or replicated.
                transaction
                    .batch_execute("SET LOCAL synchronous_commit = off")
                    .await?;
                let locked = transaction
                    .query("SELECT id FROM applications WHERE expires_at IS NULL FOR SHARE SKIP LOCKED", &[])
                    .await?;
                let locked: Vec<i64> = locked
                    .iter()
                    .map(|row| column::<i64>(row, "id"))
                    .collect::<Result<_, _>>()?;
                // Statements after the locks: their snapshots are later.
                let applications = transaction
                    .query(
                        "SELECT a.id, a.name, a.lists_generation, a.serving_generation,
                                a.id = ANY ($1) AS locked, a.id AS serving_id, a.private_by_id, v.number AS serving_number,
                                v.not_found AS serving_not_found,
                                v.bundle AS serving_bundle,
                                v.declared_access AS serving_declared_access,
                                a.disabled_at IS NOT NULL AS disabled, a.disabled_generation
                         FROM applications a
                         LEFT JOIN versions v ON v.application_id = a.id
                                             AND v.number = a.serving_version
                                             AND a.id = ANY ($1) WHERE a.expires_at IS NULL",
                        &[&locked],
                    )
                    .await?;
                let entries = transaction
                    .query(
                        "SELECT application_id, kind, name FROM application_entries
                         WHERE application_id = ANY ($1)",
                        &[&locked],
                    )
                    .await?;
                let files = static_files::serving_files(&transaction, &locked).await?;
                transaction.commit().await?;
                Ok((applications, entries, files))
            })
            .await?;
        let mut lists: HashMap<i64, Lists> = HashMap::new();
        for row in &entries {
            let LoadedEntry { application, named } = LoadedEntry::from_row(row)?;
            lists.entry(application).or_default().add(&named);
        }
        let forgotten = AtomicU64::new(0);
        let mut held = HashMap::with_capacity(applications.len());
        let mut unknown = Vec::new();
        for row in &applications {
            let loaded = Loaded::from_row(row)?;
            // The row's text is the edge: a name that fails the rule is left
            // out (no request can carry one, so nothing could ask for it).
            let Ok(name) = ApplicationName::shaped(&loaded.name) else {
                continue;
            };
            let name = Arc::new(name);
            if !loaded.locked {
                unknown.push(Arc::clone(&name));
                let epoch = forgotten.fetch_add(1, Ordering::Relaxed);
                let seen = Seen {
                    id: loaded.id,
                    ..Seen::default()
                };
                held.insert(name, Held::Unknown { seen, epoch });
                continue;
            }
            let read = lists.remove(&loaded.id).unwrap_or_default();
            let kept =
                loaded
                    .kept
                    .into_kept(&name, read, files.remove(&loaded.id).unwrap_or_default());
            held.insert(name, Held::Known(Arc::new(kept)));
        }
        if !unknown.is_empty() {
            log::report(&ApplicationUnknown::of_many(
                unknown.iter().map(|n| n.as_str()).collect(),
            ));
        }
        Ok(Self {
            source_installation,
            issuer: crate::serving::Issuer::default(),
            database,
            own,
            held: RwLock::new(held),
            forgotten,
            reading_back,
            requests: Mutex::new(HashMap::new()),
            log_counts: Mutex::default(),
            groups,
            retention,
            private_root,
            loader: std::sync::OnceLock::new(),
            git: crate::hosted_git::Repositories::default(),
            bindings: std::sync::OnceLock::new(),
        })
    }

    /// The name the platform last read of the person `id` at a sign-in.
    /// Whether the platform database answers now: one statement that reads
    /// no table, for a page that shows only what memory holds and is
    /// answered `503` while the platform database cannot be reached
    /// (blackbox/CONTRACT.md, "The Dashboard: What it answers").
    pub async fn probe(&self) -> Result<(), DbError> {
        self.database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .simple_query("SELECT 1")
                    .await
                    .map(|_| ())
                    .map_err(DbError::from)
            })
            .await
    }

    pub async fn person_name(&self, id: &str) -> Result<Option<String>, DbError> {
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_opt("SELECT name FROM users WHERE id = $1", &[&id])
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        match row {
            Some(row) => column(&row, "name"),
            None => Ok(None),
        }
    }

    /// The names of the Applications memory knows to have a serving
    /// Version, sorted.
    pub fn serving_names(&self) -> Vec<ApplicationName> {
        // Each name is the key's own shared text (an `Arc`'s count raised,
        // no copy).
        let mut names: Vec<ApplicationName> = self
            .held
            .read()
            .iter()
            .filter(|(_, held)| matches!(held, Held::Known(kept) if kept.serving.is_some()))
            .map(|(name, _)| ApplicationName::clone(name))
            .collect();
        names.sort_unstable();
        names
    }
}

log::record_type! {
    /// State is not known until it is read back: of several Applications
    /// (`applications`) or of one (`application`).
    ApplicationUnknown<'a> = "application-unknown", Warn {
        #[serde(skip_serializing_if = "Option::is_none")]
        applications: Option<Vec<&'a str>>,
        #[serde(skip_serializing_if = "Option::is_none")]
        application: Option<&'a str>,
    }
}

impl<'a> ApplicationUnknown<'a> {
    /// Several Applications.
    pub(crate) fn of_many(applications: Vec<&'a str>) -> Self {
        Self {
            applications: Some(applications),
            application: None,
        }
    }

    /// One Application.
    pub(crate) fn of_one(application: &'a str) -> Self {
        Self {
            applications: None,
            application: Some(application),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::origin::RESERVED_NAMES;

    /// The rule of an Application's name, as `check_name` had it before the
    /// name became a type: what is accepted, and what is refused as what.
    #[test]
    fn names_are_lower_case_dns_labels_not_punycode_not_the_platforms_own() {
        for name in ["a", "0", "my-app", "x--y", "xn-a", "apis", "my-api", "www1"] {
            assert_eq!(
                ApplicationName::new(name).map(ApplicationName::into_string),
                Ok(name.to_owned()),
                "{name}"
            );
            assert!(ApplicationName::check_shaped(name).is_ok(), "{name}");
        }
        let long = "a".repeat(64);
        for name in [
            "",
            "A",
            "-a",
            "a-",
            "a.b",
            "a_b",
            "zoë",
            "xn--a",
            "xn--",
            long.as_str(),
        ] {
            assert_eq!(
                ApplicationName::new(name),
                Err(NameProblem::Invalid),
                "{name}"
            );
            assert_eq!(
                ApplicationName::shaped(name),
                Err(NameProblem::Invalid),
                "{name}"
            );
        }
        for name in RESERVED_NAMES {
            assert_eq!(
                ApplicationName::new(name),
                Err(NameProblem::Reserved),
                "{name}"
            );
            let shaped = ApplicationName::shaped(name).expect("shaped");
            assert!(shaped.is_reserved(), "{name}");
        }
    }
}
