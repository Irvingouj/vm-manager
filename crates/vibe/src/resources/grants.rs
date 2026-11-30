use std::sync::Arc;

use authz::AccessLevel;
use tokio_postgres::Client;

use crate::log;
use crate::platform_db::{Count, DbError, FromRow, rfc3339};

use super::read_back::ReadBack;
use super::resource::{GrantUnsettled, Granted, Resource};
use super::{
    GrantChange, GrantWritten, MAX_GRANTS, READ_BACK_WAIT, Resources, StoredLevel, WRITE_ROW_WAIT,
    WRITE_TURN_WAIT, WrittenGrant,
};
use super::{Group, ResourceName};

/// A row of one column `revision` (the next of `grant_revisions`).
struct Revision(i64);

impl FromRow for Revision {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        crate::platform_db::column(row, "revision").map(Self)
    }
}

/// A row of one column `granted_at` (RFC 3339, UTC).
struct GrantedAt(String);

impl FromRow for GrantedAt {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        crate::platform_db::column(row, "granted_at").map(Self)
    }
}

impl Resources {
    /// Sets `group`'s Grant on `resource` to `level` for the local run,
    /// whose Grants come from `vibe.dev.json` rather than a Platform
    /// administrator's request. Takes the Resource's write turn first, as a
    /// write of a Grant does; the installation's API takes it itself and
    /// calls [`Resources::set_grant`].
    pub async fn grant(
        &self,
        resource: &ResourceName,
        group: &Group,
        level: AccessLevel,
    ) -> Result<GrantWritten, DbError> {
        let Some(found) = self.get(resource.as_str()) else {
            return Ok(GrantWritten::NoSuchResource);
        };
        let Some(_turn) = found.writing(WRITE_TURN_WAIT).await else {
            return Ok(GrantWritten::Unknown);
        };
        if !found.grants_known() {
            match self
                .read_back_locked(&found, tokio::time::Instant::now() + READ_BACK_WAIT)
                .await
            {
                ReadBack::Known => {}
                ReadBack::Removed => return Ok(GrantWritten::NoSuchResource),
                ReadBack::Unknown => return Ok(GrantWritten::Unknown),
            }
        }
        self.set_grant(&found, group, level, None).await
    }

    /// Sets `group`'s Grant on `resource` to `level` as `by`, in the
    /// database and then in memory, before this returns. The caller holds
    /// the Resource's write turn and knows its Grants (the API checks both,
    /// as for every write of a Resource). One transaction: the Resource's
    /// row lock first (`FOR NO KEY UPDATE`, held until the commit is done),
    /// then the Grant read for `was`, its revision, who set it and when, and
    /// the Resource's counter. When its answer is lost the Resource's Grants
    /// are forgotten at once, and `grant-unsettled` says who asked.
    pub async fn set_grant(
        &self,
        resource: &Resource,
        group: &Group,
        level: AccessLevel,
        by: Option<&str>,
    ) -> Result<GrantWritten, DbError> {
        let access = level.word();
        // Armed before the statement is sent: a future given up, or an
        // answer lost, forgets what memory knows of the Resource and writes
        // the record of who asked.
        let mut unsettled = GrantUnsettled::new(self, resource, group, "set", Some(access), by);
        let written = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                // From the first statement on, an answer lost leaves the
                // outcome unknown.
                unsettled.arm();
                let locked = transaction
                    .query_opt(
                        "SELECT grants_revision FROM resources
                          WHERE id = $1 AND name = $2 FOR NO KEY UPDATE",
                        &[&resource.id, &resource.name.as_str()],
                    )
                    .await?;
                if locked.is_none() {
                    return Ok(WrittenGrant::NoSuchResource);
                }
                let was: Option<AccessLevel> = transaction
                    .query_opt(
                        "SELECT access FROM grants
                          WHERE resource_id = $1 AND group_name = $2",
                        &[&resource.id, &group.as_str()],
                    )
                    .await?
                    .map(|row| StoredLevel::from_row(&row))
                    .transpose()?
                    .map(|stored| stored.0);
                if was == Some(level) {
                    // The same level again writes nothing: no row, no
                    // counter, no record.
                    transaction.commit().await?;
                    return Ok(WrittenGrant::Unchanged { was });
                }
                if was.is_none() {
                    // Under the row's lock every write of this Resource's
                    // Grants takes its turn, so the count is exact: no two
                    // new Groups can both find room at 1,000.
                    let counted = transaction
                        .query_one(
                            "SELECT count(*) AS count FROM grants WHERE resource_id = $1",
                            &[&resource.id],
                        )
                        .await?;
                    let Count(count) = Count::from_row(&counted)?;
                    if usize::try_from(count).unwrap_or(usize::MAX) >= MAX_GRANTS {
                        transaction.commit().await?;
                        return Ok(WrittenGrant::TooMany);
                    }
                }
                let next = transaction
                    .query_one("SELECT nextval('grant_revisions') AS revision", &[])
                    .await?;
                let Revision(revision) = Revision::from_row(&next)?;
                let row = transaction
                    .query_one(
                        concat!(
                            "INSERT INTO grants
                                 (resource_id, group_name, access, revision, granted_by, granted_at)
                             VALUES ($1, $2, $3, $4, $5, now())
                             ON CONFLICT (resource_id, group_name) DO UPDATE
                             SET access = EXCLUDED.access, revision = EXCLUDED.revision,
                                 granted_by = EXCLUDED.granted_by,
                                 granted_at = EXCLUDED.granted_at
                             RETURNING ",
                            rfc3339!("granted_at"),
                            " AS granted_at"
                        ),
                        &[&resource.id, &group.as_str(), &access, &revision, &by],
                    )
                    .await?;
                let GrantedAt(granted_at) = GrantedAt::from_row(&row)?;
                transaction
                    .execute(
                        "UPDATE resources SET grants_revision = $2 WHERE id = $1",
                        &[&resource.id, &revision],
                    )
                    .await?;
                transaction.commit().await?;
                Ok(WrittenGrant::Changed {
                    was,
                    revision,
                    granted_at,
                })
            })
            .await;
        match written {
            Ok(WrittenGrant::Changed {
                was,
                revision,
                granted_at,
            }) => {
                // Certain from here: nothing may write `grant-unsettled`.
                unsettled.settled();
                resource.install(
                    group,
                    Granted {
                        level,
                        revision,
                        granted_by: by.map(Arc::from),
                        granted_at: Some(Arc::from(granted_at)),
                    },
                    revision,
                );
                log::report(&GrantSet {
                    resource: resource.name.as_str(),
                    group: group.as_str(),
                    access,
                    was: was.map(AccessLevel::word),
                    by,
                });
                Ok(GrantWritten::Written(GrantChange { changed: true, was }))
            }
            Ok(WrittenGrant::Unchanged { was }) => {
                unsettled.settled();
                Ok(GrantWritten::Written(GrantChange {
                    changed: false,
                    was,
                }))
            }
            Ok(WrittenGrant::TooMany) => {
                unsettled.settled();
                Ok(GrantWritten::TooMany)
            }
            Ok(WrittenGrant::NoSuchResource) => {
                // Certain: the row is not there. Memory lets it go, and the
                // guard is disarmed (nothing is unknown).
                unsettled.settled();
                self.forget_removed(resource);
                Ok(GrantWritten::NoSuchResource)
            }
            Ok(WrittenGrant::Revoked { .. }) => Err(DbError::unexpected(
                "a setting's answer is not what a revoke writes",
            )),
            // Its guard forgets what memory knows: nothing is read now,
            // which could be earlier than a commit on its way.
            Err(error) => Err(error),
        }
    }

    /// Revokes `group`'s Grant on `resource` as `by`, in the database and
    /// then in memory. The caller holds the Resource's write turn and knows
    /// its Grants. One transaction: the Resource's row lock first, then the
    /// Grant read and deleted, the Resource's counter raised (a revoke
    /// raises it too, so a reading is taken after the Grant written last is
    /// gone), and the record when something changed.
    pub async fn revoke_grant(
        &self,
        resource: &Resource,
        group: &Group,
        by: Option<&str>,
    ) -> Result<GrantWritten, DbError> {
        let mut unsettled = GrantUnsettled::new(self, resource, group, "revoke", None, by);
        let written = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                // From the first statement on, an answer lost leaves the
                // outcome unknown.
                unsettled.arm();
                let locked = transaction
                    .query_opt(
                        "SELECT grants_revision FROM resources
                          WHERE id = $1 AND name = $2 FOR NO KEY UPDATE",
                        &[&resource.id, &resource.name.as_str()],
                    )
                    .await?;
                if locked.is_none() {
                    return Ok(WrittenGrant::NoSuchResource);
                }
                let removed = transaction
                    .query_opt(
                        "DELETE FROM grants
                          WHERE resource_id = $1 AND group_name = $2
                          RETURNING access",
                        &[&resource.id, &group.as_str()],
                    )
                    .await?;
                let Some(row) = removed else {
                    // A Group that held none: nothing written, no counter,
                    // no record.
                    transaction.commit().await?;
                    return Ok(WrittenGrant::Revoked {
                        was: None,
                        revision: 0,
                    });
                };
                let was = StoredLevel::from_row(&row)?.0;
                let next = transaction
                    .query_one("SELECT nextval('grant_revisions') AS revision", &[])
                    .await?;
                let Revision(revision) = Revision::from_row(&next)?;
                transaction
                    .execute(
                        "UPDATE resources SET grants_revision = $2 WHERE id = $1",
                        &[&resource.id, &revision],
                    )
                    .await?;
                transaction.commit().await?;
                Ok(WrittenGrant::Revoked {
                    was: Some(was),
                    revision,
                })
            })
            .await;
        match written {
            Ok(WrittenGrant::Revoked { was, revision }) => {
                unsettled.settled();
                match was {
                    Some(was) => {
                        resource.uninstall(group, revision);
                        log::report(&GrantRevoked {
                            resource: resource.name.as_str(),
                            group: group.as_str(),
                            was: was.word(),
                            by,
                        });
                        Ok(GrantWritten::Written(GrantChange {
                            changed: true,
                            was: Some(was),
                        }))
                    }
                    None => Ok(GrantWritten::Written(GrantChange {
                        changed: false,
                        was: None,
                    })),
                }
            }
            Ok(WrittenGrant::NoSuchResource) => {
                unsettled.settled();
                self.forget_removed(resource);
                Ok(GrantWritten::NoSuchResource)
            }
            Ok(
                WrittenGrant::Changed { .. }
                | WrittenGrant::Unchanged { .. }
                | WrittenGrant::TooMany,
            ) => Err(DbError::unexpected(
                "a revoke's answer is not what a revoke writes",
            )),
            Err(error) => Err(error),
        }
    }

    /// One write of a Grant from a Platform administrator's request: the
    /// Resource's write turn, then the check that the program knows its
    /// Grants (read back under the turn), then the write within the
    /// platform database's 10 seconds. `level` `Some` sets or changes it,
    /// `None` revokes it. The API and the Dashboard both call this, so a
    /// check or a record is in neither alone (blackbox/CONTRACT.md, "The
    /// Dashboard for Platform administrators": each form changes what the
    /// API changes).
    pub async fn write_grant(
        &self,
        resource: &Resource,
        group: &Group,
        level: Option<AccessLevel>,
        by: &str,
    ) -> Result<GrantWritten, DbError> {
        let Some(_turn) = resource.writing(WRITE_TURN_WAIT).await else {
            return Ok(GrantWritten::Busy);
        };
        if !resource.grants_known() {
            match self
                .read_back_locked(resource, tokio::time::Instant::now() + READ_BACK_WAIT)
                .await
            {
                ReadBack::Known => {}
                ReadBack::Removed => return Ok(GrantWritten::NoSuchResource),
                ReadBack::Unknown => return Ok(GrantWritten::Unknown),
            }
        }
        let write = async {
            match level {
                Some(level) => self.set_grant(resource, group, level, Some(by)).await,
                None => self.revoke_grant(resource, group, Some(by)).await,
            }
        };
        match tokio::time::timeout(WRITE_ROW_WAIT, write).await {
            Ok(written) => written,
            Err(_) => Err(DbError::timed_out("the write of the Grant", WRITE_ROW_WAIT)),
        }
    }
}

log::record_type! {
    /// A Group was granted access to a Resource.
    GrantSet<'a> = "grant-set", Info {
        resource: &'a str,
        group: &'a str,
        access: &'a str,
        was: Option<&'static str>,
        by: Option<&'a str>,
    }
}

log::record_type! {
    /// A Group's access to a Resource was revoked.
    GrantRevoked<'a> = "grant-revoked", Info {
        resource: &'a str,
        group: &'a str,
        was: &'static str,
        by: Option<&'a str>,
    }
}
