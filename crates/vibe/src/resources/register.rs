use std::collections::BTreeMap;
use std::sync::atomic::Ordering;
use std::sync::{Arc, PoisonError, RwLock};

use tokio::sync::Semaphore;
use tokio_postgres::Client;

use crate::log;
use crate::platform_db::{DbError, column, rfc3339};
use crate::storage::Location;
use crate::storage::directory::HeldPath;

use super::connection::Connection;
use super::connection::sealed;
use super::read_back::unknown;
use super::resource::{
    Database, Grants, NewReach, NewResource, PULLS_AT_ONCE, Reach, Resource, Texts,
};
use super::{
    Inserted, LocationChanged, MAX_RESOURCES, Registered, Removed, Replaced, ResourceKind,
    Resources,
};

impl Resources {
    /// Registers `new`, by `by`. The name must have passed
    /// [`is_resource_name`]. Does not connect to the database.
    ///
    /// A database Resource's connection is sealed in the program before the
    /// `INSERT` that carries it is built (crate::credentials): in one
    /// transaction, its row's id is taken from the sequence first, the
    /// associated data is bound to that id and the name, and the `INSERT`
    /// sends sealed bytes and never a clear credential. One transaction, so
    /// that a registration whose answer is lost is still one write that may
    /// land.
    pub async fn register(&self, new: NewResource, by: &str) -> Result<Registered, DbError> {
        let kind = match &new.reach {
            NewReach::Database(_) => ResourceKind::Postgres,
            NewReach::Storage { .. } => ResourceKind::Storage,
        };
        let kind_name = kind.name();
        let inserted = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await.map_err(DbError::from)?;
                // The cap is decided under the table's own lock, so two
                // registrations at the 999th cannot both pass; ACCESS SHARE
                // readers (the start's load) are not blocked.
                transaction
                    .batch_execute("LOCK TABLE resources IN SHARE ROW EXCLUSIVE MODE")
                    .await
                    .map_err(DbError::from)?;
                let count: i64 = transaction
                    .query_one("SELECT count(*) FROM resources", &[])
                    .await
                    .and_then(|row| row.try_get(0))
                    .map_err(DbError::from)?;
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
                        let id: i64 = transaction
                            .query_one(
                                "SELECT nextval(pg_get_serial_sequence('resources', 'id'))",
                                &[],
                            )
                            .await
                            .and_then(|row| row.try_get(0))
                            .map_err(DbError::from)?;
                        let stored =
                            sealed::seal(connection, vault, id, &new.name).ok_or_else(|| {
                                DbError::unexpected("a Resource's connection cannot be sealed")
                            })?;
                        transaction
                            .query_opt(
                                concat!(
                                    "INSERT INTO resources (id, name, kind, description, owner,
                                                            contact, connection, created_by)
                                     OVERRIDING SYSTEM VALUE
                                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
                                     ON CONFLICT (name) DO NOTHING
                                     RETURNING id, ",
                                    rfc3339!("created_at")
                                ),
                                &[
                                    &id,
                                    &new.name,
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
                                concat!(
                                    "INSERT INTO resources (name, kind, description, owner,
                                                            contact, connection, created_by)
                                     VALUES ($1, $2, $3, $4, $5, $6, $7)
                                     ON CONFLICT (name) DO NOTHING
                                     RETURNING id, ",
                                    rfc3339!("created_at")
                                ),
                                &[
                                    &new.name,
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
                }
                .map_err(DbError::from)?;
                transaction.commit().await.map_err(DbError::from)?;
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
                    unknown("resource-unknown", &new.name, &error);
                }
                return Ok(Registered::NameTaken);
            }
            // The insert may still commit after this answer: nothing is
            // kept of it, and the next request of the API that names it
            // reads it (`find`).
            Err(error) => return Err(error),
        };
        let resource = Arc::new(Resource {
            id: column(&row, 0)?,
            created_at: column(&row, 1)?,
            kind,
            reach: match new.reach {
                NewReach::Database(connection) => {
                    // Copied once, as the Resource is registered.
                    let kept = connection.clone();
                    let pools = connection.into_pools(&new.name, &self.limits);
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
                grants: BTreeMap::new(),
                revision: 0,
            }),
            writes: tokio::sync::Mutex::new(()),
            pulls: Semaphore::new(PULLS_AT_ONCE),
            removal: std::sync::Mutex::new(None),
            location_change: std::sync::Mutex::new(None),
        });
        self.all
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .entry(resource.name.clone())
            .or_insert_with(|| Arc::clone(&resource));
        Ok(Registered::Registered(resource))
    }

    /// Takes new description, owner and contact for `name`, in one
    /// transaction that takes the row's lock first; `None` when the row is
    /// not there. Answers the row's whole texts afterwards.
    pub async fn change_texts(
        &self,
        id: i64,
        resource_name: &str,
        description: Option<&str>,
        owner: Option<&str>,
        contact: Option<&str>,
    ) -> Result<Option<(String, String, String)>, DbError> {
        self.database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await.map_err(DbError::from)?;
                let found = transaction
                    .query_opt(
                        "SELECT description, owner, contact FROM resources
                          WHERE id = $1 AND name = $2 FOR NO KEY UPDATE",
                        &[&id, &resource_name],
                    )
                    .await
                    .map_err(DbError::from)?;
                let Some(row) = found else {
                    transaction.commit().await.map_err(DbError::from)?;
                    return Ok(None);
                };
                let read = |at: usize| row.try_get::<_, String>(at).map_err(DbError::from);
                let description = match description {
                    Some(text) => text.to_owned(),
                    None => read(0)?,
                };
                let owner = match owner {
                    Some(text) => text.to_owned(),
                    None => read(1)?,
                };
                let contact = match contact {
                    Some(text) => text.to_owned(),
                    None => read(2)?,
                };
                transaction
                    .execute(
                        "UPDATE resources
                            SET description = $2, owner = $3, contact = $4
                          WHERE id = $1 AND name = $5",
                        &[&id, &description, &owner, &contact, &resource_name],
                    )
                    .await
                    .map_err(DbError::from)?;
                transaction.commit().await.map_err(DbError::from)?;
                Ok(Some((description, owner, contact)))
            })
            .await
    }

    /// A write of a Resource's row whose answer was lost: its Grants, and
    /// the row whole, are not known until they are read back.
    pub fn write_failed(&self, resource: &Resource) {
        let epoch = self.forgotten.fetch_add(1, Ordering::Relaxed);
        resource.forget(epoch, &self.unknown);
        log::record(
            "grants-unknown",
            serde_json::json!({ "resource": &resource.name }),
        );
    }

    /// What replacing a Resource's logins came to.
    pub async fn replace_connection(
        &self,
        id: i64,
        resource_name: &str,
        expected: Option<&Connection>,
        new: &Connection,
    ) -> Result<Replaced, DbError> {
        let vault = self.vault.as_ref().ok_or_else(|| {
            DbError::unexpected("a Resource's logins cannot be sealed without the key")
        })?;
        self.database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await.map_err(DbError::from)?;
                let found = transaction
                    .query_opt(
                        "SELECT connection FROM resources
                          WHERE id = $1 AND name = $2 FOR NO KEY UPDATE",
                        &[&id, &resource_name],
                    )
                    .await
                    .map_err(DbError::from)?;
                let Some(row) = found else {
                    transaction.commit().await.map_err(DbError::from)?;
                    return Ok(Replaced::NoSuchResource);
                };
                let stored: Vec<u8> = row.try_get(0).map_err(DbError::from)?;
                if let Some(expected) = expected {
                    // The logins as written: another replacement between the
                    // finding and this write is `changed-meanwhile`. The row
                    // is the very Resource held, by its id, so the seal is
                    // bound to that id and name.
                    let current = sealed::open(&stored, vault, id, resource_name);
                    if current.as_ref() != Some(expected) {
                        transaction.commit().await.map_err(DbError::from)?;
                        return Ok(Replaced::ChangedMeanwhile);
                    }
                }
                let sealed = sealed::seal(new, vault, id, resource_name).ok_or_else(|| {
                    DbError::unexpected("a Resource's connection cannot be sealed")
                })?;
                transaction
                    .execute(
                        "UPDATE resources SET connection = $2 WHERE id = $1",
                        &[&id, &sealed],
                    )
                    .await
                    .map_err(DbError::from)?;
                transaction.commit().await.map_err(DbError::from)?;
                Ok(Replaced::Replaced)
            })
            .await
    }

    /// Serves `resource` with `connection` from now on: every operation
    /// sent after this takes the new pools; the old pools close when their
    /// last operation lets go.
    pub(crate) fn install_connection(&self, resource: &Resource, connection: Connection) {
        let pools = connection.clone().into_pools(&resource.name, &self.limits);
        resource.replace_pools(pools, connection);
    }

    /// Changes `name`'s stored place to `new`, in one transaction that
    /// takes the row's lock first, when the row still holds `expected`'s
    /// place; `Same` when it already holds `new`. The caller installs the
    /// opened directory in memory once the row is certainly written.
    pub async fn change_location(
        &self,
        id: i64,
        resource_name: &str,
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
                let transaction = client.transaction().await.map_err(DbError::from)?;
                let found = transaction
                    .query_opt(
                        "SELECT connection FROM resources WHERE id = $1 AND name = $2 FOR NO KEY UPDATE",
                        &[&id, &resource_name],
                    )
                    .await
                    .map_err(DbError::from)?;
                let Some(row) = found else {
                    transaction.commit().await.map_err(DbError::from)?;
                    return Ok(LocationChanged::NoSuchResource);
                };
                let stored: Vec<u8> = row.try_get(0).map_err(DbError::from)?;
                let current = sealed::open_location(&stored).ok_or_else(|| {
                    DbError::unexpected("a Resource's stored location cannot be read")
                })?;
                let current_path = match current {
                    Location::Directory { directory } => std::path::PathBuf::from(directory),
                };
                if current_path == new_path {
                    transaction.commit().await.map_err(DbError::from)?;
                    return Ok(LocationChanged::Same);
                }
                if current_path != expected {
                    transaction.commit().await.map_err(DbError::from)?;
                    return Ok(LocationChanged::ChangedMeanwhile);
                }
                transaction
                    .execute(
                        "UPDATE resources SET connection = $2 WHERE id = $1 AND name = $3",
                        &[&id, &stored_new, &resource_name],
                    )
                    .await
                    .map_err(DbError::from)?;
                transaction.commit().await.map_err(DbError::from)?;
                Ok(LocationChanged::Changed)
            })
            .await
    }

    /// Removes `name`'s row and its Grants, in one transaction that takes
    /// the row's lock first; the caller lets the Resource go from memory
    /// once this says the row is certainly gone (`forget_removed`). Its
    /// pools close once the last request holding it lets go.
    pub async fn remove(&self, id: i64, resource_name: &str) -> Result<Removed, DbError> {
        let removed = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await.map_err(DbError::from)?;
                let found = transaction
                    .query_opt(
                        "SELECT 1 FROM resources WHERE id = $1 AND name = $2 FOR NO KEY UPDATE",
                        &[&id, &resource_name],
                    )
                    .await
                    .map_err(DbError::from)?;
                let Some(_row) = found else {
                    transaction.commit().await.map_err(DbError::from)?;
                    return Ok(None);
                };
                let grants: i64 = transaction
                    .query_one("SELECT count(*) FROM grants WHERE resource_id = $1", &[&id])
                    .await
                    .and_then(|row| row.try_get(0))
                    .map_err(DbError::from)?;
                transaction
                    .execute("DELETE FROM grants WHERE resource_id = $1", &[&id])
                    .await
                    .map_err(DbError::from)?;
                transaction
                    .execute("DELETE FROM resources WHERE id = $1", &[&id])
                    .await
                    .map_err(DbError::from)?;
                transaction.commit().await.map_err(DbError::from)?;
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
    pub async fn unregister(&self, name: &str) -> Result<bool, DbError> {
        let removed = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await.map_err(DbError::from)?;
                transaction
                    .execute(
                        "DELETE FROM grants WHERE resource_id IN
                           (SELECT id FROM resources WHERE name = $1)",
                        &[&name],
                    )
                    .await
                    .map_err(DbError::from)?;
                let removed = transaction
                    .execute("DELETE FROM resources WHERE name = $1", &[&name])
                    .await
                    .map_err(DbError::from)?;
                transaction.commit().await.map_err(DbError::from)?;
                Ok(removed > 0)
            })
            .await?;
        let gone = self
            .all
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(name);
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
    pub fn forget_removed(&self, resource: &Resource) -> Option<HeldPath> {
        // The directory is held before the Resource leaves the map, and
        // until the caller's cleaning ends: at no moment is it neither a
        // Resource's nor held, so a registration of that name and directory
        // meanwhile never takes a marker that is about to be removed.
        let held = resource
            .storage()
            .and_then(|directory| self.root.as_ref()?.hold(directory.path()));
        let removed = {
            let mut all = self.all.write().unwrap_or_else(PoisonError::into_inner);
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
            if let Some(by) = resource.take_removal() {
                log::record(
                    "resource-removed",
                    serde_json::json!({ "resource": &resource.name, "by": by }),
                );
            }
            held
        } else {
            None
        }
    }
}
