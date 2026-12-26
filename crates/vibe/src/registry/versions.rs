use std::sync::Arc;

use crate::platform_db::{Client, Transaction};
use tokio_postgres::Row;
use tokio_postgres::types::Json;

use crate::load::Loading;
use crate::own_db::{NotToTheEnd, Problem, continues};
use crate::platform_db::{DbError, FromRow, PendingWrite, column};
use crate::registry::{ApplicationName, Standing};
use crate::user::User;

use super::Registry;
use super::contributor::{Decision, Denied};
use super::rows::{number_of, recorded_of};
use super::static_files::Columns;
use super::types::{
    NewVersion, Sent, Serving, StaticSummary, StoredDeclaration, VersionRecord, VersionSource,
    WentBack,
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
    declared: super::types::Declared,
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
            declared: column::<Json<StoredDeclaration>>(row, "declared_access")?
                .0
                .levels(),
            not_found: column(row, "not_found")?,
        })
    }
}

/// What verifying a Version submission's source came to.
enum SourceOutcome {
    Verified,
    Missing,
    Unavailable,
    Denied(Denied),
}

impl Registry {
    /// Whether a hosted receipt names a recorded built-in Git push of this
    /// Application, commit and signed-in User.
    async fn receipt_matches(
        &self,
        db: &impl crate::platform_db::Prepared,
        id: i64,
        tip: &str,
        actor: &str,
        receipt: &str,
    ) -> Result<bool, DbError> {
        Ok(db
            .query_opt(
                "SELECT seq FROM hosted_git_pushes WHERE application_id = $1 AND git_commit = $2
                 AND pushed_by = $3 AND receipt = $4",
                &[&id, &tip, &actor, &receipt],
            )
            .await?
            .is_some())
    }

    /// Verify a submission's source before loading a bundle, before
    /// migrations or under the recording lock. A local Version has no
    /// installation submission and no hosted source to verify.
    async fn check_source(
        &self,
        name: &ApplicationName,
        id: i64,
        sender: &User,
        version: &NewVersion,
    ) -> Result<Option<Sent>, DbError> {
        let VersionSource::Hosted {
            application_id,
            receipt,
        } = &version.source
        else {
            return Ok(None);
        };
        match self
            .verify_hosted_source(
                name,
                id,
                sender,
                *application_id,
                &version.git_commit,
                receipt,
            )
            .await?
        {
            SourceOutcome::Verified => Ok(None),
            SourceOutcome::Missing => Ok(Some(Sent::SourceMissing)),
            SourceOutcome::Unavailable => Ok(Some(Sent::SourceUnavailable)),
            SourceOutcome::Denied(why) => Ok(Some(Sent::Denied(why))),
        }
    }

    /// Check the hosted receipt and then that the selected commit is
    /// retrievable from the Application's built-in Git source, under the
    /// Application row lock and the bounded Git worker's repository lock.
    async fn verify_hosted_source(
        &self,
        name: &ApplicationName,
        expected: i64,
        sender: &User,
        application_id: i64,
        commit: &str,
        receipt: &str,
    ) -> Result<SourceOutcome, DbError> {
        self.database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let contributor = match self
                    .contributor(transaction, name, sender, expected)
                    .await?
                {
                    Decision::Allowed(contributor) => contributor,
                    Decision::Refused(why) => return Ok(SourceOutcome::Denied(why)),
                };
                if application_id != contributor.id()
                    || !self
                        .receipt_matches(
                            contributor.transaction(),
                            contributor.id(),
                            commit,
                            contributor.actor(),
                            receipt,
                        )
                        .await?
                {
                    contributor.into_transaction().rollback().await?;
                    return Ok(SourceOutcome::Missing);
                }
                if super::commands::verify_repository(self, &contributor, commit)
                    .await?
                    .is_err()
                {
                    contributor.into_transaction().rollback().await?;
                    return Ok(SourceOutcome::Unavailable);
                }
                let standing = self.recheck_standing(&contributor, sender).await?;
                contributor.into_transaction().rollback().await?;
                match standing {
                    Decision::Allowed(()) => Ok(SourceOutcome::Verified),
                    Decision::Refused(why) => Ok(SourceOutcome::Denied(why)),
                }
            })
            .await
    }

    /// Sends a Version of `name` as `sender`, who must be a Contributor. Its
    /// migrations must continue the previous Version's; the own database is
    /// made ready and the pending ones applied; then it gets the next number
    /// and becomes the serving Version, in the database and then in memory,
    /// before this returns.
    ///
    /// [`crate::own_db::OwnDatabases::to_the_end`] keeps the work running
    /// when the sender disconnects. The two databases commit separately.
    /// A committed migration stays applied even if the final Contributor
    /// or migration check prevents recording this Version.
    pub(super) async fn send_version(
        self: &Arc<Self>,
        name: &ApplicationName,
        expected: i64,
        version: NewVersion,
        sender: &User,
    ) -> Result<Sent, DbError> {
        let registry = Arc::clone(self);
        // Copied: the task owns what it works on; once per Version sent.
        let name = name.clone();
        let sender = sender.clone();
        self.own
            .to_the_end(async move {
                registry
                    .send_version_here(&name, expected, version, &sender)
                    .await
            })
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
        expected: i64,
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
                             FROM applications a WHERE a.expires_at IS NULL AND a.name = $1 AND a.id = $5"
                        ),
                        &[
                            &name.as_str(),
                            &sender.id.as_str(),
                            &sender.groups,
                            &platform,
                            &expected,
                        ],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        let Some(found) = found else {
            return Ok(Sent::Denied(Denied::Missing));
        };
        let SendFound {
            id,
            contributor,
            previous,
            serving,
        } = SendFound::from_row(&found)?;
        if let Some(why) = contributor.edit_refusal() {
            return Ok(Sent::Denied(why));
        }
        // Reject an unverified receipt or unavailable source before
        // executing any submitted code.
        if let Some(refused) = self.check_source(name, id, sender, &version).await? {
            return Ok(refused);
        }
        if !continues(&previous, &version.migrations) {
            return Ok(Sent::Diverged);
        }
        // The files it lists: the rules of the list, and that each is held
        // for this name; before the bundle is loaded and before anything
        // touches the own database (blackbox/CONTRACT.md, "Static files").
        if let Some(refused) = self
            .static_refusal(name, id, version.static_files.as_ref())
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
        match loader.load(name, id, sender, &version.bundle).await {
            Loading::Loaded => {}
            Loading::Refused(refusal) => return Ok(Sent::NotLoaded(refusal)),
            Loading::Unavailable => return Ok(Sent::LoadUnavailable),
        }
        // A new binding may have committed during static checks or load.
        // Recording checks again under the Application lock, before
        // anything touches the own database.
        if let Some(refused) = self.check_source(name, id, sender, &version).await? {
            return Ok(refused);
        }
        match self
            .own
            .prepare(id, name, &sender.id, &version.migrations)
            .await
        {
            // What the migrations changed is shipped to the Change history:
            // asked for now, not waited for (blackbox/CONTRACT.md,
            // "Shipping: When").
            Ok(()) => self.own.ship_version(name, id),
            Err(Problem::Diverged) => return Ok(Sent::Diverged),
            Err(Problem::MigrationTimedOut) => return Ok(Sent::MigrationTimedOut { serving }),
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
        self.record(name, id, version, sender).await
    }

    /// Record the Version only while the sender still contributes and
    /// the migrations continue the latest Version under the row lock.
    async fn record(
        &self,
        name: &ApplicationName,
        prepared_for: i64,
        version: NewVersion,
        sender: &User,
    ) -> Result<Sent, DbError> {
        let NewVersion {
            bundle: bundle_text,
            declared_access,
            git_commit,
            source,
            migrations: list,
            structures: structure_map,
            static_files,
        } = version;
        let digest = crate::hex::sha256(bundle_text.as_bytes());
        let declared = declared_access.levels();
        let declared_access = Json(&declared_access);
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
        let bundle: Arc<str> = Arc::from(bundle_text);
        let structures = Json(&structure_map);
        let not_found = static_files.as_ref().map(|files| files.not_found);
        let columns = static_files.as_ref().map(Columns::of);
        let summary = static_files.as_ref().map(summary_of);
        // The files the Version serves, kept for memory once it is recorded.
        let site = static_files
            .as_ref()
            .map(|files| Arc::new(Site::new(files.not_found, files.files.iter().cloned())));
        let hosted_receipt = match &source {
            VersionSource::Hosted { receipt, .. } => Some(receipt.as_str()),
            VersionSource::Local => None,
        };
        let mut pending = PendingWrite::new(name, |name| self.after_lost(name, prepared_for));
        let sent = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let checked = match self.recording(transaction, name, sender, prepared_for).await? {
                    Decision::Allowed(checked) => checked,
                    Decision::Refused(reason) => return Ok(Recording::Refused(reason)),
                };
                let Some(writer) = checked.continuing(&list) else {
                    return Ok(Recording::Diverged);
                };
                let id = writer.id();
                let actor = writer.actor();
                let name = writer.name();
                if let VersionSource::Hosted {
                    application_id,
                    receipt,
                } = &source
                {
                    if *application_id != id
                        || !self
                            .receipt_matches(
                                writer.transaction(),
                                id,
                                &git_commit,
                                actor,
                                receipt,
                            )
                            .await?
                    {
                        return Ok(Recording::SourceMissing);
                    }
                    if super::commands::verify_repository(self, &writer, &git_commit)
                        .await?
                        .is_err()
                    {
                        return Ok(Recording::SourceUnavailable);
                    }
                    // The Version is accepted only after the final bounded Git
                    // validation returns and standing still holds under the
                    // recording lock, including platform Group changes made
                    // while that validation waited.
                    if let Decision::Refused(why) =
                        self.recheck_standing(&writer, sender).await?
                    {
                        return Ok(Recording::Refused(why));
                    }
                }
                let transaction = writer.transaction();
                let row = transaction
                    .query_one(
                        "WITH sent AS (
                                INSERT INTO versions (application_id, number, bundle, bundle_sha256,
                                                      declared_access, git_commit, created_by,
                                                      migrations, structures, not_found, hosted_receipt)
                                VALUES ($1,
                                        (SELECT coalesce(max(number), 0) + 1 FROM versions
                                         WHERE application_id = $1),
                                        $2, $3, $4, $5, $6, $7, $8, $9, $10)
                                RETURNING number, declared_access, git_commit, hosted_receipt, bundle_sha256,
                                          created_by, created_at, migrations, structures,
                                          not_found
                            ), serving AS (
                                UPDATE applications SET serving_version = (SELECT number FROM sent),
                                    serving_generation = serving_generation + 1
                                WHERE id = $1
                                RETURNING serving_generation
                            )
                            SELECT (SELECT a.name FROM applications a WHERE a.id = $1)
                                     AS application, $1 AS application_id,
                                   number, declared_access, git_commit, hosted_receipt, bundle_sha256, migrations,
                                   created_by, created_at, structures, not_found,
                                   0::bigint AS static_files, 0::bigint AS static_bytes,
                             (SELECT serving_generation FROM serving) AS serving_generation FROM sent",
                        &[
                            &id,
                            &&*bundle,
                            &digest,
                            &declared_access,
                            &git_commit,
                            &actor,
                            &migrations,
                            &structures,
                            &not_found,
                            &hosted_receipt,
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
                    let held = held_digests(transaction, name, &columns.digests).await?;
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
                let serving = Serving {
                    // Memory keeps the name with the new shared Version.
                    application: name.clone(),
                    version: record.number,
                    bundle,
                    declared: declared.bound(id, writer.private_files()),
                    site,
                };
                self.before_commit(name, id);
                pending.commit(writer.into_transaction(), |name| {
                    self.install_serving(name, serving, generation);
                }).await?;
                Ok(Recording::Recorded(Box::new(record)))
            })
            .await;
        match pending.answer(sent)? {
            Recording::SourceMissing => Ok(Sent::SourceMissing),
            Recording::SourceUnavailable => Ok(Sent::SourceUnavailable),
            Recording::Recorded(record) => Ok(Sent::Sent(*record)),
            Recording::Refused(reason) => Ok(Sent::Denied(reason)),
            Recording::Diverged => Ok(Sent::Diverged),
            Recording::Missing { path, digest } => Ok(Sent::StaticFileMissing {
                digest: crate::static_site::Digest::new(&digest)
                    .map_err(|_| DbError::unexpected("a digest"))?,
                path,
            }),
        }
    }

    /// Check standing and compare the serving Version under the same
    /// Application lock. Even a request with no previous Version checks
    /// standing before it can report the current serving Version.
    pub(super) async fn go_back(
        &self,
        name: &ApplicationName,
        user: &User,
        expected: i64,
        back: GoBack,
    ) -> Result<WentBack, DbError> {
        let from = back.from();
        let mut pending = PendingWrite::new(name, |name| self.after_lost(name, expected));
        let switched = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let writer = match self.contributor(transaction, name, user, expected).await? {
                    Decision::Allowed(writer) => writer,
                    Decision::Refused(reason) => return Ok(WentBack::Denied(reason)),
                };
                if writer.serving() != Some(from.get()) {
                    return Ok(WentBack::ServingChanged(writer.serving()));
                }
                let Some(to) = back.to() else {
                    return Ok(WentBack::NoPreviousVersion);
                };
                let Ok(to_stored) = i32::try_from(to.get()) else {
                    return Ok(WentBack::NoPreviousVersion);
                };
                let id = writer.id();
                let transaction = writer.transaction();
                let row = transaction
                    .query_opt(
                        "WITH switched AS (
                            UPDATE applications a
                            SET serving_version = $2,
                                serving_generation = a.serving_generation + 1
                            WHERE a.id = $1 AND EXISTS (SELECT 1 FROM versions v
                                          WHERE v.application_id = a.id AND v.number = $2)
                            RETURNING a.id, a.serving_generation
                        )
                        SELECT s.serving_generation, v.bundle, v.declared_access, v.migrations,
                               v.not_found,
                               (SELECT l.migrations FROM versions l WHERE l.application_id = s.id
                                ORDER BY l.number DESC LIMIT 1) AS latest_migrations
                        FROM switched s
                        JOIN versions v ON v.application_id = s.id AND v.number = $2",
                        &[&id, &to_stored],
                    )
                    .await?;
                let Some(row) = row else {
                    return Ok(WentBack::NoPreviousVersion);
                };
                let Switched {
                    generation,
                    to_list,
                    latest,
                    bundle,
                    declared,
                    not_found,
                } = Switched::from_row(&row)?;
                let files = match not_found {
                    Some(_) => {
                        super::static_files::version_files(transaction, id, to_stored).await?
                    }
                    None => Vec::new(),
                };
                let migrations_not_undone: Vec<String> = latest
                    .into_iter()
                    .filter(|m| !to_list.iter().any(|t| t.name == m.name))
                    .map(|m| m.name)
                    .collect();
                let serving = Serving {
                    // Memory keeps the name with the selected Version.
                    application: writer.name().clone(),
                    version: to.get(),
                    bundle,
                    declared: declared.bound(id, writer.private_files()),
                    site: not_found.map(|not_found| Arc::new(Site::new(not_found, files))),
                };
                self.before_commit(name, id);
                pending
                    .commit(writer.into_transaction(), |name| {
                        self.install_serving(name, serving, generation);
                    })
                    .await?;
                Ok(WentBack::WentBack {
                    to,
                    migrations_not_undone,
                })
            })
            .await;
        pending.answer(switched)
    }

    /// The newest `limit` Versions of `name`, oldest first; `None` when
    /// there is no such Application.
    pub async fn versions(
        &self,
        id: i64,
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
                        "SELECT a.name AS application, v.application_id, v.number, v.declared_access, v.git_commit, v.hosted_receipt,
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
                              WHERE a.expires_at IS NULL AND a.name = $1 AND a.id = $3
                              ORDER BY v.number",
                        &[&name.as_str(), &limit, &id],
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

    /// The Version `number` of `name`, if there is one (local run).
    pub async fn version(
        &self,
        name: &ApplicationName,
        number: VersionNumber,
    ) -> Result<Option<VersionRecord>, DbError> {
        self.reading_version(name, number, None).await
    }

    /// The Version `number` read for the live Application `id` named `name`.
    pub async fn version_for(
        &self,
        id: i64,
        name: &ApplicationName,
        number: VersionNumber,
    ) -> Result<Option<VersionRecord>, DbError> {
        self.reading_version(name, number, Some(id)).await
    }

    async fn reading_version(
        &self,
        name: &ApplicationName,
        number: VersionNumber,
        expected: Option<i64>,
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
                        "SELECT a.name AS application, v.application_id, v.number, v.declared_access, v.git_commit, v.hosted_receipt,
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
                              WHERE a.expires_at IS NULL AND a.name = $1 AND v.number = $2
                                AND ($3::bigint IS NULL OR a.id = $3)",
                        &[&name.as_str(), &number, &expected],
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
    SourceMissing,
    SourceUnavailable,
    Refused(Denied),
    Recorded(Box<VersionRecord>),
    /// A Version recorded meanwhile has migrations this one does not continue.
    Diverged,
    /// A file the Version lists is no longer held for the name.
    Missing {
        path: String,
        digest: String,
    },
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
    /// the list is broken (`static-refused`), the Application `expected` is
    /// gone (`404`), or a file is not held for `name`
    /// (`static-file-missing`, the first in the list's order). Each makes
    /// nothing.
    async fn static_refusal(
        &self,
        name: &ApplicationName,
        expected: i64,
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
            match self.static_held(name, expected, &digests).await? {
                Some(held) => held,
                None => return Ok(Some(Sent::Denied(Denied::Missing))),
            }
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
