//! The static files an Application's Versions list, kept in the platform
//! database beside the Versions (blackbox/CONTRACT.md, "Static files"):
//! which files are held for a name, a file received as a stream and stored
//! in pieces, a piece read back, and what the serving Version's `Site` is
//! made of.
//!
//! **A file is received without being held whole**, and without a connection
//! of the pool held while the client takes its time: each piece (at most
//! [`PIECE_BYTES`], 256 KiB) is stored by one short statement under an
//! upload's number as it arrives (chosen by the agent, so that the pool's 20
//! seconds an operation and its sixteen connections are not what an upload
//! of minutes is made of), and, once the SHA-256 and the length are what was
//! said, one transaction makes the pieces the file's. Pieces of an upload
//! that never finished (a client that left) are removed with the files no
//! Version lists, an hour after they were stored, by the one `DELETE` that
//! runs when a file is sent and when `missing` is asked: no task of its own.

use std::collections::HashMap;
use std::time::Duration;

use bytes::Bytes;
use sha2::{Digest as _, Sha256};
use tokio_postgres::Row;

use crate::body::{Chunks, ReadFailure};
use crate::calendar::Interval;
use crate::platform_db::{Client, DbError, FromRow, Transaction, column};
use crate::static_site::{Digest, File, Listed, MAX_FILE_BYTES, NotFound};

use super::applications::lock_name;
use super::types::{ApplicationName, NewStatic};
use super::{Decision, Denied, Registry};
use crate::user::User;

/// The most one piece of a file holds: every piece of a file but its last is
/// this long.
pub const PIECE_BYTES: usize = 256 * 1024;

/// How long a file no Version lists is kept after it was sent, and the
/// pieces of an upload that did not finish after they were stored.
const KEPT: Duration = Duration::from_secs(60 * 60);

/// How long a file may go without a byte while it is received.
pub const STALLED_AFTER: Duration = Duration::from_secs(30);

/// What a file's reception came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Received {
    /// The file was stored.
    Stored(u64),
    /// The installation held it for the name already: nothing was written.
    Held(u64),
}

/// Why a file was not stored.
#[derive(Debug, thiserror::Error)]
pub enum ReceiveError {
    /// The bytes are not the file the path says.
    #[error("the bytes are not the file the path names")]
    Mismatch,
    /// The body could not be read to its end.
    #[error("the body could not be read")]
    Body(ReadFailure),
    #[error(transparent)]
    Database(#[from] DbError),
}

struct Destination<'db> {
    transaction: Transaction<'db>,
    id: Option<i64>,
}

struct Upload {
    id: Option<i64>,
    upload: i64,
    duplicate: bool,
}

// Chosen by the agent: outside the range of piece numbers for a 25 MiB
// file. Retention moves this empty piece with the rest, even if the name
// is taken and released before the sender supplies the first byte.
const FREE_MARKER: i32 = i32::MAX;

/// A file held for a name: its digest.
struct HeldRow {
    sha256: String,
}

impl FromRow for HeldRow {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            sha256: column(row, "sha256")?,
        })
    }
}

/// A row of the active identity's inventory with its asked files: both
/// members are none when the identity holds none that were asked.
struct HeldMatch {
    sha256: Option<String>,
    size: Option<i64>,
}

impl FromRow for HeldMatch {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            sha256: column(row, "sha256")?,
            size: column(row, "size")?,
        })
    }
}

/// A file of a Version as the database lists it.
struct VersionFileRow {
    application: i64,
    path: String,
    sha256: String,
    size: i64,
}

impl FromRow for VersionFileRow {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            application: column(row, "application_id")?,
            path: column(row, "path")?,
            sha256: column(row, "sha256")?,
            size: column(row, "size")?,
        })
    }
}

/// A stored file's digest and size read as the types a Version holds.
fn file_of(sha256: &str, size: i64) -> Result<File, DbError> {
    Ok(File {
        digest: Digest::new(sha256).map_err(|_| DbError::unexpected("a stored digest"))?,
        size: u64::try_from(size).map_err(|_| DbError::unexpected("a stored size"))?,
    })
}

/// The files of the serving Versions of the Applications `ids`, by
/// Application id (read in the transaction the Versions were), each as the
/// [`Listed`] a [`crate::static_site::Site`] is made of.
pub(super) async fn serving_files(
    transaction: &Transaction<'_>,
    ids: &[i64],
) -> Result<HashMap<i64, Vec<Listed>>, DbError> {
    let rows = transaction
        .query(
            "SELECT f.application_id, f.path, f.sha256, f.size
               FROM version_static_files f
               JOIN applications a ON a.id = f.application_id AND a.serving_version = f.number
              WHERE f.application_id = ANY ($1)",
            &[&ids],
        )
        .await?;
    let mut by_application: HashMap<i64, Vec<Listed>> = HashMap::new();
    for row in &rows {
        let VersionFileRow {
            application,
            path,
            sha256,
            size,
        } = VersionFileRow::from_row(row)?;
        by_application.entry(application).or_default().push(Listed {
            path,
            file: file_of(&sha256, size)?,
        });
    }
    Ok(by_application)
}

/// The files of the Version `number` of the Application `id`, the same way.
pub(super) async fn version_files(
    transaction: &Transaction<'_>,
    id: i64,
    number: i32,
) -> Result<Vec<Listed>, DbError> {
    let rows = transaction
        .query(
            "SELECT application_id, path, sha256, size FROM version_static_files
              WHERE application_id = $1 AND number = $2",
            &[&id, &number],
        )
        .await?;
    rows.iter()
        .map(|row| {
            let VersionFileRow {
                path, sha256, size, ..
            } = VersionFileRow::from_row(row)?;
            Ok(Listed {
                path,
                file: file_of(&sha256, size)?,
            })
        })
        .collect()
}

/// A Version's files as the records the API answers list them: by path,
/// bytewise.
#[derive(Debug)]
pub struct VersionStatic {
    pub not_found: NotFound,
    pub files: Vec<Listed>,
}

/// What the one statement that removes what is no longer wanted is asked:
/// every file no Version lists that was sent more than `$1` ago, and the
/// pieces they had, and the pieces of uploads that did not finish.
const SWEEP: &str = "
    WITH old AS (
        SELECT f.application_name, f.sha256 FROM static_files f
         WHERE f.sent_at < now() - $1::interval AND f.application_name NOT LIKE ':%'
           AND NOT EXISTS (SELECT FROM applications a WHERE a.name=f.application_name AND a.expires_at IS NOT NULL)
           AND NOT EXISTS (SELECT 1 FROM version_static_files v
                            WHERE v.application_name = f.application_name AND v.sha256 = f.sha256)
           FOR UPDATE SKIP LOCKED
    ), gone AS (
        DELETE FROM static_files f USING old
         WHERE f.application_name = old.application_name AND f.sha256 = old.sha256
        RETURNING f.application_name, f.sha256
    ), pieces AS (
        DELETE FROM static_file_pieces p USING gone
         WHERE p.application_name = gone.application_name AND p.sha256 = gone.sha256
           AND p.upload = 0
        RETURNING 1
    ), unfinished AS (
        DELETE FROM static_file_pieces p
         WHERE p.upload <> 0 AND p.application_name NOT LIKE ':%' AND p.staged_at < now() - $1::interval
        RETURNING 1
    )
    SELECT (SELECT count(*) FROM gone) AS files, (SELECT count(*) FROM unfinished) AS staged";

impl Registry {
    /// Removes what is no longer wanted ([`SWEEP`]): bounded in time by the
    /// pool's own limit, no task of its own. A failure is not the caller's:
    /// the next send or question tries again.
    async fn sweep_static(&self) {
        let kept = Interval(KEPT);
        let _swept = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client.execute(SWEEP, &[&kept]).await.map_err(DbError::from)
            })
            .await;
    }

    /// Look up the name only after creation has settled. An expired or
    /// deleted row still owns the name; contributor() refuses it and checks
    /// current Groups and standing under the Application lock for a live row.
    /// An identity path passes `expected`; no row, another id or an inactive
    /// row is missing before any permission check. Only the legacy path
    /// (none) creates a free-name destination.
    async fn static_destination<'db>(
        &self,
        transaction: Transaction<'db>,
        name: &ApplicationName,
        user: &User,
        expected: Option<i64>,
    ) -> Result<Decision<Destination<'db>>, DbError> {
        lock_name(&transaction, name).await?;
        let row = transaction
            .query_opt(
                "SELECT id FROM applications WHERE name=$1",
                &[&name.as_str()],
            )
            .await?;
        let Some(row) = row else {
            return Ok(if expected.is_some() {
                Decision::Refused(Denied::Missing)
            } else {
                Decision::Allowed(Destination {
                    transaction,
                    id: None,
                })
            });
        };
        let id = column(&row, "id")?;
        if expected.is_some_and(|expected| expected != id) {
            return Ok(Decision::Refused(Denied::Missing));
        }
        Ok(match self.contributor(transaction, name, user, id).await? {
            Decision::Allowed(checked) => Decision::Allowed(Destination {
                transaction: checked.into_transaction(),
                id: Some(id),
            }),
            Decision::Refused(why) => Decision::Refused(why),
        })
    }

    /// Check standing before disclosing a form problem.
    pub(crate) async fn static_access(
        &self,
        name: &ApplicationName,
        user: &User,
        expected: Option<i64>,
    ) -> Result<Decision<()>, DbError> {
        self.database
            .pool()
            .run(async |client: &mut Client| {
                Ok(
                    match self
                        .static_destination(client.transaction().await?, name, user, expected)
                        .await?
                    {
                        Decision::Allowed(_) => Decision::Allowed(()),
                        Decision::Refused(why) => Decision::Refused(why),
                    },
                )
            })
            .await
    }

    /// Of `asked`, the digests not held for `name`, in the order asked, each
    /// once; and the ones that are held are kept for another hour.
    pub(crate) async fn static_missing(
        &self,
        name: &ApplicationName,
        user: &User,
        expected: Option<i64>,
        asked: &[Digest],
    ) -> Result<Decision<Vec<Digest>>, DbError> {
        self.sweep_static().await;
        let texts: Vec<&str> = asked.iter().map(Digest::as_str).collect();
        let rows = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = match self
                    .static_destination(client.transaction().await?, name, user, expected)
                    .await?
                {
                    Decision::Allowed(target) => target.transaction,
                    Decision::Refused(why) => return Ok(Decision::Refused(why)),
                };
                let rows = match expected {
                    Some(id) => {
                        transaction
                            .query(
                                "UPDATE static_files f SET sent_at = now()
                                   FROM applications a
                                  WHERE f.application_name = $1 AND f.sha256 = ANY ($2)
                                    AND a.name = f.application_name AND a.id = $3
                                    AND a.expires_at IS NULL
                                  RETURNING f.sha256",
                                &[&name.as_str(), &texts, &id],
                            )
                            .await?
                    }
                    None => {
                        transaction
                            .query(
                                "UPDATE static_files SET sent_at = now()
                                  WHERE application_name = $1 AND sha256 = ANY ($2)
                                  RETURNING sha256",
                                &[&name.as_str(), &texts],
                            )
                            .await?
                    }
                };
                transaction.commit().await?;
                Ok(Decision::Allowed(rows))
            })
            .await?;
        let rows = match rows {
            Decision::Allowed(rows) => rows,
            Decision::Refused(why) => return Ok(Decision::Refused(why)),
        };
        let mut held = std::collections::HashSet::with_capacity(rows.len());
        for row in &rows {
            held.insert(HeldRow::from_row(row)?.sha256);
        }
        let mut seen = std::collections::HashSet::new();
        Ok(Decision::Allowed(
            asked
                .iter()
                .filter(|digest| !held.contains(digest.as_str()) && seen.insert(digest.as_str()))
                .cloned()
                .collect(),
        ))
    }

    /// The sizes of those of `asked` held for the active Application `id`
    /// named `name`, from one read-only table snapshot; `None` when that
    /// active identity is gone or another id holds the name now.
    pub(super) async fn static_held(
        &self,
        name: &ApplicationName,
        expected: i64,
        asked: &[Digest],
    ) -> Result<Option<HashMap<Digest, u64>>, DbError> {
        let texts: Vec<&str> = asked.iter().map(Digest::as_str).collect();
        let rows = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query(
                        "SELECT f.sha256, f.size FROM applications a
                           LEFT JOIN static_files f
                             ON f.application_name = a.name AND f.sha256 = ANY ($3)
                          WHERE a.name = $1 AND a.id = $2 AND a.expires_at IS NULL",
                        &[&name.as_str(), &expected, &texts],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        if rows.is_empty() {
            return Ok(None);
        }
        let mut held = HashMap::with_capacity(rows.len());
        for row in &rows {
            let HeldMatch { sha256, size } = HeldMatch::from_row(row)?;
            let (Some(sha256), Some(size)) = (sha256, size) else {
                continue;
            };
            let file = file_of(&sha256, size)?;
            held.insert(file.digest, file.size);
        }
        Ok(Some(held))
    }

    /// Receives the file `claimed` for `name` from `body` as it arrives and
    /// stores it, when its SHA-256 is `claimed`; `user` sent it. At most 25
    /// MiB; the body is read a chunk at a time and never held whole.
    pub(crate) async fn receive_static<B>(
        &self,
        name: &ApplicationName,
        expected: Option<i64>,
        claimed: &Digest,
        user: &User,
        body: &mut Chunks<B>,
    ) -> Result<Decision<Received>, ReceiveError>
    where
        B: hyper::body::Body<Data = Bytes> + Unpin,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        self.sweep_static().await;
        let owner = match self.upload_owner(name, expected, claimed, user).await? {
            Decision::Allowed(owner) => owner,
            Decision::Refused(why) => return Ok(Decision::Refused(why)),
        };
        let result = self.stream_file(name, claimed, user, &owner, body).await;
        if !matches!(result, Ok(Decision::Allowed(_))) {
            self.unstage(name, claimed, owner.upload).await;
        }
        result
    }

    async fn stream_file<B>(
        &self,
        name: &ApplicationName,
        claimed: &Digest,
        user: &User,
        owner: &Upload,
        body: &mut Chunks<B>,
    ) -> Result<Decision<Received>, ReceiveError>
    where
        B: hyper::body::Body<Data = Bytes> + Unpin,
        B::Error: Into<Box<dyn std::error::Error + Send + Sync>>,
    {
        let mut hasher = Sha256::new();
        let mut size: u64 = 0;
        let mut piece: i32 = 0;
        // At most a piece and the chunk that completed it; the copy into it
        // is what makes a piece's statement one bind.
        let mut buffer: Vec<u8> = Vec::with_capacity(PIECE_BYTES);
        loop {
            let chunk = match body.next().await {
                Ok(Some(chunk)) => chunk,
                Ok(None) => break,
                Err(failure) => return Err(ReceiveError::Body(failure)),
            };
            hasher.update(&chunk);
            size = size.saturating_add(u64::try_from(chunk.len()).unwrap_or(u64::MAX));
            if size > MAX_FILE_BYTES {
                return Err(ReceiveError::Body(ReadFailure::TooLarge));
            }
            if owner.duplicate {
                continue;
            }
            let mut rest: &[u8] = &chunk;
            while !rest.is_empty() {
                let room = PIECE_BYTES.saturating_sub(buffer.len());
                let (take, later) = rest.split_at(room.min(rest.len()));
                buffer.extend_from_slice(take);
                rest = later;
                if buffer.len() == PIECE_BYTES {
                    if !self
                        .stage_piece(name, claimed, owner, piece, &buffer)
                        .await?
                    {
                        return Ok(Decision::Refused(Denied::Missing));
                    }
                    piece = piece.saturating_add(1);
                    buffer.clear();
                }
            }
        }
        if Digest::of_hash(&hasher.finalize()) != *claimed {
            return Err(ReceiveError::Mismatch);
        }
        if !buffer.is_empty() {
            if !self
                .stage_piece(name, claimed, owner, piece, &buffer)
                .await?
            {
                return Ok(Decision::Refused(Denied::Missing));
            }
            piece = piece.saturating_add(1);
        }
        Ok(self
            .make_file(name, claimed, owner, size, piece, user)
            .await?)
    }

    async fn upload_owner(
        &self,
        name: &ApplicationName,
        expected: Option<i64>,
        digest: &Digest,
        user: &User,
    ) -> Result<Decision<Upload>, DbError> {
        self.database
            .pool()
            .run(async |client: &mut Client| {
                let target = self
                    .static_destination(client.transaction().await?, name, user, expected)
                    .await?;
                let Destination { transaction, id } = match target {
                    Decision::Allowed(target) => target,
                    Decision::Refused(why) => return Ok(Decision::Refused(why)),
                };
                let row = transaction
                    .query_one("SELECT nextval('static_uploads') AS upload", &[])
                    .await?;
                let upload = column(&row, "upload")?;
                let duplicate = transaction
                    .query_opt(
                        "SELECT 1 FROM static_files WHERE application_name=$1 AND sha256=$2",
                        &[&name.as_str(), &digest.as_str()],
                    )
                    .await?
                    .is_some();
                if id.is_none() {
                    transaction.execute(
                    "INSERT INTO static_file_pieces (application_name, sha256, upload, piece, bytes)
                     VALUES ($1, $2, $3, $4, ''::bytea)",
                    &[&name.as_str(), &digest.as_str(), &upload, &FREE_MARKER],
                ).await?;
                }
                transaction.commit().await?;
                Ok(Decision::Allowed(Upload {
                    id,
                    upload,
                    duplicate,
                }))
            })
            .await
    }

    /// Lock the live row or free-name marker through this insert, so
    /// quarantine cannot finish moving the upload out from under us.
    async fn stage_piece(
        &self,
        name: &ApplicationName,
        digest: &Digest,
        owner: &Upload,
        piece: i32,
        bytes: &[u8],
    ) -> Result<bool, DbError> {
        self.database.pool().run(async |client: &mut Client| {
            let staged = match owner.id {
                Some(id) => client.execute(
                    "INSERT INTO static_file_pieces (application_name, sha256, upload, piece, bytes)
                     SELECT a.name, $2, $3, $4, $5 FROM applications a
                      WHERE a.name=$1 AND a.id=$6 AND a.expires_at IS NULL FOR SHARE",
                    &[&name.as_str(), &digest.as_str(), &owner.upload, &piece, &bytes, &id],
                ).await?,
                None => client.execute(
                    "INSERT INTO static_file_pieces (application_name, sha256, upload, piece, bytes)
                     SELECT application_name, sha256, upload, $4, $5 FROM static_file_pieces
                      WHERE application_name=$1 AND sha256=$2 AND upload=$3 AND piece=$6
                        AND NOT EXISTS (SELECT FROM applications WHERE name=$1) FOR SHARE",
                    &[&name.as_str(), &digest.as_str(), &owner.upload, &piece, &bytes, &FREE_MARKER],
                ).await?,
            };
            Ok(staged == 1)
        }).await
    }

    /// Removes what an upload that did not finish stored; a failure leaves
    /// it for [`SWEEP`].
    async fn unstage(&self, name: &ApplicationName, digest: &Digest, upload: i64) {
        let _removed = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .execute(
                        "DELETE FROM static_file_pieces
                          WHERE application_name = $1 AND sha256 = $2 AND upload = $3",
                        &[&name.as_str(), &digest.as_str(), &upload],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await;
    }

    /// Makes the pieces of `upload` the file `digest` of `name`, in one
    /// transaction; a file held meanwhile is left as it was and the pieces
    /// are removed.
    async fn make_file(
        &self,
        name: &ApplicationName,
        digest: &Digest,
        owner: &Upload,
        size: u64,
        pieces: i32,
        user: &User,
    ) -> Result<Decision<Received>, DbError> {
        let stored = i64::try_from(size).map_err(|_| DbError::unexpected("a file's size"))?;
        let expected =
            u64::try_from(pieces).map_err(|_| DbError::unexpected("a negative piece count"))?;
        self.database
            .pool()
            .run(async |client: &mut Client| {
                // The confirmed id is the identity finalization expects; a free
                // legacy upload has none. Recheck before held or new files.
                let target = self
                    .static_destination(client.transaction().await?, name, user, owner.id)
                    .await?;
                let Destination { transaction, id } = match target {
                    Decision::Allowed(target) => target,
                    Decision::Refused(why) => return Ok(Decision::Refused(why)),
                };
                let upload = owner.upload;
                if id != owner.id {
                    return Ok(Decision::Refused(Denied::Missing));
                }
                if id.is_none() && transaction.execute(
                    "DELETE FROM static_file_pieces WHERE application_name=$1 AND sha256=$2 AND upload=$3 AND piece=$4",
                    &[&name.as_str(), &digest.as_str(), &upload, &FREE_MARKER],
                ).await? != 1 {
                    return Ok(Decision::Refused(Denied::Missing));
                }
                // A duplicate skipped staging. The sweep may have removed it
                // while the sender was streaming; never publish an empty shell.
                if owner.duplicate {
                    let held = transaction.query_opt(
                        "SELECT 1 FROM static_files WHERE application_name=$1 AND sha256=$2 AND size=$3 FOR SHARE",
                        &[&name.as_str(), &digest.as_str(), &stored],
                    ).await?;
                    if held.is_none() {
                        return Ok(Decision::Refused(Denied::Missing));
                    }
                    transaction.commit().await?;
                    return Ok(Decision::Allowed(Received::Held(size)));
                }
                let made = transaction
                    .execute(
                        "INSERT INTO static_files (application_name, sha256, size, sent_by)
                         VALUES ($1, $2, $3, $4)
                         ON CONFLICT (application_name, sha256) DO NOTHING",
                        &[&name.as_str(), &digest.as_str(), &stored, &user.id.as_str()],
                    )
                    .await?;
                let made = if made == 1 {
                    let promoted = transaction
                        .execute(
                            "UPDATE static_file_pieces SET upload = 0
                              WHERE application_name = $1 AND sha256 = $2 AND upload = $3",
                            &[&name.as_str(), &digest.as_str(), &upload],
                        )
                        .await?;
                    // A long-running stream can lose its oldest pieces to SWEEP.
                    if promoted != expected {
                        return Ok(Decision::Refused(Denied::Missing));
                    }
                    Received::Stored(size)
                } else {
                    transaction
                        .execute(
                            "DELETE FROM static_file_pieces
                              WHERE application_name = $1 AND sha256 = $2 AND upload = $3",
                            &[&name.as_str(), &digest.as_str(), &upload],
                        )
                        .await?;
                    Received::Held(size)
                };
                transaction.commit().await?;
                Ok(Decision::Allowed(made))
            })
            .await
    }

    /// The piece `piece` of the file `digest` of `name`; `None` when there
    /// is none (the file is not there, or the piece is past its end).
    pub async fn static_piece(
        &self,
        name: &ApplicationName,
        application_id: i64,
        digest: &Digest,
        piece: i32,
    ) -> Result<Option<Bytes>, DbError> {
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_opt(
                        "SELECT bytes FROM static_file_pieces
                          WHERE application_name = $1 AND sha256 = $3 AND upload = 0 AND piece = $4
                            AND EXISTS (SELECT FROM applications
                                         WHERE id = $2 AND name = $1 AND expires_at IS NULL)",
                        &[&name.as_str(), &application_id, &digest.as_str(), &piece],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        // One piece, at most 256 KiB, copied out of the row once.
        row.map(|row| column::<Vec<u8>>(&row, "bytes").map(Bytes::from))
            .transpose()
    }

    /// The static files of the Version `number` of `name` (`None`: it has
    /// none, or there is no such Version), sorted by path bytewise.
    pub async fn version_static(
        &self,
        id: i64,
        name: &ApplicationName,
        number: i32,
    ) -> Result<Option<VersionStatic>, DbError> {
        let found = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let row = transaction
                    .query_opt(
                        "SELECT a.id, v.not_found FROM applications a
                           JOIN versions v ON v.application_id = a.id
                          WHERE a.id = $1 AND a.expires_at IS NULL AND a.name = $2 AND v.number = $3
                            FOR SHARE OF a",
                        &[&id, &name.as_str(), &number],
                    )
                    .await?;
                let Some(row) = row else {
                    return Ok(None);
                };
                let VersionHead { id, not_found } = VersionHead::from_row(&row)?;
                let Some(not_found) = not_found else {
                    return Ok(None);
                };
                let mut files = version_files(&transaction, id, number).await?;
                transaction.commit().await?;
                files.sort_by(|a, b| a.path.as_bytes().cmp(b.path.as_bytes()));
                Ok(Some(VersionStatic { not_found, files }))
            })
            .await?;
        Ok(found)
    }
}

/// The Application's id and what its Version does when no file answers, as
/// `version_static` asks for them.
struct VersionHead {
    id: i64,
    /// None: the Version has no static files.
    not_found: Option<NotFound>,
}

impl FromRow for VersionHead {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "id")?,
            not_found: column(row, "not_found")?,
        })
    }
}

/// The files `new` lists, as the arrays of the statement that inserts them.
pub(super) struct Columns {
    pub paths: Vec<String>,
    pub digests: Vec<String>,
    pub sizes: Vec<i64>,
}

impl Columns {
    pub(super) fn of(new: &NewStatic) -> Self {
        let mut columns = Self {
            paths: Vec::with_capacity(new.files.len()),
            digests: Vec::with_capacity(new.files.len()),
            sizes: Vec::with_capacity(new.files.len()),
        };
        for Listed { path, file } in &new.files {
            // At most 2,000 entries (checked before): copied once into the
            // statement's arrays.
            columns.paths.push(path.clone());
            columns.digests.push(file.digest.as_str().to_owned());
            columns
                .sizes
                .push(i64::try_from(file.size).unwrap_or(i64::MAX));
        }
        columns
    }
}
