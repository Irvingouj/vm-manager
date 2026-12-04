use std::sync::Arc;

use crate::platform_db::{Client, Transaction};
use tokio_postgres::Row;
use tokio_postgres::types::Json;

use crate::load::Loading;
use crate::own_db::{NotToTheEnd, Problem, continues};
use crate::platform_db::{DbError, FromRow, column};
use crate::registry::{ApplicationName, Standing};
use crate::user::User;

use super::Registry;
use super::rows::{number_of, recorded_of};
use super::static_files::Columns;
use super::types::{
    LostWrite, NewVersion, Sent, Serving, StaticSummary, StoredDeclaration, VersionRecord, WentBack,
};
use crate::own_db::Recorded;
use crate::static_site::{Listed, NotFound, Site};
use crate::version_number::{GoBack, VersionNumber};

/// What sending a Version first reads of the Application: its `id`,
/// whether the sender is a Contributor (`is_contributor`), the migrations
/// of its latest Version (`migrations`) and the Version serving
/// (`serving_version`, for the words of a refusal).
struct SendFound {
    id: i64,
    /// [`Standing::GroupsUnknown`] while it names a Group of the platform
    /// memory does not know.
    contributor: Standing,
    previous: Vec<Recorded>,
    serving: Option<u64>,
}

impl FromRow for SendFound {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "id")?,
            contributor: Standing::from_row(row)?,
            previous: recorded_of(column(row, "migrations")?),
            serving: column::<Option<i32>>(row, "serving_version")?
                .map(number_of)
                .transpose()?,
        })
    }
}

/// The Version just inserted, as the record the API answers, and the
/// Application's new `serving_generation`.
struct SentRow {
    generation: i64,
    record: VersionRecord,
}

impl FromRow for SentRow {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            generation: column(row, "serving_generation")?,
            record: VersionRecord::from_row(row)?,
        })
    }
}

/// What switching the serving Version answers: the new `serving_generation`,
/// the migrations of the Version switched to (`migrations`) and of the latest
/// (`latest_migrations`), and the switched-to Version's `bundle` and
/// `declared_access`.
struct Switched {
    generation: i64,
    to_list: Vec<Recorded>,
    latest: Vec<Recorded>,
    bundle: Arc<str>,
    declared: Arc<super::types::Declared>,
    not_found: Option<NotFound>,
}

impl FromRow for Switched {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            generation: column(row, "serving_generation")?,
            to_list: recorded_of(column(row, "migrations")?),
            latest: recorded_of(column(row, "latest_migrations")?),
            bundle: Arc::from(column::<&str>(row, "bundle")?),
            declared: Arc::new(
                column::<Json<StoredDeclaration>>(row, "declared_access")?
                    .0
                    .levels(),
            ),
            not_found: column(row, "not_found")?,
        })
    }
}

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
        name: &ApplicationName,
        version: NewVersion,
        sender: &User,
    ) -> Result<Sent, DbError> {
        let registry = Arc::clone(self);
        // Copied: the task owns what it works on; once per Version sent.
        let name = name.clone();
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
        name: &ApplicationName,
        version: NewVersion,
        sender: &User,
    ) -> Result<Sent, DbError> {
        let platform = self.membership().groups_of(sender.id.as_str());
        let found = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_opt(
                        concat!(
                            "SELECT a.id, ",
                            is_contributor!("a.id", "$2", "$3", "$4"),
                            " AS is_contributor, (SELECT v.migrations FROM versions v
                                WHERE v.application_id = a.id
                                ORDER BY v.number DESC LIMIT 1) AS migrations,
                               a.serving_version
                             FROM applications a WHERE a.name = $1"
                        ),
                        &[
                            &name.as_str(),
                            &sender.id.as_str(),
                            &sender.groups,
                            &platform,
                        ],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        let Some(found) = found else {
            return Ok(Sent::NoSuchApplication);
        };
        let SendFound {
            id,
            contributor,
            previous,
            serving,
        } = SendFound::from_row(&found)?;
        match contributor {
            Standing::Contributor => {}
            Standing::NotAContributor => return Ok(Sent::NotAContributor),
            Standing::GroupsUnknown => return Ok(Sent::GroupsUnknown),
        }
        if !continues(&previous, &version.migrations) {
            return Ok(Sent::Diverged);
        }
        // The files it lists: the rules of the list, and that each is held
        // for this name; before the bundle is loaded and before anything
        // touches the own database (blackbox/CONTRACT.md, "Static files").
        if let Some(refused) = self
            .static_refusal(name, version.static_files.as_ref())
            .await?
        {
            return Ok(refused);
        }
        // A Version is made only of a bundle that loads, loaded before
        // anything touches the own database (blackbox/CONTRACT.md, "A
        // Version is made only of a bundle that loads").
        let Some(loader) = self.loader.get() else {
            return Ok(Sent::LoadUnavailable);
        };
        match loader.load(name, sender, &version.bundle).await {
            Loading::Loaded => {}
            Loading::Refused(refusal) => return Ok(Sent::NotLoaded(refusal)),
            Loading::Unavailable => return Ok(Sent::LoadUnavailable),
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
                    rule: rule.word(),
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
        self.record(name, id, version, sender.id.as_str()).await
    }

    /// Records `version` as the next of the Application `id`, unless a
    /// Version recorded meanwhile has migrations it does not continue.
    async fn record(
        &self,
        name: &ApplicationName,
        id: i64,
        version: NewVersion,
        sender: &str,
    ) -> Result<Sent, DbError> {
        let digest = crate::hex::sha256(version.bundle.as_bytes());
        let declared = Arc::new(version.declared_access.levels());
        let declared_access = Json(&version.declared_access);
        let list = version.migrations;
        let migrations = Json(
            list.iter()
                .map(|m| RecordedRef {
                    name: &m.name,
                    sha256: &m.sha256,
                })
                .collect::<Vec<_>>(),
        );
        // The one copy of the bundle: into the shared form every request
        // running this Version will use.
        let bundle: Arc<str> = Arc::from(version.bundle);
        let git_commit = version.git_commit;
        let structures = Json(&version.structures);
        let not_found = version.static_files.as_ref().map(|files| files.not_found);
        let columns = version.static_files.as_ref().map(Columns::of);
        let summary = version.static_files.as_ref().map(summary_of);
        // The files the Version serves, kept for memory once it is recorded.
        let site = version
            .static_files
            .as_ref()
            .map(|files| Arc::new(Site::new(files.not_found, files.files.iter().cloned())));
        let sent = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let found = transaction
                    .query_one(
                        "SELECT (SELECT v.migrations FROM versions v WHERE v.application_id = a.id
                                 ORDER BY v.number DESC LIMIT 1) AS migrations
                         FROM applications a WHERE a.id = $1
                         FOR UPDATE",
                        &[&id],
                    )
                    .await?;
                let previous = recorded_of(column(&found, "migrations")?);
                if !continues(&previous, &list) {
                    return Ok(Recording::Diverged);
                }
                let row = transaction
                    .query_one(
                        "WITH sent AS (
                                INSERT INTO versions (application_id, number, bundle, bundle_sha256,
                                                      declared_access, git_commit, created_by,
                                                      migrations, structures, not_found)
                                VALUES ($1,
                                        (SELECT coalesce(max(number), 0) + 1 FROM versions
                                         WHERE application_id = $1),
                                        $2, $3, $4, $5, $6, $7, $8, $9)
                                RETURNING number, declared_access, git_commit, bundle_sha256,
                                          created_by, created_at, migrations, structures,
                                          not_found
                            ), serving AS (
                                UPDATE applications SET serving_version = (SELECT number FROM sent),
                                    serving_generation = serving_generation + 1
                                WHERE id = $1
                                RETURNING serving_generation
                            )
                            SELECT (SELECT a.name FROM applications a WHERE a.id = $1)
                                     AS application,
                                   number, declared_access, git_commit, bundle_sha256, migrations,
                                   created_by, created_at, structures, not_found,
                                   0::bigint AS static_files, 0::bigint AS static_bytes,
                             (SELECT serving_generation FROM serving) AS serving_generation FROM sent",
                        &[
                            &id,
                            &&*bundle,
                            &digest,
                            &declared_access,
                            &git_commit,
                            &sender,
                            &migrations,
                            &structures,
                            &not_found,
                        ],
                    )
                    .await?;
                let SentRow {
                    generation,
                    mut record,
                } = SentRow::from_row(&row)?;
                if let Some(columns) = &columns {
                    // Each file it lists is held for this name, and kept so
                    // while this transaction lasts (a key share, which the
                    // removal of an unlisted file skips).
                    let held = held_digests(&transaction, name, &columns.digests).await?;
                    let number = i32::try_from(record.number).unwrap_or(i32::MAX);
                    if let Some(position) = columns.digests.iter().position(|d| !held.contains(d))
                        && let (Some(path), Some(digest)) =
                            (columns.paths.get(position), columns.digests.get(position))
                    {
                        return Ok(Recording::Missing {
                            path: path.clone(),
                            digest: digest.clone(),
                        });
                    }
                    transaction
                        .execute(
                            "INSERT INTO version_static_files
                                 (application_id, number, application_name, path, sha256, size)
                             SELECT $1, $2, $3, t.path, t.sha256, t.size
                               FROM unnest($4::text[], $5::text[], $6::bigint[])
                                    AS t(path, sha256, size)",
                            &[
                                &id,
                                &number,
                                &name.as_str(),
                                &columns.paths,
                                &columns.digests,
                                &columns.sizes,
                            ],
                        )
                        .await?;
                    record.static_files = summary;
                }
                transaction.commit().await?;
                Ok(Recording::Recorded {
                    generation,
                    record: Box::new(record),
                })
            })
            .await;
        match sent {
            Ok(Recording::Recorded { generation, record }) => {
                let serving = Serving {
                    application: name.clone(),
                    version: record.number,
                    bundle,
                    declared,
                    site,
                };
                self.install_serving(name, serving, generation);
                Ok(Sent::Sent(*record))
            }
            Ok(Recording::Diverged) => Ok(Sent::Diverged),
            Ok(Recording::Missing { path, digest }) => Ok(Sent::StaticFileMissing {
                digest: crate::static_site::Digest::new(&digest)
                    .map_err(|_| DbError::unexpected("a digest"))?,
                path,
            }),
            Err(error) => {
                // The commit may land after this answer (its first
                // statement took the row's lock): forgotten at once.
                self.after_lost(name, LostWrite::OfExisting);
                Err(error)
            }
        }
    }

    /// Makes Version `to` of `name` the serving one in place of `from`, if
    /// `from` still serves and `to` is a Version of it (`None` is none). In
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
    pub async fn go_back(&self, name: &ApplicationName, back: GoBack) -> Result<WentBack, DbError> {
        let GoBack { from, to } = back;
        // No Version before `from`: nothing to go back to.
        let Some(to) = to else {
            return self.not_gone_back(name, from).await;
        };
        // A number no Version can have (Version numbers are `integer`): no
        // row matches, and the answer is what serves.
        let from_stored = i32::try_from(from.get()).unwrap_or(0);
        let to_stored = i32::try_from(to.get()).unwrap_or(0);
        let switched = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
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
                        SELECT s.id, s.serving_generation, v.bundle, v.declared_access, v.migrations,
                               v.not_found,
                               (SELECT l.migrations FROM versions l WHERE l.application_id = s.id
                                ORDER BY l.number DESC LIMIT 1) AS latest_migrations
                        FROM switched s
                        JOIN versions v ON v.application_id = s.id AND v.number = $3",
                        &[&name.as_str(), &from_stored, &to_stored],
                    )
                    .await?;
                // What the switch answered is read before the commit: a
                // failure to read it is then a switch not made.
                let Some(row) = row else {
                    transaction.commit().await?;
                    return Ok(None);
                };
                let Switched {
                    generation,
                    to_list,
                    latest,
                    bundle,
                    declared,
                    not_found,
                } = Switched::from_row(&row)?;
                let id: i64 = column(&row, "id")?;
                let files = match not_found {
                    Some(_) => super::static_files::version_files(&transaction, id, to_stored).await?,
                    None => Vec::new(),
                };
                let migrations_not_undone: Vec<String> = latest
                    .into_iter()
                    .filter(|m| !to_list.iter().any(|t| t.name == m.name))
                    .map(|m| m.name)
                    .collect();
                let serving = Serving {
                    application: name.clone(),
                    version: to.get(),
                    bundle,
                    declared,
                    site: not_found.map(|not_found| Arc::new(Site::new(not_found, files))),
                };
                transaction.commit().await?;
                Ok(Some((serving, generation, migrations_not_undone)))
            })
            .await;
        let switched = match switched {
            Ok(switched) => switched,
            Err(error) => {
                // The commit may land after this answer: forgotten at once
                // (the API found the Application before).
                self.after_lost(name, LostWrite::OfExisting);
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
    async fn not_gone_back(
        &self,
        name: &ApplicationName,
        from: VersionNumber,
    ) -> Result<WentBack, DbError> {
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_opt(
                        "SELECT serving_version FROM applications WHERE name = $1",
                        &[&name.as_str()],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        let serving = match row {
            Some(row) => column::<Option<i32>>(&row, "serving_version")?
                .map(number_of)
                .transpose()?,
            None => None,
        };
        Ok(if serving == Some(from.get()) {
            WentBack::NoPreviousVersion
        } else {
            WentBack::ServingChanged(serving)
        })
    }

    /// The newest `limit` Versions of `name`, oldest first; `None` when
    /// there is no such Application.
    pub async fn versions(
        &self,
        name: &ApplicationName,
        limit: u16,
    ) -> Result<Option<Vec<VersionRecord>>, DbError> {
        let limit = i64::from(limit);
        let rows = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query(
                        "SELECT a.name AS application, v.number, v.declared_access, v.git_commit,
                                    v.bundle_sha256, v.created_by, v.created_at, v.migrations, v.structures,
                                    v.not_found,
                                    (SELECT count(*) FROM version_static_files f
                                      WHERE f.application_id = v.application_id
                                        AND f.number = v.number) AS static_files,
                                    (SELECT coalesce(sum(f.size), 0)::bigint
                                       FROM version_static_files f
                                      WHERE f.application_id = v.application_id
                                        AND f.number = v.number) AS static_bytes
                              FROM applications a
                              LEFT JOIN LATERAL (
                                  SELECT * FROM versions n WHERE n.application_id = a.id
                                  ORDER BY n.number DESC LIMIT $2) v ON true
                              WHERE a.name = $1
                              ORDER BY v.number",
                        &[&name.as_str(), &limit],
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
            if column::<Option<i32>>(row, "number")?.is_some() {
                versions.push(VersionRecord::from_row(row)?);
            }
        }
        Ok(Some(versions))
    }

    /// The Version `number` of `name`, if there is one.
    pub async fn version(
        &self,
        name: &ApplicationName,
        number: VersionNumber,
    ) -> Result<Option<VersionRecord>, DbError> {
        let Ok(number) = i32::try_from(number.get()) else {
            return Ok(None);
        };
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_opt(
                        "SELECT a.name AS application, v.number, v.declared_access, v.git_commit,
                                    v.bundle_sha256, v.created_by, v.created_at, v.migrations, v.structures,
                                    v.not_found,
                                    (SELECT count(*) FROM version_static_files f
                                      WHERE f.application_id = v.application_id
                                        AND f.number = v.number) AS static_files,
                                    (SELECT coalesce(sum(f.size), 0)::bigint
                                       FROM version_static_files f
                                      WHERE f.application_id = v.application_id
                                        AND f.number = v.number) AS static_bytes
                              FROM applications a
                              JOIN versions v ON v.application_id = a.id
                              WHERE a.name = $1 AND v.number = $2",
                        &[&name.as_str(), &number],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        row.as_ref().map(VersionRecord::from_row).transpose()
    }
}

/// One migration as a Version's `migrations` column holds it, written.
#[derive(Debug, serde::Serialize)]
struct RecordedRef<'a> {
    name: &'a str,
    sha256: &'a str,
}

/// What recording a Version came to.
enum Recording {
    Recorded {
        generation: i64,
        record: Box<VersionRecord>,
    },
    /// A Version recorded meanwhile has migrations this one does not continue.
    Diverged,
    /// A file the Version lists is no longer held for the name.
    Missing { path: String, digest: String },
}

/// What a Version's record says of the files it lists.
fn summary_of(files: &super::types::NewStatic) -> StaticSummary {
    StaticSummary {
        not_found: files.not_found,
        files: u64::try_from(files.files.len()).unwrap_or(u64::MAX),
        bytes: files.files.iter().fold(0_u64, |sum, listed: &Listed| {
            sum.saturating_add(listed.file.size)
        }),
    }
}

impl Registry {
    /// The refusal of the files `files` lists, when there is one: a rule of
    /// the list is broken (`static-refused`), or a file is not held for
    /// `name` (`static-file-missing`, the first in the list's order). Both
    /// make nothing.
    async fn static_refusal(
        &self,
        name: &ApplicationName,
        files: Option<&super::types::NewStatic>,
    ) -> Result<Option<Sent>, DbError> {
        let Some(files) = files else {
            return Ok(None);
        };
        let digests: Vec<_> = files.files.iter().map(|l| l.file.digest.clone()).collect();
        // A list over the bound is refused before it is looked up.
        let held = if files.files.len() > crate::static_site::MAX_FILES {
            std::collections::HashMap::new()
        } else {
            self.static_held(name, &digests).await?
        };
        if let Some(refused) = crate::static_site::refusal(&files.files, &held) {
            return Ok(Some(Sent::StaticRefused(refused)));
        }
        Ok(files
            .files
            .iter()
            .find(|listed| !held.contains_key(&listed.file.digest))
            .map(|listed| Sent::StaticFileMissing {
                digest: listed.file.digest.clone(),
                path: listed.path.clone(),
            }))
    }
}

/// Of `digests`, those held for `name`, each locked with a key share so that
/// the removal of an unlisted file skips it while the transaction lasts.
async fn held_digests(
    transaction: &Transaction<'_>,
    name: &ApplicationName,
    digests: &[String],
) -> Result<std::collections::HashSet<String>, DbError> {
    let locked = transaction
        .query(
            "SELECT sha256 FROM static_files
              WHERE application_name = $1 AND sha256 = ANY ($2)
                FOR KEY SHARE",
            &[&name.as_str(), &digests],
        )
        .await?;
    locked
        .iter()
        .map(|row| column::<String>(row, "sha256"))
        .collect()
}
