use std::sync::Arc;

use crate::platform_db::Client;
use authz::AccessLevel;

use crate::administrators::Approval;
use crate::calendar::Timestamp;
use crate::log;
use crate::platform_db::{Count, DbError, FromRow, column};
use crate::who::{
    Asked, EntryKind, HolderView, Named, Resolved, resolved_to_add, resolved_to_remove,
    unknown_group,
};

use super::read_back::ReadBack;
use super::resource::{GrantUnsettled, Granted, Install, Resource};
use super::{
    GrantChange, GrantWritten, MAX_GRANTS, Resources, StoredLevel, WRITE_ROW_WAIT, WRITE_TURN_WAIT,
    WrittenGrant, read_back_deadline,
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

/// A row of one column `granted_at`.
struct GrantedAt(Timestamp);

impl FromRow for GrantedAt {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        crate::platform_db::column(row, "granted_at").map(Self)
    }
}

/// The Grant a holder holds already: its name as kept (an address as it
/// was first given) and its level.
struct Existing {
    name: String,
    level: AccessLevel,
}

impl FromRow for Existing {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            name: column(row, "name")?,
            level: StoredLevel::from_row(row)?.0,
        })
    }
}

/// The Grant `holder` holds on the Resource `resource`, read in the
/// write's transaction: an address letter case ignored (by the index
/// `grants_pending`), any other by the primary key.
/// The holder as its entry is kept: an address keeps the letter case it
/// was first given in (`existing`, the entry found), whatever case it is
/// given in again.
fn as_kept(existing: Option<Existing>, holder: Named) -> Named {
    match (existing, holder) {
        (Some(kept), Named::Pending(_)) => Named::of_stored(EntryKind::Email, kept.name),
        (_, holder) => holder,
    }
}

async fn existing<C: crate::platform_db::Prepared>(
    client: &C,
    resource: i64,
    holder: &Named,
) -> Result<Option<Existing>, DbError> {
    let row = if holder.is_pending() {
        client
            .query_opt(
                "SELECT name, access FROM grants
                  WHERE resource_id = $1 AND kind = 'email' AND lower(name) = lower($2)",
                &[&resource, &holder.stored_name()],
            )
            .await?
    } else {
        client
            .query_opt(
                "SELECT name, access FROM grants
                  WHERE resource_id = $1 AND kind = $2 AND name = $3",
                &[&resource, &holder.stored_kind(), &holder.stored_name()],
            )
            .await?
    };
    row.map(|row| Existing::from_row(&row)).transpose()
}

/// Every level applies to a database. Storage has only read and write.
pub(crate) struct GrantLevel<'a> {
    resource: &'a Resource,
    level: AccessLevel,
}

pub(crate) enum Confirmation<'a> {
    Ready(Confirmed<'a>),
    Needed,
    Wrong,
}

/// A setting of a Grant for the checked Resource, holder and level.
/// Only the exact name confirms write access for everyone.
///
/// One Grant command can consume the confirmation.
///
/// ```
/// use vibe::resources::Confirmed;
/// fn consume(_: Confirmed) {}
/// fn once(proof: Confirmed) {
///     consume(proof);
/// }
/// ```
///
/// A second command cannot reuse it.
///
/// ```compile_fail,E0382
/// use vibe::resources::Confirmed;
/// fn consume(_: Confirmed) {}
/// fn once(proof: Confirmed) {
///     consume(proof);
///     consume(proof);
/// }
/// ```
pub struct Confirmed<'a> {
    target: GrantLevel<'a>,
    asked: Asked,
}

pub(crate) fn needs_confirmation(asked: &Asked, level: AccessLevel) -> bool {
    matches!(asked, Asked::Entry(Named::Everyone)) && level == AccessLevel::Write
}

impl<'a> GrantLevel<'a> {
    pub(crate) fn new(resource: &'a Resource, level: AccessLevel) -> Option<Self> {
        super::level_allowed(resource.kind, level).then_some(Self { resource, level })
    }

    pub(crate) fn confirm(self, asked: Asked, typed: Option<&str>) -> Confirmation<'a> {
        if needs_confirmation(&asked, self.level) {
            match typed {
                None => return Confirmation::Needed,
                Some(value) if value != self.resource.name.as_str() => return Confirmation::Wrong,
                Some(_) => {}
            }
        }
        Confirmation::Ready(Confirmed {
            target: self,
            asked,
        })
    }
}

impl Confirmed<'_> {
    pub fn level(&self) -> AccessLevel {
        self.target.level
    }
}

/// Each command owns the holder and borrows exactly one Resource.
pub(crate) enum GrantWrite<'a> {
    Set(Confirmed<'a>),
    Revoke {
        resource: &'a Resource,
        asked: Asked,
    },
}

pub(crate) enum LocalGrant {
    Missing,
    WrongKind,
    Decided,
}

impl super::StandIns<'_> {
    /// Resolve the name within this project. Neither a Resource nor a
    /// previously checked level from another store can be supplied.
    pub(crate) async fn grant_local(
        &self,
        name: &ResourceName,
        level: AccessLevel,
        group: &Group,
    ) -> Result<LocalGrant, DbError> {
        let Some(resource) = self.0.get(name.as_str()) else {
            return Ok(LocalGrant::Missing);
        };
        let Some(target) = GrantLevel::new(&resource, level) else {
            return Ok(LocalGrant::WrongKind);
        };
        let Some(_turn) = resource.writing(WRITE_TURN_WAIT).await else {
            return Ok(LocalGrant::Decided);
        };
        if !resource.grants_known() {
            match self
                .0
                .read_back_locked(&resource, read_back_deadline())
                .await
            {
                ReadBack::Known => {}
                ReadBack::Removed => return Ok(LocalGrant::Missing),
                ReadBack::Unknown => return Ok(LocalGrant::Decided),
            }
        }
        // The write consumes the holder. The local configuration still owns the Group.
        // As before, only database errors abort bring-up. A refused write
        // (for instance at the Grant limit) leaves the Group without access.
        self.0
            .set_grant(
                Confirmed {
                    target,
                    asked: Asked::Entry(Named::Group(group.clone())),
                },
                None,
            )
            .await?;
        Ok(LocalGrant::Decided)
    }
}

impl Resources {
    /// Consume the checked target and holder under the Resource's turn.
    /// A platform Group is checked before the Resource row lock, matching
    /// Group removal. Resolve an address and read the previous Grant in
    /// the same transaction. A lost answer forgets the Resource's Grants
    /// and records who asked in `grant-unsettled`.
    async fn set_grant(
        &self,
        command: Confirmed<'_>,
        administrator: Option<&Approval>,
    ) -> Result<GrantWritten, DbError> {
        let Confirmed {
            target: GrantLevel { resource, level },
            asked,
        } = command;
        let by = administrator.map(|approval| approval.actor().as_str());
        let confirmed = needs_confirmation(&asked, level);
        let access = level.word();
        let named = asked.named();
        // Armed before the statement is sent: a future given up, or an
        // answer lost, forgets what memory knows of the Resource and writes
        // the record of who asked.
        let mut unsettled = GrantUnsettled::new(self, resource, &named, "set", Some(level), by);
        let written = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                // From the first statement on, an answer lost leaves the
                // outcome unknown.
                unsettled.arm();
                // A Group of the platform named is there and stays there
                // until this commits: asked before the Resource's lock, as
                // a removal of the Group takes the Group's row first.
                let unknown = match &asked {
                    Asked::Entry(named) => {
                        unknown_group(&transaction, std::iter::once(named)).await?
                    }
                    Asked::Email(_) => None,
                };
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
                if let Some(unknown) = unknown {
                    transaction.commit().await?;
                    return Ok(WrittenGrant::UnknownGroup(unknown));
                }
                let holder = match resolved_to_add(&transaction, asked).await? {
                    Resolved::Named(holder) => holder,
                    Resolved::Ambiguous(email) => {
                        transaction.commit().await?;
                        return Ok(WrittenGrant::AmbiguousEmail(email));
                    }
                    Resolved::NotAnAddress => {
                        return Err(DbError::unexpected("an address no reader lets through"));
                    }
                };
                let existing = existing(&transaction, resource.id, &holder).await?;
                let was = existing.as_ref().map(|e| e.level);
                if was == Some(level) {
                    // The same level again writes nothing: no row, no
                    // counter, no record.
                    transaction.commit().await?;
                    return Ok(WrittenGrant::Unchanged {
                        was,
                        holder: as_kept(existing, holder),
                    });
                }
                if existing.is_none() {
                    // Under the row's lock every write of this Resource's
                    // Grants takes its turn, so the count is exact: no two
                    // new holders can both find room at 1,000.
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
                let holder = as_kept(existing, holder);
                let row = transaction
                    .query_one(
                        "INSERT INTO grants
                                 (resource_id, kind, name, access, revision, granted_by, granted_at)
                             VALUES ($1, $2, $3, $4, $5, $6, now())
                             ON CONFLICT (resource_id, kind, name) DO UPDATE
                             SET access = EXCLUDED.access, revision = EXCLUDED.revision,
                                 granted_by = EXCLUDED.granted_by,
                                 granted_at = EXCLUDED.granted_at
                             RETURNING granted_at",
                        &[
                            &resource.id,
                            &holder.stored_kind(),
                            &holder.stored_name(),
                            &access,
                            &revision,
                            &by,
                        ],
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
                    holder,
                })
            })
            .await;
        match written {
            Ok(WrittenGrant::Changed {
                was,
                revision,
                granted_at,
                holder,
            }) => {
                // Certain from here: nothing may write `grant-unsettled`.
                unsettled.settled();
                let installed = resource.install(
                    &holder,
                    Granted {
                        level,
                        revision,
                        granted_by: by.map(Arc::from),
                        granted_at: Some(granted_at),
                    },
                    revision,
                );
                if installed == Install::Overtaken {
                    self.write_failed(resource);
                }
                log::report(&GrantSet {
                    resource: &resource.name,
                    holder: HolderView::bare(&holder),
                    access: level,
                    was,
                    by,
                    confirmed: confirmed.then_some(true),
                });
                Ok(GrantWritten::Written(GrantChange {
                    changed: true,
                    was,
                    holder,
                }))
            }
            Ok(WrittenGrant::Unchanged { was, holder }) => {
                unsettled.settled();
                Ok(GrantWritten::Written(GrantChange {
                    changed: false,
                    was,
                    holder,
                }))
            }
            Ok(WrittenGrant::TooMany) => {
                unsettled.settled();
                Ok(GrantWritten::TooMany)
            }
            Ok(WrittenGrant::AmbiguousEmail(email)) => {
                unsettled.settled();
                Ok(GrantWritten::AmbiguousEmail(email))
            }
            Ok(WrittenGrant::UnknownGroup(named)) => {
                unsettled.settled();
                Ok(GrantWritten::UnknownGroup(named))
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

    /// Revokes the Grant of the holder `asked` names on `resource`
    /// (an address: the person known by it, else the pending Grant of it),
    /// in the database and then in memory. The caller holds the Resource's
    /// write turn and knows its Grants. One transaction: the Resource's row
    /// lock first, then the Grant read and deleted, the Resource's counter
    /// raised (a revoke raises it too, so a reading is taken after the
    /// Grant written last is gone), and the record when something changed.
    async fn revoke_grant(
        &self,
        resource: &Resource,
        asked: Asked,
        administrator: &Approval,
    ) -> Result<GrantWritten, DbError> {
        let by = Some(administrator.actor().as_str());
        let named = asked.named();
        let mut unsettled = GrantUnsettled::new(self, resource, &named, "revoke", None, by);
        let written = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                // From the first statement on, an answer lost leaves the
                // outcome unknown.
                unsettled.arm();
                // A Group of the platform that does not exist is refused, as
                // wherever an entry is taken: asked before the Resource's
                // lock, as for a setting.
                let unknown = match &asked {
                    Asked::Entry(named) => {
                        unknown_group(&transaction, std::iter::once(named)).await?
                    }
                    Asked::Email(_) => None,
                };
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
                if let Some(unknown) = unknown {
                    transaction.commit().await?;
                    return Ok(WrittenGrant::UnknownGroup(unknown));
                }
                let holder = match resolved_to_remove(&transaction, asked).await? {
                    Resolved::Named(holder) => holder,
                    Resolved::Ambiguous(email) => {
                        transaction.commit().await?;
                        return Ok(WrittenGrant::AmbiguousEmail(email));
                    }
                    Resolved::NotAnAddress => {
                        return Err(DbError::unexpected("an address no reader lets through"));
                    }
                };
                let Some(existing) = existing(&transaction, resource.id, &holder).await? else {
                    // A holder that held none: nothing written, no counter,
                    // no record.
                    transaction.commit().await?;
                    return Ok(WrittenGrant::Revoked {
                        was: None,
                        revision: 0,
                        holder,
                    });
                };
                let holder = match holder {
                    Named::Pending(_) => Named::of_stored(EntryKind::Email, existing.name),
                    holder => holder,
                };
                transaction
                    .execute(
                        "DELETE FROM grants WHERE resource_id = $1 AND kind = $2 AND name = $3",
                        &[&resource.id, &holder.stored_kind(), &holder.stored_name()],
                    )
                    .await?;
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
                    was: Some(existing.level),
                    revision,
                    holder,
                })
            })
            .await;
        match written {
            Ok(WrittenGrant::Revoked {
                was,
                revision,
                holder,
            }) => {
                unsettled.settled();
                match was {
                    Some(was) => {
                        resource.uninstall(&holder, revision);
                        log::report(&GrantRevoked {
                            resource: &resource.name,
                            holder: HolderView::bare(&holder),
                            was,
                            by,
                        });
                        Ok(GrantWritten::Written(GrantChange {
                            changed: true,
                            was: Some(was),
                            holder,
                        }))
                    }
                    None => Ok(GrantWritten::Written(GrantChange {
                        changed: false,
                        was: None,
                        holder,
                    })),
                }
            }
            Ok(WrittenGrant::AmbiguousEmail(email)) => {
                unsettled.settled();
                Ok(GrantWritten::AmbiguousEmail(email))
            }
            Ok(WrittenGrant::NoSuchResource) => {
                unsettled.settled();
                self.forget_removed(resource);
                Ok(GrantWritten::NoSuchResource)
            }
            Ok(WrittenGrant::UnknownGroup(named)) => {
                // Nothing written.
                unsettled.settled();
                Ok(GrantWritten::UnknownGroup(named))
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

    /// Both gates supply the administrator who passed the standing check.
    /// Take the Resource's turn, read back unknown Grants under it, then
    /// run the command within the platform database's ten-second bound.
    pub(crate) async fn write_grant(
        &self,
        administrator: &Approval,
        write: GrantWrite<'_>,
    ) -> Result<GrantWritten, DbError> {
        let resource = match &write {
            GrantWrite::Set(confirmed) => confirmed.target.resource,
            GrantWrite::Revoke { resource, .. } => *resource,
        };
        let Some(_turn) = resource.writing(WRITE_TURN_WAIT).await else {
            return Ok(GrantWritten::Busy);
        };
        if !resource.grants_known() {
            match self.read_back_locked(resource, read_back_deadline()).await {
                ReadBack::Known => {}
                ReadBack::Removed => return Ok(GrantWritten::NoSuchResource),
                ReadBack::Unknown => return Ok(GrantWritten::Unknown),
            }
        }
        let write = async {
            match write {
                GrantWrite::Set(confirmed) => self.set_grant(confirmed, Some(administrator)).await,
                GrantWrite::Revoke { resource, asked } => {
                    self.revoke_grant(resource, asked, administrator).await
                }
            }
        };
        match tokio::time::timeout(WRITE_ROW_WAIT, write).await {
            Ok(written) => written,
            Err(_) => Err(DbError::timed_out("the write of the Grant", WRITE_ROW_WAIT)),
        }
    }

    /// Puts into memory what a binding at a sign-in committed (crate::who):
    /// on each Resource, the pending Grant of the address is gone and the
    /// person holds what the binding left them, at its revision.
    pub fn bound(&self, person: &crate::user::UserId, grants: &[crate::who::GrantBound]) {
        for grant in grants {
            let Some(resource) = self.by_id(grant.resource_id) else {
                continue;
            };
            resource.uninstall(
                &Named::of_stored(EntryKind::Email, grant.address.clone()),
                grant.revision,
            );
            let installed = resource.install(
                &Named::User(person.clone()),
                Granted {
                    level: grant.level,
                    revision: grant.revision,
                    granted_by: grant.granted_by.as_deref().map(Arc::from),
                    granted_at: grant.granted_at,
                },
                grant.revision,
            );
            // A set of the person's own Grant at a later revision reached
            // memory first: read the Resource back.
            if installed == Install::Overtaken {
                self.write_failed(&resource);
            }
        }
    }

    /// A binding whose commit's answer was lost: what it bound may be in
    /// the database or not, so each Resource it was binding on is
    /// forgotten at once and read back (as for any write of a Grant whose
    /// answer is lost); memory never holds a binding the database may not
    /// have.
    pub fn binding_lost(&self, grants: &[crate::who::GrantBound]) {
        for grant in grants {
            if let Some(resource) = self.by_id(grant.resource_id) {
                self.write_failed(&resource);
            }
        }
    }
}

/// A Grant taken away by the removal of the Group of the platform that held
/// it (crate::groups): its Resource and the Resource's counter after.
#[derive(Debug)]
pub struct GrantGone {
    pub resource_id: i64,
    pub revision: i64,
}

impl Resources {
    /// Puts into memory what the removal of a Group of the platform
    /// committed: on each Resource, `holder`'s Grant is gone, at its
    /// revision, as a revoke's is.
    pub fn holder_removed(&self, holder: &Named, gone: &[GrantGone]) {
        for grant in gone {
            if let Some(resource) = self.by_id(grant.resource_id) {
                resource.uninstall(holder, grant.revision);
            }
        }
    }

    /// A removal whose answer was lost: each Resource it was taking a Grant
    /// from is forgotten at once and read back, as for any write of a
    /// Grant whose answer is lost.
    pub fn removal_lost(&self, resource_ids: &[i64]) {
        for id in resource_ids {
            if let Some(resource) = self.by_id(*id) {
                self.write_failed(&resource);
            }
        }
    }
}

/// A holder was granted access to a Resource. Its level is `info`, and
/// `warn` for `write` to everyone confirmed by a person (blackbox/
/// CONTRACT.md, "A Grant is given to a person, a Group or everyone": "On
/// the platform's API").
#[derive(serde::Serialize)]
pub(crate) struct GrantSet<'a> {
    pub(crate) resource: &'a ResourceName,
    #[serde(flatten)]
    pub(crate) holder: HolderView<'a>,
    pub(crate) access: AccessLevel,
    pub(crate) was: Option<AccessLevel>,
    pub(crate) by: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) confirmed: Option<bool>,
}

impl log::Record for GrantSet<'_> {
    const EVENT: &'static str = "grant-set";
    const LEVEL: log::Severity = log::Severity::Info;

    fn level(&self) -> log::Severity {
        if self.confirmed == Some(true) {
            log::Severity::Warn
        } else {
            Self::LEVEL
        }
    }
}

log::record_type! {
    /// A holder's access to a Resource was revoked.
    GrantRevoked<'a> = "grant-revoked", Info {
        resource: &'a ResourceName,
        #[serde(flatten)]
        holder: HolderView<'a>,
        was: AccessLevel,
        by: Option<&'a str>,
    }
}
