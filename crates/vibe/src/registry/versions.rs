use std::sync::Arc;

use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio_postgres::Client;

use crate::own_db::{NotToTheEnd, Problem, continues};
use crate::platform_db::{DbError, column, rfc3339};
use crate::user::User;

use super::Registry;
use super::rows::{number_of, recorded_of, version_of};
use super::types::{NewVersion, Sent, Serving, VersionRecord, WentBack, declared_of};

impl Registry {
    /// Sends a Version of `name` as `sender`, who must be a Contributor. Its
    /// migrations must continue the previous Version's; the own database is
    /// made ready and the pending ones applied; then it gets the next number
    /// and becomes the serving Version, in the database and then in memory,
    /// before this returns.
    ///
    /// All of it runs as a task of its own ([`OwnDatabases::to_the_end`]):
    /// a sender that goes away before the answer leaves the migrations
    /// committed and the Version recorded, or neither.
    pub async fn send_version(
        self: &Arc<Self>,
        name: &str,
        version: NewVersion,
        sender: &User,
    ) -> Result<Sent, DbError> {
        let registry = Arc::clone(self);
        // Copied: the task owns what it works on; once per Version sent.
        let name = name.to_owned();
        let sender = sender.clone();
        self.own
            .to_the_end(async move { registry.send_version_here(&name, version, &sender).await })
            .await
            .unwrap_or_else(|why| match why {
                NotToTheEnd::Busy => Ok(Sent::Busy),
                NotToTheEnd::Failed(why) => Err(DbError::unexpected(why)),
            })
    }

    /// [`Registry::send_version`]'s work, in its task.
    async fn send_version_here(
        &self,
        name: &str,
        version: NewVersion,
        sender: &User,
    ) -> Result<Sent, DbError> {
        let found = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_opt(
                        concat!(
                            "SELECT a.id, ",
                            is_contributor!("a.id", "$2", "$3"),
                            ", (SELECT v.migrations FROM versions v WHERE v.application_id = a.id
                                ORDER BY v.number DESC LIMIT 1),
                               a.serving_version
                             FROM applications a WHERE a.name = $1"
                        ),
                        &[&name, &sender.id, &sender.groups],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        let Some(found) = found else {
            return Ok(Sent::NoSuchApplication);
        };
        let id: i64 = column(&found, 0)?;
        if !column::<bool>(&found, 1)? {
            return Ok(Sent::NotAContributor);
        }
        let previous = recorded_of(column::<Option<Value>>(&found, 2)?.as_ref());
        // For the words of a refusal: the Version serving when it was sent.
        let serving = column::<Option<i32>>(&found, 3)?
            .map(number_of)
            .transpose()?;
        if !continues(&previous, &version.migrations) {
            return Ok(Sent::Diverged);
        }
        match self
            .own
            .prepare(id, name, &sender.id, &version.migrations)
            .await
        {
            // What the migrations changed is shipped to the Change history:
            // asked for now, not waited for (blackbox/CONTRACT.md,
            // "Shipping: When").
            Ok(()) => self.own.ship(name),
            Err(Problem::Diverged) => return Ok(Sent::Diverged),
            Err(Problem::Failed {
                migration,
                code,
                message,
            }) => {
                return Ok(Sent::MigrationFailed {
                    migration,
                    code,
                    message,
                    serving,
                });
            }
            Err(Problem::Refused {
                migration,
                rule,
                message,
            }) => {
                return Ok(Sent::MigrationRefused {
                    migration,
                    rule,
                    message,
                    serving,
                });
            }
            Err(Problem::Unavailable { step, cause }) => {
                return Ok(Sent::OwnDatabaseUnavailable { step, cause });
            }
            Err(Problem::NotServed) => return Ok(Sent::OwnDatabaseNotServed),
            Err(Problem::NoSecretKey) => return Ok(Sent::NoSecretKey),
        }
        self.record(name, id, version, &sender.id).await
    }

    /// Records `version` as the next of the Application `id`, unless a
    /// Version recorded meanwhile has migrations it does not continue.
    async fn record(
        &self,
        name: &str,
        id: i64,
        version: NewVersion,
        sender: &str,
    ) -> Result<Sent, DbError> {
        let digest = crate::hex::encode(&Sha256::digest(version.bundle.as_bytes()));
        let declared = Arc::new(version.declared_access.levels());
        let declared_access = serde_json::to_value(&version.declared_access)
            .map_err(|_| DbError::unexpected("the Declared access cannot be written as JSON"))?;
        let migrations = Value::Array(
            version
                .migrations
                .iter()
                .map(|m| serde_json::json!({ "name": m.name, "sha256": m.sha256 }))
                .collect(),
        );
        // The one copy of the bundle: into the shared form every request
        // running this Version will use.
        let bundle: Arc<str> = Arc::from(version.bundle);
        let git_commit = version.git_commit;
        let structures = serde_json::to_value(&version.structures)
            .map_err(|_| DbError::unexpected("the structures cannot be written as JSON"))?;
        let list = version.migrations;
        let sent = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await.map_err(DbError::from)?;
                let found = transaction
                    .query_one(
                        "SELECT (SELECT v.migrations FROM versions v WHERE v.application_id = a.id
                                 ORDER BY v.number DESC LIMIT 1)
                         FROM applications a WHERE a.id = $1
                         FOR UPDATE",
                        &[&id],
                    )
                    .await
                    .map_err(DbError::from)?;
                let previous = recorded_of(column::<Option<Value>>(&found, 0)?.as_ref());
                if !continues(&previous, &list) {
                    return Ok(None);
                }
                let row = transaction
                    .query_one(
                        concat!(
                            "WITH sent AS (
                                INSERT INTO versions (application_id, number, bundle, bundle_sha256,
                                                      declared_access, git_commit, created_by,
                                                      migrations, structures)
                                VALUES ($1,
                                        (SELECT coalesce(max(number), 0) + 1 FROM versions
                                         WHERE application_id = $1),
                                        $2, $3, $4, $5, $6, $7, $8)
                                RETURNING number, declared_access, git_commit, bundle_sha256,
                                          created_by, created_at, migrations, structures
                            ), serving AS (
                                UPDATE applications SET serving_version = (SELECT number FROM sent),
                                    serving_generation = serving_generation + 1
                                WHERE id = $1
                                RETURNING serving_generation
                            )
                            SELECT number, declared_access, git_commit, bundle_sha256, migrations,
                                   created_by, ",
                            rfc3339!("created_at"),
                            ", structures, (SELECT serving_generation FROM serving) FROM sent"
                        ),
                        &[
                            &id,
                            &&*bundle,
                            &digest,
                            &declared_access,
                            &git_commit,
                            &sender,
                            &migrations,
                            &structures,
                        ],
                    )
                    .await
                    .map_err(DbError::from)?;
                let generation: i64 = column(&row, 8)?;
                transaction.commit().await.map_err(DbError::from)?;
                Ok(Some((
                    generation,
                    VersionRecord {
                        application: name.to_owned(),
                        number: number_of(column(&row, 0)?)?,
                        declared_access: column(&row, 1)?,
                        git_commit: column(&row, 2)?,
                        bundle_sha256: column(&row, 3)?,
                        migrations: column(&row, 4)?,
                        created_by: column(&row, 5)?,
                        created_at: column(&row, 6)?,
                        structures: column(&row, 7)?,
                    },
                )))
            })
            .await;
        match sent {
            Ok(Some((generation, record))) => {
                let serving = Serving {
                    application: Arc::from(name),
                    version: record.number,
                    bundle,
                    declared,
                };
                self.install_serving(name, serving, generation);
                Ok(Sent::Sent(record))
            }
            Ok(None) => Ok(Sent::Diverged),
            Err(error) => {
                // The commit may land after this answer (its first
                // statement took the row's lock): forgotten at once.
                self.after_lost(name, true);
                Err(error)
            }
        }
    }

    /// Makes Version `to` of `name` the serving one in place of `from`, if
    /// `from` still serves and `to` is a Version of it (`to` 0 is none). In
    /// the database and then in memory, before this returns: once it has
    /// returned every new request finds `to`.
    ///
    /// The switch is one statement: it changes the row only where
    /// `serving_version` is still `from`. Two at once with the same `from`
    /// take the row's lock in turn, and the second, re-reading the row,
    /// finds `from` no longer serving and changes nothing. It runs in a
    /// transaction of its own so that its COMMIT is sent only once it holds
    /// the row's lock: a switch still waiting for the lock when its answer
    /// is lost never lands, and one that lands after held the lock first.
    pub async fn go_back(&self, name: &str, from: u64, to: u64) -> Result<WentBack, DbError> {
        // A number no Version can have (Version numbers are `integer`): no
        // row matches, and the answer is what serves.
        let from_stored = i32::try_from(from).unwrap_or(0);
        let to_stored = i32::try_from(to).unwrap_or(0);
        let switched = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await.map_err(DbError::from)?;
                let row = transaction
                    .query_opt(
                        "WITH switched AS (
                            UPDATE applications a
                            SET serving_version = $3,
                                serving_generation = a.serving_generation + 1
                            WHERE a.name = $1 AND a.serving_version = $2
                              AND EXISTS (SELECT 1 FROM versions v
                                          WHERE v.application_id = a.id AND v.number = $3)
                            RETURNING a.id, a.serving_generation
                        )
                        SELECT s.serving_generation, v.bundle, v.declared_access, v.migrations,
                               (SELECT l.migrations FROM versions l WHERE l.application_id = s.id
                                ORDER BY l.number DESC LIMIT 1)
                        FROM switched s
                        JOIN versions v ON v.application_id = s.id AND v.number = $3",
                        &[&name, &from_stored, &to_stored],
                    )
                    .await
                    .map_err(DbError::from)?;
                // What the switch answered is read before the commit: a
                // failure to read it is then a switch not made.
                let Some(row) = row else {
                    transaction.commit().await.map_err(DbError::from)?;
                    return Ok(None);
                };
                let to_list = recorded_of(column::<Option<Value>>(&row, 3)?.as_ref());
                let latest = recorded_of(column::<Option<Value>>(&row, 4)?.as_ref());
                let migrations_not_undone: Vec<String> = latest
                    .into_iter()
                    .filter(|m| !to_list.iter().any(|t| t.name == m.name))
                    .map(|m| m.name)
                    .collect();
                let serving = Serving {
                    application: Arc::from(name),
                    version: to,
                    bundle: Arc::from(column::<&str>(&row, 1)?),
                    declared: Arc::new(declared_of(&column::<Value>(&row, 2)?)),
                };
                let generation: i64 = column(&row, 0)?;
                transaction.commit().await.map_err(DbError::from)?;
                Ok(Some((serving, generation, migrations_not_undone)))
            })
            .await;
        let switched = match switched {
            Ok(switched) => switched,
            Err(error) => {
                // The commit may land after this answer: forgotten at once
                // (the API found the Application before).
                self.after_lost(name, true);
                return Err(error);
            }
        };
        let Some((serving, generation, migrations_not_undone)) = switched else {
            return self.not_gone_back(name, from).await;
        };
        self.install_serving(name, serving, generation);
        Ok(WentBack::WentBack {
            migrations_not_undone,
        })
    }

    /// Why a go-back from `from` changed nothing: `from` serves (so there
    /// was no Version to go back to), or another does.
    async fn not_gone_back(&self, name: &str, from: u64) -> Result<WentBack, DbError> {
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_opt(
                        "SELECT serving_version FROM applications WHERE name = $1",
                        &[&name],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        let serving = match row {
            Some(row) => column::<Option<i32>>(&row, 0)?.map(number_of).transpose()?,
            None => None,
        };
        Ok(if serving == Some(from) {
            WentBack::NoPreviousVersion
        } else {
            WentBack::ServingChanged(serving)
        })
    }

    /// The newest `limit` Versions of `name`, oldest first; `None` when
    /// there is no such Application.
    pub async fn versions(
        &self,
        name: &str,
        limit: u16,
    ) -> Result<Option<Vec<VersionRecord>>, DbError> {
        let limit = i64::from(limit);
        let rows = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query(
                        concat!(
                            "SELECT a.name, v.number, v.declared_access, v.git_commit,
                                    v.bundle_sha256, v.created_by, ",
                            rfc3339!("v.created_at"),
                            ", v.migrations, v.structures FROM applications a
                              LEFT JOIN LATERAL (
                                  SELECT * FROM versions n WHERE n.application_id = a.id
                                  ORDER BY n.number DESC LIMIT $2) v ON true
                              WHERE a.name = $1
                              ORDER BY v.number"
                        ),
                        &[&name, &limit],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        if rows.is_empty() {
            return Ok(None);
        }
        let mut versions = Vec::with_capacity(rows.len());
        for row in &rows {
            if column::<Option<i32>>(row, 1)?.is_some() {
                versions.push(version_of(row)?);
            }
        }
        Ok(Some(versions))
    }

    /// The Version `number` of `name`, if there is one.
    pub async fn version(&self, name: &str, number: u64) -> Result<Option<VersionRecord>, DbError> {
        let Ok(number) = i32::try_from(number) else {
            return Ok(None);
        };
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_opt(
                        concat!(
                            "SELECT a.name, v.number, v.declared_access, v.git_commit,
                                    v.bundle_sha256, v.created_by, ",
                            rfc3339!("v.created_at"),
                            ", v.migrations, v.structures FROM applications a
                              JOIN versions v ON v.application_id = a.id
                              WHERE a.name = $1 AND v.number = $2"
                        ),
                        &[&name, &number],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        row.as_ref().map(version_of).transpose()
    }
}
