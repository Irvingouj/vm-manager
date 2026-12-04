use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::platform_db::Client;
use tokio::time::Instant;
use tokio_postgres::Row;
use tokio_postgres::error::SqlState;

use crate::calendar::Finite;
use crate::credentials::NotServed;
use crate::log;
use crate::platform_db::{DbError, FromRow, all, column};
use crate::resource_name::ResourceName;
use crate::storage::{Directory, Location};
use crate::throttle::Throttle;
use crate::who::{EntryKind, Named};

use super::register::StoredTexts;

use super::connection::sealed;
use super::holders::Holders;
use super::resource::{Database, Granted, Grants, Resource, Unserved};
use super::{
    READ_BACK_WAIT, RESOURCE_COLUMNS, ResourceKind, Resources, StoredLevel, StoredResource,
};

/// What a reading of a Resource's row found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReadBack {
    /// Its Grants (and the rest of the row) are known now.
    Known,
    /// No row: the Resource was removed. It is let go from memory.
    Removed,
    /// It still cannot be told (a write on its way, or no time).
    Unknown,
}

impl Resources {
    /// The Resource `name`: from memory, or else from the platform
    /// database (a registration whose answer was lost, landed since), with
    /// its Grants, read under its row's share lock taken without waiting,
    /// and then held in memory. For the API's requests that name a
    /// Resource; operations look in memory only.
    pub async fn find(&self, name: &ResourceName) -> Result<Option<Arc<Resource>>, DbError> {
        if let Some(found) = self.get(name.as_str()) {
            return Ok(Some(found));
        }
        let read = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                // Row locks only: nothing of this transaction must last.
                transaction
                    .batch_execute("SET LOCAL synchronous_commit = off")
                    .await?;
                let found = transaction
                    .query_opt(
                        concat!(
                            "SELECT ",
                            RESOURCE_COLUMNS!(),
                            " FROM resources r WHERE r.name = $1 FOR SHARE NOWAIT"
                        ),
                        &[&name.as_str()],
                    )
                    .await?;
                let Some(found) = found else {
                    return Ok(None);
                };
                let id: i64 = column(&found, "id")?;
                let grants = transaction
                    .query(
                        "SELECT kind, name, access, revision, granted_by, granted_at
                               FROM grants WHERE resource_id = $1",
                        &[&id],
                    )
                    .await?;
                transaction.commit().await?;
                Ok(Some((found, grants)))
            })
            .await?;
        let Some((row, grants)) = read else {
            return Ok(None);
        };
        let resource = self.resource_of(StoredResource::from_row(&row)?)?;
        // At most once a minute, as any operation that meets it.
        resource.mention_unserved(log::Mention::OncePerMinute);
        if let Some(directory) = resource.storage() {
            // Its own bound: one Resource, on an API request.
            directory
                .opening(tokio::time::Instant::now() + crate::storage::OPERATION_TIME)
                .await;
        }
        let revision = resource.known_revision();
        *resource.grants.write() = Grants::Known {
            grants: grants_of(all::<StoredGrant>(&grants)?),
            revision,
        };
        let resource = Arc::new(resource);
        let held = Arc::clone(
            self.all
                .write()
                .entry(resource.name.clone())
                .or_insert(resource),
        );
        Ok(Some(held))
    }

    /// Whether memory has forgotten the Grants of any Resource now: one
    /// atomic load, no lock.
    pub fn any_grants_unknown(&self) -> bool {
        self.unknown.load(Ordering::SeqCst) > 0
    }

    /// Reads `resource`'s Grants back when memory does not know them, and
    /// answers whether it knows them after. Never waits for the platform
    /// database: at most [`READ_BACKS`] readings at once in the program
    /// (one more is not made), done by `deadline` (the caller's, shared by
    /// all its readings), and not made while a write of a Grant is on its
    /// way (the row is locked).
    pub async fn read_back(&self, resource: &Resource, deadline: Instant) -> ReadBack {
        if resource.forgotten_at().is_none() {
            return ReadBack::Known;
        }
        if Instant::now() >= deadline {
            return ReadBack::Unknown;
        }
        // The Resource's write turn: a reading never installs while a write
        // of its row is between the database and memory, and never before a
        // reading that began earlier. Taken before the program's place for a
        // reading, so that readings waiting for one Resource's write do not
        // hold the places the other Resources' readings need.
        let Ok(_turn) = tokio::time::timeout_at(deadline, resource.writes.lock()).await else {
            return ReadBack::Unknown;
        };
        let Ok(_permit) = self.reading_back.try_acquire() else {
            return ReadBack::Unknown;
        };
        self.read_back_locked(resource, deadline).await
    }

    /// The reading and the install, for a caller that already holds the
    /// Resource's write turn: a write's own answer, read after it wrote and
    /// before the turn is given back, so memory is never older than the row.
    pub async fn read_back_locked(&self, resource: &Resource, deadline: Instant) -> ReadBack {
        let Some(began) = resource.forgotten_at() else {
            return ReadBack::Known;
        };
        if Instant::now() >= deadline {
            return ReadBack::Unknown;
        }
        let read = tokio::time::timeout_at(deadline, self.row_of(resource.id))
            .await
            .unwrap_or_else(|_| {
                Err(DbError::timed_out(
                    "reading a Resource's row back",
                    READ_BACK_WAIT,
                ))
            });
        match read {
            Ok(Some(row)) => {
                // The row whole, prepared before the one lock that decides
                // whether the reading is taken: its texts, and for a
                // database its stored connection opened or not.
                let texts = StoredTexts {
                    description: row.description.clone(),
                    owner: row.owner.clone(),
                    contact: row.contact.clone(),
                };
                let storage_before = resource.storage();
                let pending = resource.pending_location();
                let row_location: Option<std::path::PathBuf> = if row.kind == ResourceKind::Storage
                {
                    sealed::open_location(&row.connection).map(|location| {
                        let Location::Directory { directory } = location;
                        std::path::PathBuf::from(directory)
                    })
                } else {
                    None
                };
                // A location change whose answer was lost: when the row
                // holds another place than the one it was to, the change
                // did not land, and exactly what it made there is undone
                // (never a marker or staging that was there before).
                let stale = pending.as_ref().and_then(|pending| {
                    row_location
                        .as_ref()
                        .filter(|path| **path != pending.path)
                        .map(|_| (pending.path.clone(), pending.made))
                });
                // A reading that finds the row forgets who asked for a
                // removal: it did not land.
                resource.clear_removal();
                let reach = self.reach_of(resource, &row);
                let storage_changed = matches!(reach, Some(ReachRead::Storage(_)));
                let installed = resource.install_read(
                    row.grants,
                    texts,
                    reach,
                    row.grants_revision,
                    began,
                    &self.unknown,
                );
                if installed {
                    if storage_changed && let Some(directory) = resource.storage() {
                        // The new place is opened now, as `find` opens a
                        // Storage Resource it reads, in the reading's time;
                        // past it, the first operation opens it.
                        directory.opening(deadline).await;
                    }
                    let left = deadline.saturating_duration_since(Instant::now());
                    if storage_changed {
                        // The change landed: its record is written (by the
                        // install, before this), and the old directory's
                        // marker and empty staging go, in the time the
                        // reading has left.
                        if let (Some(old), Some(path)) = (&storage_before, &row_location)
                            && old.path() != path.as_path()
                        {
                            old.clean(left).await;
                        }
                    } else if let (Some(pending), Some(path)) = (&pending, &row_location)
                        && pending.path == *path
                        && let Some(pending) = resource.take_location_change()
                    {
                        // Memory already held the place the row has: the
                        // change is in force and its record is owed.
                        log::report(&super::resource::ResourceLocationChanged {
                            resource: &resource.name,
                            by: &pending.by,
                        });
                    }
                }
                if let Some((path, made)) = stale {
                    resource.clear_location_change();
                    if let Some(root) = &self.root {
                        let backend = Directory::new(
                            &resource.name,
                            &path,
                            Some(Arc::clone(root)),
                            &self.files,
                        );
                        let left = deadline.saturating_duration_since(Instant::now());
                        backend.undo_made(made, left).await;
                    }
                }
            }
            // A reading that finds no row means the Resource was removed:
            // it is let go from memory, at once and for good.
            Ok(None) => {
                // A removal found out: its record is written (by the let
                // go, before this), and its directory is cleaned as an
                // answered removal would, in the time left.
                let storage = resource.storage();
                let held = self.forget_removed(resource);
                // Cleaned only while the directory is held: without the
                // hold (the claims are full) it is left, as one that could
                // not be cleaned in time.
                if let (Some(directory), Some(_held)) = (storage, &held) {
                    let left = deadline.saturating_duration_since(Instant::now());
                    directory.clean(left).await;
                }
                drop(held);
                return ReadBack::Removed;
            }
            Err(error) => {
                // A write on its way is no failure: it is waited out by
                // trying again later.
                if error.code() != Some(&SqlState::LOCK_NOT_AVAILABLE) {
                    unknown(&resource.name, &error);
                }
            }
        }
        if resource.grants_known() {
            ReadBack::Known
        } else {
            ReadBack::Unknown
        }
    }

    /// What a reading of the row says a database Resource is reached by
    /// now, when that is not what memory holds: its opened connection with
    /// new pools, or why it is not served. `None` for a row sealed as memory
    /// has it (taken as it is: its pools and their connections stay, and a
    /// problem already said is not said again), and for a Storage Resource
    /// (its location is pass B's). The caller holds the Resource's write
    /// turn, so what memory holds does not change between this and the
    /// install.
    fn reach_of(&self, resource: &Resource, row: &StoredRow) -> Option<ReachRead> {
        if row.kind == ResourceKind::Storage {
            let location = sealed::open_location(&row.connection)?;
            let Location::Directory { directory } = location;
            let path = std::path::PathBuf::from(directory);
            if resource
                .storage()
                .is_some_and(|held| held.path() == path.as_path())
            {
                return None;
            }
            let backend = Directory::new(
                &resource.name,
                &path,
                self.root.as_ref().map(Arc::clone),
                &self.files,
            );
            return Some(ReachRead::Storage(backend));
        }
        if row.kind != ResourceKind::Postgres {
            return None;
        }
        let unserved = |problem: NotServed| {
            (!resource.reached_as(Err(problem))).then(|| {
                Database::Unserved(Unserved {
                    problem,
                    said: Throttle::default(),
                })
            })
        };
        let Some(vault) = &self.vault else {
            return Some(ReachRead::Database(unserved(NotServed::NoSecretKey)?));
        };
        if !crate::credentials::seal::is_sealed(&row.connection) {
            return Some(ReachRead::Database(unserved(NotServed::NotSealed)?));
        }
        match sealed::open(&row.connection, vault, resource.id, &resource.name) {
            Some(connection) => {
                if resource.reached_as(Ok(&connection)) {
                    return None;
                }
                // Copied once, for a Resource whose logins changed.
                let pools =
                    connection
                        .clone()
                        .into_pools(&resource.name, &self.limits, &self.current);
                Some(ReachRead::Database(Database::Served { pools, connection }))
            }
            None => Some(ReachRead::Database(unserved(NotServed::DoesNotOpen)?)),
        }
    }

    /// The Resource's row whole (its stored connection, texts and kind) and
    /// its Grants, never earlier than a write of them: in one transaction,
    /// its row's share lock taken without waiting (`NOWAIT`: a write holds
    /// the row's lock until its commit is done, so while one is on its way
    /// this fails at once with `lock_not_available`), then, in statements
    /// whose snapshot is after the lock was got, the Grants. `None` for no
    /// such Resource.
    async fn row_of(&self, id: i64) -> Result<Option<StoredRow>, DbError> {
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                // Row locks only: nothing of this transaction must last, so
                // its commit need not wait to be flushed or replicated.
                transaction
                    .batch_execute("SET LOCAL synchronous_commit = off")
                    .await?;
                let found = transaction
                    .query_opt(
                        "SELECT connection, description, owner, contact, kind, grants_revision
                           FROM resources WHERE id = $1 FOR SHARE NOWAIT",
                        &[&id],
                    )
                    .await?;
                let Some(found) = found else {
                    return Ok(None);
                };
                let rows = transaction
                    .query(
                        "SELECT kind, name, access, revision, granted_by, granted_at
                               FROM grants WHERE resource_id = $1",
                        &[&id],
                    )
                    .await?;
                transaction.commit().await?;
                Ok(Some(StoredRow {
                    grants: grants_of(all::<StoredGrant>(&rows)?),
                    ..StoredRow::from_row(&found)?
                }))
            })
            .await?;
        Ok(row)
    }
}

/// What a reading of a Resource's row says it is reached by now: a
/// database's opened connection or why not, or a Storage Resource's place.
#[expect(
    clippy::large_enum_variant,
    reason = "one per read-back, moved into memory at once, never held in a collection"
)]
pub(super) enum ReachRead {
    Database(Database),
    Storage(Directory),
}

impl FromRow for StoredRow {
    type Error = DbError;

    /// Its columns `connection`, `description`, `owner`, `contact`, `kind`
    /// and `grants_revision`; its Grants are read from other rows.
    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            connection: column(row, "connection")?,
            description: column(row, "description")?,
            owner: column(row, "owner")?,
            contact: column(row, "contact")?,
            kind: column(row, "kind")?,
            grants_revision: column(row, "grants_revision")?,
            grants: Holders::default(),
        })
    }
}

/// A Resource's row as the read-back finds it.
#[derive(Debug)]
struct StoredRow {
    connection: Vec<u8>,
    description: String,
    owner: String,
    contact: String,
    kind: ResourceKind,
    grants_revision: i64,
    grants: Holders,
}

/// A record of something that could not be read back, without the
/// database's own words (which could name a role).
pub(super) fn unknown(resource: &ResourceName, error: &DbError) {
    log::report(&super::GrantsUnknown::failed(resource, error.to_string()));
}

/// A record of a Resource that could not be found again, without the
/// database's own words.
pub(super) fn resource_unknown(resource: &ResourceName, error: &DbError) {
    log::report(&ResourceUnknown {
        resource,
        error: error.to_string(),
    });
}

log::record_type! {
    /// A Resource's registration could not be read back.
    ResourceUnknown<'a> = "resource-unknown", Info { resource: &'a ResourceName, error: String }
}

/// The Grants of rows `kind, name, access, revision`, by holder.
///
/// A row whose name fails the rule of its kind (no write of the program
/// stores one; it can only be edited by hand) is kept as written, as before
/// the types, and reaches no User.
pub(super) fn grants_of(stored: Vec<StoredGrant>) -> Holders {
    let mut holders = Holders::default();
    for StoredGrant { holder, granted } in stored {
        holders.insert(holder, granted);
    }
    holders
}

/// A Grant as the columns `kind`, `name`, `access`, `revision`,
/// `granted_by` and `granted_at` hold it, with its holder.
pub(super) struct StoredGrant {
    pub(super) holder: Named,
    pub(super) granted: Granted,
}

impl FromRow for StoredGrant {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let granted_by: Option<String> = column(row, "granted_by")?;
        let granted_at = column::<Finite>(row, "granted_at")?.0;
        let kind: EntryKind = column(row, "kind")?;
        Ok(Self {
            holder: Named::of_stored(kind, column::<String>(row, "name")?),
            granted: Granted {
                level: StoredLevel::from_row(row)?.0,
                revision: column(row, "revision")?,
                granted_by: granted_by.map(Arc::from),
                granted_at,
            },
        })
    }
}

/// A [`StoredGrant`] with the Resource it is of (`resource_id`).
pub(super) struct GrantOfResource {
    pub(super) resource: i64,
    pub(super) grant: StoredGrant,
}

impl FromRow for GrantOfResource {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            resource: column(row, "resource_id")?,
            grant: StoredGrant::from_row(row)?,
        })
    }
}

#[cfg(test)]
mod grants_of_tests {
    use super::*;

    fn stored(group: &str) -> StoredGrant {
        StoredGrant {
            holder: Named::of_stored(EntryKind::Group, group.to_owned()),
            granted: Granted {
                level: authz::AccessLevel::Read,
                revision: 1,
                granted_by: None,
                granted_at: None,
            },
        }
    }

    /// The reload path (`row_of`, `grants_of`) and the start-up load
    /// (`read.entry(..).insert(grant.holder, ..)`) both keep a stored Group
    /// that breaks the rule as written, and it reaches nobody.
    #[test]
    fn a_stored_grant_whose_group_breaks_the_rule_is_kept_as_written_and_matches_nobody() {
        let kept = grants_of(vec![stored("staff"), stored(""), stored("a\u{7}b")]);
        assert_eq!(kept.len(), 3);
        let listed: Vec<&str> = kept.each().map(|held| held.name).collect();
        assert_eq!(listed, ["", "a\u{7}b", "staff"]);
        let mut reaching = Vec::new();
        let mut platform = Vec::new();
        kept.reaching(
            "ada",
            &["staff", "a\u{7}b", ""],
            &crate::platform_groups::Membership::none(),
            &mut reaching,
            &mut platform,
        );
        let matching: Vec<authz::Holder<'_>> = reaching.iter().map(|g| g.holder).collect();
        assert_eq!(matching, [authz::Holder::Group("staff")]);
    }

    /// A Resource's stored name that breaks the rule is carried as written
    /// (loaded and listed), and equals no valid name.
    #[test]
    fn a_stored_resource_name_that_breaks_the_rule_is_kept_as_written() {
        let odd = ResourceName::from_stored("Not A Name".to_owned());
        assert_eq!(odd.as_str(), "Not A Name");
        assert!(
            ResourceName::new("Not A Name").is_ok_and(|n| n != odd)
                || ResourceName::new("Not A Name").is_err()
        );
        let mut all = std::collections::BTreeMap::new();
        all.insert(odd, 1);
        all.insert(ResourceName::new("orders").expect("a name"), 2);
        assert_eq!(all.len(), 2);
        assert!(all.contains_key("Not A Name"));
    }
}
