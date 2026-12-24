//! The last Contributor check for writes to an existing Application.
//! The statement waiting for a row lock can see lists and Versions from
//! before the wait. Read them only in a new statement under the lock.

use tokio_postgres::Row;

use super::rows::{number_of, recorded_of};
use super::{ApplicationName, Registry, Standing};
use crate::own_db::{Migration, Recorded, continues};
use crate::platform_db::{DbError, FromRow, Transaction, column};
use crate::user::User;

struct Locked {
    private: super::types::PrivateFiles,
    id: i64,
    serving: Option<u64>,
}

impl FromRow for Locked {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "id")?,
            private: super::types::PrivateFiles::from_row(row)?,
            serving: column::<Option<i32>>(row, "serving_version")?
                .map(number_of)
                .transpose()?,
        })
    }
}

/// The proof owns the transaction holding this Application's lock. A
/// caller can read the bound identity but cannot construct a proof.
pub(super) struct Contributor<'a, 'db> {
    locked: Locked,
    user: &'a User,
    name: &'a ApplicationName,
    transaction: Transaction<'db>,
}

impl<'a, 'db> Contributor<'a, 'db> {
    pub(super) fn private_files(&self) -> super::types::PrivateFiles {
        self.locked.private
    }

    pub(super) fn id(&self) -> i64 {
        self.locked.id
    }

    pub(super) fn serving(&self) -> Option<u64> {
        self.locked.serving
    }

    pub(super) fn actor(&self) -> &'a str {
        self.user.id.as_str()
    }

    pub(super) fn name(&self) -> &'a ApplicationName {
        self.name
    }

    pub(super) fn transaction(&self) -> &Transaction<'db> {
        &self.transaction
    }

    pub(super) fn into_transaction(self) -> Transaction<'db> {
        self.transaction
    }
}

/// Why the User cannot edit this Application, either at admission or
/// when the registry checks again under the write lock.
#[derive(Clone, Copy, Debug)]
pub enum Denied {
    Missing,
    NotAContributor,
    GroupsUnknown,
}

pub(crate) enum Decision<T> {
    Allowed(T),
    Refused(Denied),
}

impl Standing {
    pub(super) fn edit_refusal(self) -> Option<Denied> {
        match self {
            Self::Contributor => None,
            Self::NotAContributor => Some(Denied::NotAContributor),
            Self::GroupsUnknown => Some(Denied::GroupsUnknown),
        }
    }
}

/// Only the recording path receives this check. Its transaction stays
/// inside until the submitted list continues the locked observation.
pub(super) struct Checked<'a, 'db> {
    contributor: Contributor<'a, 'db>,
    previous: Vec<Recorded>,
}

impl<'a, 'db> Checked<'a, 'db> {
    pub(super) fn continuing(self, list: &[Migration]) -> Option<Contributor<'a, 'db>> {
        continues(&self.previous, list).then_some(self.contributor)
    }
}

enum Purpose {
    Edit(i64),
    Record(i64),
}

impl Registry {
    pub(super) async fn contributor<'a, 'db>(
        &self,
        transaction: Transaction<'db>,
        name: &'a ApplicationName,
        user: &'a User,
        expected: i64,
    ) -> Result<Decision<Contributor<'a, 'db>>, DbError> {
        let checked = self
            .check_write(transaction, name, user, Purpose::Edit(expected))
            .await?;
        Ok(match checked {
            Decision::Allowed(checked) => Decision::Allowed(checked.contributor),
            Decision::Refused(reason) => Decision::Refused(reason),
        })
    }

    pub(super) async fn recording<'a, 'db>(
        &self,
        transaction: Transaction<'db>,
        name: &'a ApplicationName,
        user: &'a User,
        prepared_for: i64,
    ) -> Result<Decision<Checked<'a, 'db>>, DbError> {
        self.check_write(transaction, name, user, Purpose::Record(prepared_for))
            .await
    }

    async fn check_write<'a, 'db>(
        &self,
        transaction: Transaction<'db>,
        name: &'a ApplicationName,
        user: &'a User,
        purpose: Purpose,
    ) -> Result<Decision<Checked<'a, 'db>>, DbError> {
        let Some(found) = transaction
            .query_opt(
                "SELECT id, serving_version, private_by_id FROM applications WHERE expires_at IS NULL AND name = $1 FOR UPDATE",
                &[&name.as_str()],
            )
            .await?
        else {
            return Ok(Decision::Refused(Denied::Missing));
        };
        let locked = Locked::from_row(&found)?;
        let recording = match purpose {
            Purpose::Edit(expected) if locked.id == expected => false,
            Purpose::Record(expected) if locked.id == expected => true,
            Purpose::Edit(_) | Purpose::Record(_) => return Ok(Decision::Refused(Denied::Missing)),
        };
        // The signed-in directory Groups stay with this User. Take their
        // platform Groups from memory only after the wait. An unknown
        // membership still lets a direct or directory entry decide.
        let platform = self.membership().groups_of(user.id.as_str());
        let row = transaction
            .query_one(
                concat!(
                    "SELECT ",
                    is_contributor!("$1", "$2", "$3", "$4"),
                    " AS is_contributor,
                        CASE WHEN $5 THEN (
                            SELECT v.migrations FROM versions v WHERE v.application_id = $1
                            ORDER BY v.number DESC LIMIT 1
                        ) END AS migrations"
                ),
                &[
                    &locked.id,
                    &user.id.as_str(),
                    &user.groups,
                    &platform,
                    &recording,
                ],
            )
            .await?;
        if let Some(why) = Standing::from_row(&row)?.edit_refusal() {
            return Ok(Decision::Refused(why));
        }
        Ok(Decision::Allowed(Checked {
            contributor: Contributor {
                locked,
                user,
                name,
                transaction,
            },
            previous: recorded_of(column(&row, "migrations")?),
        }))
    }
}
