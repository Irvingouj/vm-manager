//! A deleted Application keeps its row and name until expiry. The first
//! cleanup transaction closes restoration permanently, even if the clock
//! later moves backwards. Every subsequent step is safe to repeat.
use std::sync::Arc;
use std::time::Duration;

use super::memory::{DeleteOutcome, Deletion};
use super::{ApplicationName, Decision, Registry};
use crate::administrators::Approval;
use crate::calendar::Timestamp;
use crate::hosted_git::{Cleanup, Removal};
use crate::job_id::State;
use crate::log;
use crate::platform_db::{Client, DbError, FromRow, PendingWrite, Transaction, column};
use crate::task::OwnedTask;
use crate::user::User;

impl Registry {
    pub(super) async fn delete(
        &self,
        name: &ApplicationName,
        user: &User,
        expected: i64,
    ) -> Result<Decision<Timestamp>, DbError> {
        // The period this deletion reads, before its transaction: a change
        // answered 200 orders later deletions, never one already under way.
        let retention = self.retention.days().interval();
        let mut pending = PendingWrite::new(Arc::new(Deletion { id: expected }), |deletion| {
            self.deleted(name, deletion, DeleteOutcome::Unconfirmed);
        });
        self.database
            .pool()
            .run(async |client: &mut Client| {
                let writer = match self
                    .contributor(client.transaction().await?, name, user, expected)
                    .await?
                {
                    Decision::Allowed(writer) => writer,
                    Decision::Refused(why) => return Ok(Decision::Refused(why)),
                };
                let tx = writer.transaction();
                // At most 1,000 live Jobs. Keep each worker's reservation
                // until it ends; a raised revision prevents rescheduling.
                // Only the affected Users may now exceed the 100 terminal
                // Jobs limit. Delete their oldest unoccupied results.
                tx.execute(
                    "WITH cancelled AS (
                        UPDATE jobs SET state=$2, ended_at=clock_timestamp(),
                            next_at=NULL, check_after=NULL, retry=false, reason=NULL, revision=revision+1,
                            tool_digest=NULL, session_id=NULL, stand_in_groups=NULL, payload_json=NULL
                         WHERE application=$1 AND ended_at IS NULL RETURNING user_id
                    ), counts AS (
                        SELECT c.user_id, count(*) AS added FROM cancelled c GROUP BY c.user_id
                    )
                    DELETE FROM jobs WHERE seq IN (
                        SELECT old.seq FROM counts c CROSS JOIN LATERAL (
                            SELECT j.seq, j.lease FROM jobs j WHERE j.application=$1 AND j.user_id=c.user_id
                              AND j.ended_at IS NOT NULL
                            ORDER BY (j.lease IS NOT NULL) DESC, j.ended_at DESC, j.seq DESC
                            OFFSET greatest(0, 100-c.added)
                        ) old WHERE old.lease IS NULL
                    )",
                    &[&name.as_str(), &State::Cancelled],
                )
                .await?;
                let row = tx
                    .query_one(
                        "UPDATE applications SET expires_at=clock_timestamp() + $2::interval
                          WHERE id=$1 RETURNING expires_at",
                        &[&writer.id(), &retention],
                    )
                    .await?;
                let expires_at = column(&row, "expires_at")?;
                self.deleting(name, &pending.affected);
                pending
                    .commit(writer.into_transaction(), |deletion| {
                        self.deleted(name, deletion, DeleteOutcome::Committed);
                    })
                    .await?;
                Ok(Decision::Allowed(expires_at))
            })
            .await
    }

    pub(crate) async fn restore(
        &self,
        _approval: &Approval,
        name: &ApplicationName,
    ) -> Result<bool, DbError> {
        let restored = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let tx = client.transaction().await?;
                // Check the clock *after* any wait for the lock.
                let found = tx
                    .query_opt(
                        "SELECT id FROM applications
                          WHERE name=$1 AND expires_at IS NOT NULL FOR UPDATE",
                        &[&name.as_str()],
                    )
                    .await?;
                let Some(found) = found else {
                    return Ok(false);
                };
                let id = column(&found, "id")?;
                let changed = tx
                    .execute(
                        "UPDATE applications SET expires_at=NULL WHERE name=$1
                            AND NOT retiring AND expires_at>clock_timestamp()",
                        &[&name.as_str()],
                    )
                    .await?;
                if changed == 0 {
                    return Ok(false);
                }
                self.restoring(name, id);
                tx.commit().await?;
                Ok(true)
            })
            .await?;
        if restored {
            self.refresh_lifetime(name).await;
        }
        Ok(restored)
    }

    /// Commit already invalidated the snapshot and fired its stop signal.
    /// On failure leave it unknown: opening must read it back successfully
    /// (including any pre-existing disable) before it can serve again.
    async fn refresh_lifetime(&self, name: &ApplicationName) {
        if self
            .read_back(name, crate::resources::read_back_deadline())
            .await
            .is_err()
        {
            log::report(&super::ApplicationUnknown::of_one(name.as_str()));
        }
    }

    /// One installed worker, one Application per turn. Rotate by id so a
    /// database that cannot be dropped does not hold up later Applications.
    pub(crate) fn start_retention(self: &Arc<Self>) -> OwnedTask {
        let registry = Arc::clone(self);
        OwnedTask::spawn(async move {
            let mut cursor = Cursor::default();
            let mut cleanup = Cleanup::default();
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                tick.tick().await;
                let outcome = registry.retire_next(&mut cursor, &mut cleanup).await;
                if let Err(error) = outcome {
                    log::report(&crate::platform_db::PlatformDatabaseFailed {
                        error: error.to_string(),
                    });
                }
            }
        })
    }

    async fn retire_next(&self, cursor: &mut Cursor, cleanup: &mut Cleanup) -> Result<(), DbError> {
        let next = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let tx = client.transaction().await?;
                let row = tx
                    .query_opt(
                        "SELECT a.id, a.name, EXISTS(
                             SELECT FROM own_databases o WHERE o.application_id = a.id
                         ) AS provisioned
                         FROM applications a
                         WHERE a.expires_at IS NOT NULL AND a.name NOT LIKE ':%'
                           AND (a.retiring OR a.expires_at <= now()) AND a.id > $1
                         ORDER BY a.id LIMIT 1 FOR UPDATE OF a SKIP LOCKED",
                        &[&cursor.last_id],
                    )
                    .await?;
                let Some(row) = row else {
                    return Ok(None);
                };
                let expired = Expired::from_row(&row)?;
                // Advance even if the claim rolls back on an owner or role error.
                cursor.last_id = expired.id;
                self.own
                    .claim_locked(&tx, expired.id, crate::own_db::Claim::Worker)
                    .await?;
                tx.commit().await?;
                Ok(Some(expired))
            })
            .await?;
        let Some(expired) = next else {
            *cursor = Cursor::default();
            return Ok(());
        };
        // The committed claim permanently closes restoration. Neither
        // queued entries nor late failures can insert into this table.
        self.retire_snapshot(&expired.name, expired.id);
        self.log_counts.lock().remove(&expired.id);
        if expired.provisioned && !self.own.retire(&expired.name, expired.id).await? {
            return Ok(());
        }
        self.cleanup(&expired, cleanup).await
    }

    /// Permanently deletes an expired Application's associated rows and
    /// private files. Each full batch commits separately. The name is
    /// released (by deleting the `applications` row) only in the last
    /// transaction, after every Version, linked row, private namespace
    /// and own-database record is gone.
    async fn cleanup(&self, expired: &Expired, cleanup: &mut Cleanup) -> Result<(), DbError> {
        self.database
            .pool()
            .run(async |client: &mut Client| {
                let tx = client.transaction().await?;
                let locked = tx
                    .query_opt(
                        "SELECT id FROM applications
                          WHERE id = $1 AND name = $2 AND retiring FOR UPDATE",
                        &[&expired.id, &expired.name.as_str()],
                    )
                    .await?;
                if locked.is_none() {
                    return Ok(());
                }
                // Commit even the last Version deletion before touching
                // files: a rollback cannot bring back a Version's receipt
                // after its repository has been removed.
                if expired.remove_versions(&tx).await? != 0 {
                    return tx.commit().await.map_err(DbError::from);
                }
                if expired.remove_static_rows(&tx).await? == Batch::Full {
                    return tx.commit().await.map_err(DbError::from);
                }
                if expired.remove_git(&tx, cleanup).await? == Batch::Full {
                    return tx.commit().await.map_err(DbError::from);
                }
                tx.execute(
                    "DELETE FROM hosted_git_store WHERE scope=$1",
                    &[&expired.id],
                )
                .await?;
                tx.execute(
                    "DELETE FROM external_git_bindings WHERE application_id=$1",
                    &[&expired.id],
                )
                .await?;
                if expired.remove_linked_rows(&tx).await? == Batch::Full {
                    return tx.commit().await.map_err(DbError::from);
                }
                if !self.remove_private_files(&tx, expired).await? {
                    return tx.commit().await.map_err(DbError::from);
                }
                if expired.provisioned {
                    // Close every remaining old role before the
                    // own-database record and the name are released.
                    self.own.close_retired_roles(&tx, expired.id).await?;
                }
                tx.execute(
                    "DELETE FROM own_databases WHERE application_id=$1",
                    &[&expired.id],
                )
                .await?;
                // Fresh post-delete snapshot: every row associated with the
                // retiring Application, including one a concurrent update
                // moved out of a selected batch, must be gone before the
                // applications row is deleted. The delete is gated on that
                // same snapshot, so a batch count alone never releases the
                // name.
                let row = tx
                    .query_one(
                        "WITH remaining AS (
                             SELECT (
                                 EXISTS (SELECT 1 FROM versions WHERE application_id = $1)
                                 OR EXISTS (SELECT 1 FROM version_static_files
                                            WHERE application_id = $1 OR application_name = $2)
                                 OR EXISTS (SELECT 1 FROM static_files
                                            WHERE application_name = $2)
                                 OR EXISTS (SELECT 1 FROM static_file_pieces
                                            WHERE application_name = $2)
                                 OR EXISTS (SELECT 1 FROM hosted_git_store WHERE scope = $1)
                                 OR EXISTS (SELECT 1 FROM hosted_git_pushes
                                            WHERE application_id = $1)
                                 OR EXISTS (SELECT 1 FROM external_git_bindings
                                            WHERE application_id = $1)
                                 OR EXISTS (SELECT 1 FROM jobs
                                            WHERE application = $2 OR application_id = $1)
                                 OR EXISTS (SELECT 1 FROM change_history
                                            WHERE application = $2)
                                 OR EXISTS (SELECT 1 FROM application_usage
                                            WHERE application = $2)
                                 OR EXISTS (SELECT 1 FROM application_sessions
                                            WHERE application = $2)
                                 OR EXISTS (SELECT 1 FROM session_codes
                                            WHERE application = $2 OR application_id = $1)
                                 OR EXISTS (SELECT 1 FROM application_entries
                                            WHERE application_id = $1)
                                 OR EXISTS (SELECT 1 FROM application_secrets
                                            WHERE application_id = $1)
                                 OR EXISTS (SELECT 1 FROM log_entries
                                            WHERE application_id = $1)
                                 OR EXISTS (SELECT 1 FROM own_databases
                                            WHERE application_id = $1)
                                 OR EXISTS (SELECT 1 FROM own_database_states
                                            WHERE application_id = $1)
                             ) AS remaining
                         ),
                         removed AS (
                             DELETE FROM applications a
                             WHERE a.id = $1 AND a.name = $2 AND a.retiring
                               AND NOT (SELECT remaining FROM remaining)
                             RETURNING a.id
                         )
                         SELECT CASE
                             WHEN (SELECT remaining FROM remaining) THEN 'remaining'
                             WHEN EXISTS (SELECT 1 FROM removed) THEN 'removed'
                             ELSE 'missing'
                         END AS state",
                        &[&expired.id, &expired.name.as_str()],
                    )
                    .await?;
                let final_state: FinalState = column(&row, "state")?;
                match final_state {
                    FinalState::Remaining => return tx.commit().await.map_err(DbError::from),
                    FinalState::Removed => {}
                    FinalState::Missing => {
                        return Err(DbError::unexpected("expired Application not deleted"));
                    }
                }
                tx.commit().await.map_err(DbError::from)
            })
            .await
    }

    /// Removes both of the expired Application's private namespaces on the
    /// file threads, bounded per turn, only through the root bound to
    /// this installation (binding a usable original root first when no
    /// binding row exists yet). A missing or different bound root, or a
    /// failed removal, leaves the Application claimed.
    async fn remove_private_files(
        &self,
        transaction: &Transaction<'_>,
        expired: &Expired,
    ) -> Result<bool, DbError> {
        self.private_root
            .remove_for_expiry(transaction, &expired.name, expired.id)
            .await
    }
}

#[derive(PartialEq, Eq)]
enum Batch {
    Full,
    Drained,
}

impl Expired {
    async fn remove_versions(&self, tx: &Transaction<'_>) -> Result<u64, DbError> {
        tx.execute(
            "DELETE FROM versions WHERE application_id = $1 AND number IN (
                    SELECT v.number FROM versions v WHERE v.application_id = $1
                    ORDER BY v.number LIMIT 32
                )",
            &[&self.id],
        )
        .await
        .map_err(DbError::from)
    }

    async fn remove_git(
        &self,
        tx: &Transaction<'_>,
        cleanup: &mut Cleanup,
    ) -> Result<Batch, DbError> {
        // A bound directory may have no pushes (discovery or a failed
        // publication). External-only and never-hosted ids need no mount.
        if let Some(row) = tx.query_opt(
            "SELECT drained FROM hosted_git_store WHERE scope=$1", &[&self.id],
        ).await? {
            let namespace = super::git_namespace(tx).await?
                .ok_or_else(|| DbError::unexpected("missing hosted Git store"))?;
            let phase = if column::<bool>(&row, "drained")? {
                Removal::Drained
            } else {
                Removal::Draining
            };
            match cleanup.remove(&namespace, self.id, phase).await
                .map_err(|_| DbError::unexpected("could not retire hosted Git repository"))? {
                Removal::Draining => return Ok(Batch::Full),
                Removal::Drained => {
                    tx.execute("UPDATE hosted_git_store SET drained=true WHERE scope=$1", &[&self.id]).await?;
                    return Ok(Batch::Full);
                }
                Removal::Gone => (),
            }
        } else if tx.query_opt(
            "SELECT 1 FROM hosted_git_pushes WHERE application_id=$1 AND external_repository IS NULL LIMIT 1",
            &[&self.id],
        ).await?.is_some() {
            return Err(DbError::unexpected("missing hosted Git ownership"));
        }
        let removed = tx
            .execute(
                "DELETE FROM hosted_git_pushes WHERE application_id=$1 AND seq IN (
                SELECT h.seq FROM hosted_git_pushes h WHERE h.application_id=$1
                ORDER BY h.seq LIMIT 256
            )",
                &[&self.id],
            )
            .await?;
        Ok(if removed == 256 {
            Batch::Full
        } else {
            Batch::Drained
        })
    }

    /// Permanently removes the retiring Application's linked rows in
    /// bounded batches. Rows keyed by an earlier quarantined name are never
    /// matched; rows keyed by its immutable id belong to this Application.
    async fn remove_linked_rows(&self, tx: &Transaction<'_>) -> Result<Batch, DbError> {
        let name = self.name.as_str();
        let id = self.id;
        for statement in [
            "DELETE FROM change_history WHERE ctid IN
                 (SELECT ctid FROM change_history WHERE application=$1 LIMIT 256)",
            "DELETE FROM application_usage WHERE ctid IN
                 (SELECT ctid FROM application_usage WHERE application=$1 LIMIT 256)",
            "DELETE FROM application_sessions WHERE ctid IN
                 (SELECT ctid FROM application_sessions WHERE application=$1 LIMIT 256)",
        ] {
            if tx.execute(statement, &[&name]).await? == 256 {
                return Ok(Batch::Full);
            }
        }
        for statement in [
            "DELETE FROM application_entries WHERE ctid IN
                 (SELECT ctid FROM application_entries WHERE application_id=$1 LIMIT 256)",
            "DELETE FROM application_secrets WHERE ctid IN
                 (SELECT ctid FROM application_secrets WHERE application_id=$1 LIMIT 256)",
            "DELETE FROM log_entries WHERE ctid IN
                 (SELECT ctid FROM log_entries WHERE application_id=$1 LIMIT 256)",
            "DELETE FROM own_database_states WHERE ctid IN
                 (SELECT ctid FROM own_database_states WHERE application_id=$1 LIMIT 256)",
        ] {
            if tx.execute(statement, &[&id]).await? == 256 {
                return Ok(Batch::Full);
            }
        }
        for statement in [
            "DELETE FROM jobs WHERE ctid IN
                 (SELECT ctid FROM jobs WHERE application=$1 OR application_id=$2 LIMIT 256)",
            "DELETE FROM session_codes WHERE ctid IN
                 (SELECT ctid FROM session_codes WHERE application=$1 OR application_id=$2 LIMIT 256)",
        ] {
            if tx.execute(statement, &[&name, &id]).await? == 256 {
                return Ok(Batch::Full);
            }
        }
        Ok(Batch::Drained)
    }

    /// Remove the retiring Application's own static rows in bounded batches.
    /// Only exact original-name rows go: quarantined `:%` rows and other
    /// Applications are untouched.
    async fn remove_static_rows(&self, tx: &Transaction<'_>) -> Result<Batch, DbError> {
        let name = self.name.as_str();
        for statement in [
            "DELETE FROM static_file_pieces WHERE ctid IN
                 (SELECT ctid FROM static_file_pieces WHERE application_name=$1 LIMIT 256)",
            "DELETE FROM static_files WHERE ctid IN
                 (SELECT ctid FROM static_files WHERE application_name=$1 LIMIT 256)",
        ] {
            if tx.execute(statement, &[&name]).await? == 256 {
                return Ok(Batch::Full);
            }
        }
        Ok(Batch::Drained)
    }
}

pub(super) fn quarantined(id: i64, name: &ApplicationName) -> String {
    format!(":{id}:{name}")
}

words! {
    /// What the final name-release statement saw.
    FinalState {
        /// An associated row of the retiring Application remained.
        Remaining => "remaining",
        /// The applications row was deleted in that same snapshot.
        Removed => "removed",
        /// Neither: the applications row was already gone and not deleted.
        Missing => "missing",
    }
}
sql_words!(FinalState, "a cleanup state the program does not know");

#[derive(Default)]
struct Cursor {
    last_id: i64,
}

struct Expired {
    id: i64,
    name: ApplicationName,
    provisioned: bool,
}

impl FromRow for Expired {
    type Error = DbError;
    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "id")?,
            name: column(row, "name")?,
            provisioned: column(row, "provisioned")?,
        })
    }
}
