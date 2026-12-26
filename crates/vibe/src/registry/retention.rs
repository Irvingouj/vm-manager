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
                // Jobs limit. Quarantine their oldest unoccupied results.
                tx.execute(
                    "WITH cancelled AS (
                        UPDATE jobs SET state=$2, ended_at=clock_timestamp(),
                            next_at=NULL, check_after=NULL, retry=false, reason=NULL, revision=revision+1,
                            tool_digest=NULL, session_id=NULL, stand_in_groups=NULL, payload_json=NULL
                         WHERE application=$1 AND ended_at IS NULL RETURNING user_id
                    ), counts AS (
                        SELECT c.user_id, count(*) AS added FROM cancelled c GROUP BY c.user_id
                    )
                    UPDATE jobs SET application=$3 WHERE seq IN (
                        SELECT old.seq FROM counts c CROSS JOIN LATERAL (
                            SELECT j.seq, j.lease FROM jobs j WHERE j.application=$1 AND j.user_id=c.user_id
                              AND j.ended_at IS NOT NULL
                            ORDER BY (j.lease IS NOT NULL) DESC, j.ended_at DESC, j.seq DESC
                            OFFSET greatest(0, 100-c.added)
                        ) old WHERE old.lease IS NULL
                    )",
                    &[&name.as_str(), &State::Cancelled, &quarantined(writer.id(), name)],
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
        self.quarantine(&expired, cleanup).await
    }

    /// Keep linked records under a spelling no Application can have. Each
    /// full batch commits separately. The name is released only in the last
    /// transaction, after the database and the last Version are gone.
    async fn quarantine(&self, expired: &Expired, cleanup: &mut Cleanup) -> Result<(), DbError> {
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
                let retired = quarantined(expired.id, &expired.name);
                if expired.move_linked_rows(&tx, &retired).await? == Batch::Full {
                    return tx.commit().await.map_err(DbError::from);
                }
                let released = expired.release_if_empty(&tx, &retired).await?;
                if released && expired.provisioned {
                    // The rename becomes visible only when every remaining
                    // role is closed. A failed ALTER rolls it all back.
                    self.own.close_retired_roles(&tx, expired.id).await?;
                }
                tx.commit().await.map_err(DbError::from)
            })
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

    async fn move_linked_rows(
        &self,
        tx: &Transaction<'_>,
        retired: &str,
    ) -> Result<Batch, DbError> {
        let name = self.name.as_str();
        for statement in [
            "UPDATE jobs SET application=$2 WHERE ctid IN
                 (SELECT ctid FROM jobs WHERE application=$1 LIMIT 256)",
            "UPDATE change_history SET application=$2 WHERE ctid IN
                 (SELECT ctid FROM change_history WHERE application=$1 LIMIT 256)",
            "UPDATE application_usage SET application=$2 WHERE ctid IN
                 (SELECT ctid FROM application_usage WHERE application=$1 LIMIT 256)",
            "UPDATE application_sessions SET application=$2 WHERE ctid IN
                 (SELECT ctid FROM application_sessions WHERE application=$1 LIMIT 256)",
            "UPDATE session_codes SET application=$2 WHERE ctid IN
                 (SELECT ctid FROM session_codes WHERE application=$1 LIMIT 256)",
        ] {
            if tx.execute(statement, &[&name, &retired]).await? == 256 {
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

    async fn release_if_empty(&self, tx: &Transaction<'_>, retired: &str) -> Result<bool, DbError> {
        // A concurrent lease settlement can replace a selected tuple.
        // Check the post-write snapshot before allowing reuse, even
        // when every batch reported fewer rows than its limit.
        let released = tx
            .execute(
                "UPDATE applications a SET name=$2 WHERE a.id=$1
                   AND NOT EXISTS (SELECT FROM versions v WHERE v.application_id=a.id)
                   AND NOT EXISTS (SELECT FROM hosted_git_pushes g WHERE g.application_id=a.id)
                   AND NOT EXISTS (SELECT FROM jobs j WHERE j.application=a.name)
                   AND NOT EXISTS (SELECT FROM change_history h WHERE h.application=a.name)
                   AND NOT EXISTS (SELECT FROM application_usage u WHERE u.application=a.name)
                   AND NOT EXISTS (SELECT FROM application_sessions s WHERE s.application=a.name)
                   AND NOT EXISTS (SELECT FROM session_codes c WHERE c.application=a.name)
                   AND NOT EXISTS (SELECT FROM static_file_pieces p WHERE p.application_name=a.name)
                   AND NOT EXISTS (SELECT FROM static_files f WHERE f.application_name=a.name)",
                &[&self.id, &retired],
            )
            .await?;
        Ok(released == 1)
    }
}

pub(super) fn quarantined(id: i64, name: &ApplicationName) -> String {
    format!(":{id}:{name}")
}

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
