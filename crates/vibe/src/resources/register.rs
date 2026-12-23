use std::sync::Arc;
use std::sync::atomic::Ordering;

use crate::platform_db::Client;
use parking_lot::{Mutex, RwLock};
use tokio::sync::Semaphore;
use tokio_postgres::Row;

use crate::calendar::Timestamp;
use crate::log;
use crate::platform_db::{Count, DbError, FromRow, Id, column};
use crate::storage::Location;
use crate::storage::directory::HeldPath;

use super::connection::Connection;
use super::connection::sealed;
use super::holders::Holders;
use super::read_back::resource_unknown;
use super::resource::{
    ConnectionSnapshot, Database, Grants, NewReach, NewResource, PULLS_AT_ONCE, Reach,
    ReportedOnce, Resource, Texts,
};
use super::{
    Inserted, LocationChanged, MAX_RESOURCES, Registered, Removed, Replaced, ResourceKind,
    ResourceName, Resources,
};

/// The texts of a Resource's row: `description`, `owner` and `contact`.
pub struct StoredTexts {
    pub description: String,
    pub owner: String,
    pub contact: String,
}

impl FromRow for StoredTexts {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            description: column(row, "description")?,
            owner: column(row, "owner")?,
            contact: column(row, "contact")?,
        })
    }
}

/// What registering a Resource answers: its `id` and `created_at`.
struct InsertedRow {
    id: i64,
    created_at: Timestamp,
}

impl FromRow for InsertedRow {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "id")?,
            created_at: column(row, "created_at")?,
        })
    }
}

impl super::StandIns<'_> {
    pub(crate) async fn register(
        &self,
        new: NewResource,
        builder: &str,
    ) -> Result<Registered, DbError> {
        self.0.insert(new, builder).await
    }

    pub(crate) async fn clear(&self) -> Result<(), DbError> {
        for resource in self.0.list() {
            self.0.unregister(&resource.name).await?;
        }
        Ok(())
    }
}

impl Resources {
    pub(crate) async fn register(
        &self,
        new: NewResource,
        approval: &crate::administrators::Approval,
    ) -> Result<Registered, DbError> {
        self.insert(new, approval.actor().as_str()).await
    }

    /// Registers `new`, by `by`. The name is a
    /// [`ResourceName`]. Does not connect to the database.
    ///
    /// A database Resource's connection is sealed in the program before the
    /// `INSERT` that carries it is built (crate::credentials): in one
    /// transaction, its row's id is taken from the sequence first, the
    /// associated data is bound to that id and the name, and the `INSERT`
    /// sends sealed bytes and never a clear credential. One transaction, so
    /// that a registration whose answer is lost is still one write that may
    /// land.
    async fn insert(&self, new: NewResource, by: &str) -> Result<Registered, DbError> {
        let kind = match &new.reach {
            NewReach::Database(_) => ResourceKind::Postgres,
            NewReach::Storage { .. } => ResourceKind::Storage,
        };
        let kind_name = kind.word();
        let inserted = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                // The cap is decided under the table's own lock, so two
                // registrations at the 999th cannot both pass; ACCESS SHARE
                // readers (the start's load) are not blocked.
                transaction
                    .batch_execute("LOCK TABLE resources IN SHARE ROW EXCLUSIVE MODE")
                    .await?;
                let counted = transaction
                    .query_one("SELECT count(*) AS count FROM resources", &[])
                    .await?;
                let Count(count) = Count::from_row(&counted)?;
                if usize::try_from(count).unwrap_or(usize::MAX) >= MAX_RESOURCES {
                    return Ok(Inserted::TooMany);
                }
                let row = match &new.reach {
                    NewReach::Database(connection) => {
                        let vault = self.vault.as_ref().ok_or_else(|| {
                            DbError::unexpected(
                                "a database Resource cannot be registered without the key",
                            )
                        })?;
                        let next = transaction
                            .query_one(
                                "SELECT nextval(pg_get_serial_sequence('resources', 'id')) AS id",
                                &[],
                            )
                            .await?;
                        let Id(id) = Id::from_row(&next)?;
                        let stored =
                            sealed::seal(connection, vault, id, &new.name).ok_or_else(|| {
                                DbError::unexpected("a Resource's connection cannot be sealed")
                            })?;
                        transaction
                            .query_opt(
                                "INSERT INTO resources (id, name, kind, description, owner,
                                                            contact, connection, created_by)
                                     OVERRIDING SYSTEM VALUE
                                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                                     ON CONFLICT (name) DO NOTHING
                                     RETURNING id, created_at",
                                &[
                                    &id,
                                    &new.name.as_str(),
                                    &kind_name,
                                    &new.description,
                                    &new.owner,
                                    &new.contact,
                                    &stored,
                                    &by,
                                ],
                            )
                            .await
                    }
                    NewReach::Storage { location, .. } => {
                        let stored = sealed::seal_location(location).ok_or_else(|| {
                            DbError::unexpected("a Resource's location cannot be stored")
                        })?;
                        transaction
                            .query_opt(
                                "INSERT INTO resources (name, kind, description, owner,
                                                            contact, connection, created_by)
                                     VALUES ($1, $2, $3, $4, $5, $6, $7)
                                     ON CONFLICT (name) DO NOTHING
                                     RETURNING id, created_at",
                                &[
                                    &new.name.as_str(),
                                    &kind_name,
                                    &new.description,
                                    &new.owner,
                                    &new.contact,
                                    &stored,
                                    &by,
                                ],
                            )
                            .await
                    }
                }?;
                transaction.commit().await?;
                Ok(Inserted::One(row))
            })
            .await;
        let row = match inserted {
            Ok(Inserted::TooMany) => return Ok(Registered::TooMany),
            Ok(Inserted::One(Some(row))) => row,
            Ok(Inserted::One(None)) => {
                // Registered before, perhaps by a registration whose answer
                // was lost: known from this answer on.
                if let Err(error) = self.find(&new.name).await {
                    resource_unknown(&new.name, &error);
                }
                return Ok(Registered::NameTaken);
            }
            // The insert may still commit after this answer. A Storage
            // command retains the claim and arranges recovery. A later
            // lookup by name can also discover the row.
            Err(error) => return Err(error),
        };
        let registered = InsertedRow::from_row(&row)?;
        let resource = Arc::new(Resource {
            id: registered.id,
            created_at: registered.created_at,
            kind,
            reach: match new.reach {
                NewReach::Database(connection) => {
                    // Copied once, as the Resource is registered.
                    let kept = connection.clone();
                    let pools = connection.into_pools(&new.name, &self.limits, &self.current);
                    Reach::Database(RwLock::new(Database::Served {
                        pools,
                        connection: kept,
                    }))
                }
                NewReach::Storage { backend, .. } => Reach::Storage(RwLock::new(backend)),
            },
            name: new.name,
            texts: RwLock::new(Texts {
                description: Arc::from(new.description),
                owner: Arc::from(new.owner),
                contact: Arc::from(new.contact),
            }),
            created_by: by.to_owned(),
            grants: RwLock::new(Grants::Known {
                grants: Holders::default(),
                revision: 0,
            }),
            writes: tokio::sync::Mutex::new(()),
            pulls: Arc::new(Semaphore::new(PULLS_AT_ONCE)),
            removal: Mutex::new(None),
            removal_reported: ReportedOnce::default(),
            location_change: Mutex::new(None),
        });
        self.all
            .write()
            .entry(resource.name.clone())
            .or_insert_with(|| Arc::clone(&resource));
        Ok(Registered::Registered(resource))
    }

    /// Takes new description, owner and contact for `name`, in one
    /// transaction that takes the row's lock first; `None` when the row is
    /// not there. Answers the row's whole texts afterwards.
    pub(crate) async fn change_texts(
        &self,
        id: i64,
        resource_name: &ResourceName,
        description: Option<&str>,
        owner: Option<&str>,
        contact: Option<&str>,
    ) -> Result<Option<StoredTexts>, DbError> {
        self.database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let found = transaction
                    .query_opt(
                        "SELECT description, owner, contact FROM resources
                          WHERE id = $1 AND name = $2 FOR NO KEY UPDATE",
                        &[&id, &resource_name.as_str()],
                    )
                    .await?;
                let Some(row) = found else {
                    transaction.commit().await?;
                    return Ok(None);
                };
                let StoredTexts {
                    description: stored_description,
                    owner: stored_owner,
                    contact: stored_contact,
                } = StoredTexts::from_row(&row)?;
                let description = description.map_or(stored_description, str::to_owned);
                let owner = owner.map_or(stored_owner, str::to_owned);
                let contact = contact.map_or(stored_contact, str::to_owned);
                transaction
                    .execute(
                        "UPDATE resources
                            SET description = $2, owner = $3, contact = $4
                          WHERE id = $1 AND name = $5",
                        &[&id, &description, &owner, &contact, &resource_name.as_str()],
                    )
                    .await?;
                transaction.commit().await?;
                Ok(Some(StoredTexts {
                    description,
                    owner,
                    contact,
                }))
            })
            .await
    }

    /// A write of a Resource's row whose answer was lost: its Grants, and
    /// the row whole, are not known until they are read back.
    pub(crate) fn write_failed(&self, resource: &Resource) {
        let epoch = self.forgotten.fetch_add(1, Ordering::Relaxed);
        resource.forget(epoch, &self.unknown);
        log::report(&super::GrantsUnknown::of_one(&resource.name));
    }

    /// What replacing a Resource's logins came to.
    pub(crate) async fn replace_connection(
        &self,
        expected: ConnectionSnapshot<'_>,
        new: &Connection,
    ) -> Result<Replaced, DbError> {
        let id = expected.resource().id;
        let resource_name = &expected.resource().name;
        let vault = self.vault.as_ref().ok_or_else(|| {
            DbError::unexpected("a Resource's logins cannot be sealed without the key")
        })?;
        self.database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let found = transaction
                    .query_opt(
                        "SELECT connection FROM resources
                          WHERE id = $1 AND name = $2 FOR NO KEY UPDATE",
                        &[&id, &resource_name.as_str()],
                    )
                    .await?;
                let Some(row) = found else {
                    transaction.commit().await?;
                    return Ok(Replaced::NoSuchResource);
                };
                let stored: Vec<u8> = row.try_get("connection")?;
                // A concurrent repair can change an unreadable row into
                // a readable one while the login probe runs.
                if !expected.unchanged(&stored, vault) {
                    transaction.commit().await?;
                    return Ok(Replaced::ChangedMeanwhile);
                }
                let sealed = sealed::seal(new, vault, id, resource_name).ok_or_else(|| {
                    DbError::unexpected("a Resource's connection cannot be sealed")
                })?;
                transaction
                    .execute(
                        "UPDATE resources SET connection = $2 WHERE id = $1",
                        &[&id, &sealed],
                    )
                    .await?;
                transaction.commit().await?;
                Ok(Replaced::Replaced)
            })
            .await
    }

    /// Serves `resource` with `connection` from now on: every operation
    /// sent after this takes the new pools; the old pools close when their
    /// last operation lets go.
    pub(crate) fn install_connection(&self, resource: &Resource, connection: Connection) {
        let pools = connection
            .clone()
            .into_pools(&resource.name, &self.limits, &self.current);
        resource.replace_pools(pools, connection);
    }

    /// Changes `name`'s stored place to `new`, in one transaction that
    /// takes the row's lock first, when the row still holds `expected`'s
    /// place; `Same` when it already holds `new`. The caller installs the
    /// opened directory in memory once the row is certainly written.
    pub(crate) async fn change_location(
        &self,
        id: i64,
        resource_name: &ResourceName,
        expected: &std::path::Path,
        new: &Location,
    ) -> Result<LocationChanged, DbError> {
        let stored_new = sealed::seal_location(new)
            .ok_or_else(|| DbError::unexpected("a Resource's location cannot be stored"))?;
        let new_path = match new {
            Location::Directory { directory } => std::path::PathBuf::from(directory),
        };
        self.database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let found = transaction
                    .query_opt(
                        "SELECT connection FROM resources WHERE id = $1 AND name = $2 FOR NO KEY UPDATE",
                        &[&id, &resource_name.as_str()],
                    )
                    .await
                    ?;
                let Some(row) = found else {
                    transaction.commit().await?;
                    return Ok(LocationChanged::NoSuchResource);
                };
                let stored: Vec<u8> = row.try_get("connection")?;
                let current = sealed::open_location(&stored).ok_or_else(|| {
                    DbError::unexpected("a Resource's stored location cannot be read")
                })?;
                let current_path = match current {
                    Location::Directory { directory } => std::path::PathBuf::from(directory),
                };
                if current_path == new_path {
                    transaction.commit().await?;
                    return Ok(LocationChanged::Same);
                }
                if current_path != expected {
                    transaction.commit().await?;
                    return Ok(LocationChanged::ChangedMeanwhile);
                }
                transaction
                    .execute(
                        "UPDATE resources SET connection = $2 WHERE id = $1 AND name = $3",
                        &[&id, &stored_new, &resource_name.as_str()],
                    )
                    .await
                    ?;
                transaction.commit().await?;
                Ok(LocationChanged::Changed)
            })
            .await
    }

    /// Removes `name`'s row and its Grants, in one transaction that takes
    /// the row's lock first; the caller lets the Resource go from memory
    /// once this says the row is certainly gone (`forget_removed`). Its
    /// pools close once the last request holding it lets go.
    pub(crate) async fn remove(
        &self,
        id: i64,
        resource_name: &ResourceName,
    ) -> Result<Removed, DbError> {
        let removed = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let found = transaction
                    .query_opt(
                        "SELECT 1 FROM resources WHERE id = $1 AND name = $2 FOR NO KEY UPDATE",
                        &[&id, &resource_name.as_str()],
                    )
                    .await?;
                let Some(_row) = found else {
                    transaction.commit().await?;
                    return Ok(None);
                };
                let counted = transaction
                    .query_one(
                        "SELECT count(*) AS count FROM grants WHERE resource_id = $1",
                        &[&id],
                    )
                    .await?;
                let Count(grants) = Count::from_row(&counted)?;
                transaction
                    .execute("DELETE FROM grants WHERE resource_id = $1", &[&id])
                    .await?;
                transaction
                    .execute("DELETE FROM resources WHERE id = $1", &[&id])
                    .await?;
                transaction.commit().await?;
                Ok(Some(grants))
            })
            .await?;
        Ok(match removed {
            Some(grants) => Removed::Removed {
                grants: u64::try_from(grants).unwrap_or(0),
            },
            None => Removed::NoSuchResource,
        })
    }

    /// Removes the Resource `name` and its Grants, in the database and then
    /// in memory, before this returns; `false` when there was none. Its
    /// pools close once the last request holding it lets go. For the local
    /// run, whose Resources are made again from the project at each run.
    async fn unregister(&self, name: &ResourceName) -> Result<bool, DbError> {
        let removed = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                transaction
                    .execute(
                        "DELETE FROM grants WHERE resource_id IN
                           (SELECT id FROM resources WHERE name = $1)",
                        &[&name.as_str()],
                    )
                    .await?;
                let removed = transaction
                    .execute("DELETE FROM resources WHERE name = $1", &[&name.as_str()])
                    .await?;
                transaction.commit().await?;
                Ok(removed > 0)
            })
            .await?;
        let gone = self.all.write().remove(name);
        if let Some(gone) = gone {
            gone.let_go(&self.unknown);
        }
        Ok(removed)
    }

    /// Lets `resource` go from memory because its row is certainly gone:
    /// removed from the map (only the very Resource, never one registered
    /// under its name meanwhile), its Grants `LetGo`, and the count of
    /// unknown Resources down by one exactly. Its pools close when the
    /// last request or operation holding it lets go. `false` when memory
    /// did not hold this one.
    pub(crate) fn forget_removed(&self, resource: &Resource) -> Option<HeldPath> {
        // The directory is held before the Resource leaves the map, and
        // until the caller's cleaning ends: at no moment is it neither a
        // Resource's nor held, so a registration of that name and directory
        // meanwhile never takes a marker that is about to be removed.
        let held = resource
            .storage()
            .and_then(|directory| self.root.as_ref()?.hold(&directory));
        let removed = {
            let mut all = self.all.write();
            match all.get(&resource.name) {
                Some(held) if held.id == resource.id => {
                    all.remove(&resource.name);
                    true
                }
                _ => false,
            }
        };
        if removed {
            resource.let_go(&self.unknown);
            // A removal whose answer was lost owes its record to whoever
            // finds the row gone: the pending is taken here, and the record
            // is written once for the Resource (`report_removal`), so the
            // API, which writes it when it knows the answer, and this
            // reading cannot both write it, in either order or together.
            if let Some(by) = resource.take_removal() {
                resource.report_removal(&by);
            }
            held
        } else {
            None
        }
    }
}

log::record_type! {
    /// A Resource was removed.
    ResourceRemoved<'a> = "resource-removed", Info { resource: &'a ResourceName, by: &'a str }
}
