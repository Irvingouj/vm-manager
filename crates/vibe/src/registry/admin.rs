use crate::platform_db::Client;
use serde::Deserialize;
use tokio_postgres::Row;
use tokio_postgres::types::Json;

use crate::administrators::{ADMIN_READ_TIME, Approval};
use crate::calendar::{Day, Finite, Timestamp};
use crate::log;
use crate::platform_db::{DbError, FromRow, PendingWrite, all, column};

use super::Registry;
use super::rows::{Key, disabled_of, number_of, record_of};
use super::types::ApplicationName;
use super::types::{
    ApplicationRecord, DeclaredAccess, Disabled, Entry, EntryKind, MAX_CONTRIBUTORS, Named,
    StoredDeclaration, Switch,
};

/// An Application as a disable or an enable left it, and whether it
/// changed it.
pub struct Switched {
    pub application: ApplicationRecord,
    pub change: SwitchChange,
}

/// What a disable or an enable did to an Application.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchChange {
    /// It was in the other state and now is in this one.
    Made,
    /// It was in this state already.
    AlreadyThere,
}

struct SwitchRow {
    id: i64,
    generation: i64,
}

impl FromRow for SwitchRow {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "id")?,
            generation: column(row, "disabled_generation")?,
        })
    }
}

impl Registry {
    /// Disables or enables `name` as the approved Platform administrator
    /// within [`ADMIN_READ_TIME`] (blackbox/CONTRACT.md, "What Platform
    /// administrators see and stop: Disabling and enabling"). One
    /// transaction: one `UPDATE` that changes the row only where it is not
    /// already so (two disables at once take the row's lock in turn, and
    /// the second, re-reading the row, changes nothing), then the
    /// Application read as it leaves it. Then memory, before this returns:
    /// a disable put in stops the requests in flight. `None` when there is
    /// no such Application; else the Application and whether it changed.
    ///
    /// Its COMMIT is sent only once the `UPDATE` (which takes the row's
    /// lock) has answered. Losing the answer to COMMIT forgets the
    /// Application at once.
    pub(crate) async fn switch(
        &self,
        administrator: &Approval,
        name: &ApplicationName,
        switch: Switch,
    ) -> Result<Option<Switched>, DbError> {
        let by = administrator.actor().as_str();
        let mut pending = PendingWrite::new(None, |id| {
            if let Some(id) = id {
                self.after_lost(name, *id);
            }
        });
        let write = self.database.pool().run(async |client: &mut Client| {
            let transaction = client.transaction().await?;
            let row = if switch == Switch::Disable {
                transaction
                    .query_opt(
                        "UPDATE applications
                         SET disabled_at = now(), disabled_by = $2,
                             disabled_generation = disabled_generation + 1
                         WHERE expires_at IS NULL AND name = $1 AND disabled_at IS NULL
                         RETURNING id, disabled_generation",
                        &[&name.as_str(), &by],
                    )
                    .await
            } else {
                transaction
                    .query_opt(
                        "UPDATE applications
                         SET disabled_at = NULL, disabled_by = NULL,
                             disabled_generation = disabled_generation + 1
                         WHERE expires_at IS NULL AND name = $1 AND disabled_at IS NOT NULL
                         RETURNING id, disabled_generation",
                        &[&name.as_str()],
                    )
                    .await
            }?;
            let record = record_of(&transaction, Key::Name(name)).await?;
            let change = if let Some(row) = row {
                let SwitchRow { id, generation } = SwitchRow::from_row(&row)?;
                pending.affected = Some(id);
                self.before_commit(name, id);
                pending
                    .commit(transaction, |_| {
                        self.install_disabled(name, id, switch, generation);
                    })
                    .await?;
                SwitchChange::Made
            } else {
                transaction.commit().await?;
                SwitchChange::AlreadyThere
            };
            Ok((change, record))
        });
        let result = match tokio::time::timeout(ADMIN_READ_TIME, write).await {
            Ok(result) => result,
            Err(_) => Err(DbError::timed_out("disabling or enabling", ADMIN_READ_TIME)),
        };
        let (change, record) = pending.answer(result)?;
        let Some(record) = record else {
            return Ok(None);
        };
        if let SwitchChange::Made = change {
            if switch == Switch::Disable {
                log::report(&ApplicationDisabled {
                    application: name.as_str(),
                    by,
                });
            } else {
                log::report(&ApplicationEnabled {
                    application: name.as_str(),
                    by,
                });
            }
        }
        Ok(Some(Switched {
            application: record,
            change,
        }))
    }

    /// One page of every Application of the installation, for Platform
    /// administrators (blackbox/CONTRACT.md, "Every Application, on the
    /// platform's API"): those whose name comes after `after` (byte order),
    /// only the one named `only` when it is given, `limit` of them at most, by name, each with its serving Version's
    /// Declared access, its Contributors (at most [`MAX_CONTRIBUTORS`]), how
    /// many entries of each kind it is shared with, its disable, and its
    /// usage over the last 30 UTC days. One query, in a read-only
    /// transaction whose statements Postgres ends after `limit_time`.
    pub async fn every_application(
        &self,
        after: Option<&str>,
        only: Option<&ApplicationName>,
        limit: i64,
        limit_time: std::time::Duration,
    ) -> Result<Vec<AdminApplication>, DbError> {
        let read = self.database.pool().run(async |client: &mut Client| {
            let transaction = crate::platform_db::read_only_within(client, limit_time).await?;
            let rows = transaction
                .query(
                    "WITH p AS (SELECT (now() AT TIME ZONE 'UTC')::date - 29 AS from_day)
                         SELECT a.name, a.description, a.serving_version, a.created_by, a.created_at,
                           (SELECT max(n.number) FROM versions n WHERE n.application_id = a.id)
                             AS latest_version,
                           v.declared_access, a.disabled_at, a.disabled_by,
                           c.contributors,
                           s.everyone, s.groups, s.people AS shared_people,
                           p.from_day AS usage_from, u.requests, u.users
                         FROM p, applications a
                         LEFT JOIN versions v ON v.application_id = a.id
                                             AND v.number = a.serving_version
                         CROSS JOIN LATERAL (
                            SELECT coalesce(jsonb_agg(jsonb_build_object(
                                       'kind', f.kind, 'name', f.name,
                                       'person', w.name, 'email', w.email,
                                       'group_name', dg.display_name,
                                       'added_by', f.added_by, 'added_at', f.added_at)
                                     ORDER BY f.id), '[]'::jsonb) AS contributors
                            FROM (SELECT e.id, e.kind, e.name, e.added_by, e.added_at
                                  FROM application_entries e
                                  WHERE e.application_id = a.id AND e.list = 'contributors'
                                  ORDER BY e.id LIMIT $3) f
                            LEFT JOIN users w ON f.kind = 'user' AND w.id = f.name
                            LEFT JOIN directory_groups dg
                                   ON f.kind = 'group' AND dg.group_id = f.name
                         ) c
                         CROSS JOIN LATERAL (
                            SELECT coalesce(bool_or(e.kind = 'everyone'), false) AS everyone,
                                   count(*) FILTER (WHERE e.kind = 'group') AS groups,
                                   count(*) FILTER (WHERE e.kind = 'user') AS people
                            FROM application_entries e
                            WHERE e.application_id = a.id AND e.list = 'shared_with'
                         ) s
                         CROSS JOIN LATERAL (
                            SELECT coalesce(sum(g.requests), 0)::bigint AS requests,
                                   count(DISTINCT g.user_id) AS users
                            FROM application_usage g
                            WHERE g.application = a.name AND g.day >= p.from_day
                         ) u
                         WHERE a.expires_at IS NULL AND ($1::text IS NULL OR a.name COLLATE \"C\" > $1::text COLLATE \"C\")
                           AND ($4::text IS NULL OR a.name = $4::text)
                         ORDER BY a.name COLLATE \"C\"
                         LIMIT $2",
                    &[
                        &after,
                        &limit,
                        &MAX_CONTRIBUTORS,
                        &only.map(ApplicationName::as_str),
                    ],
                )
                .await?;
            transaction.commit().await?;
            Ok(rows)
        });
        let rows = match tokio::time::timeout(limit_time, read).await {
            Ok(rows) => rows?,
            Err(_) => return Err(DbError::timed_out("reading every Application", limit_time)),
        };
        all(&rows)
    }
}

/// An Application as Platform administrators' list of every Application
/// has it ([`Registry::every_application`]).
#[derive(Debug)]
pub struct AdminApplication {
    pub name: String,
    pub description: Option<String>,
    pub created_by: String,
    pub created_at: Timestamp,
    pub serving_version: Option<u64>,
    pub latest_version: Option<u64>,
    /// The serving Version's Declared access as it was taken, read as the
    /// one reader of a stored Declaration reads it; `None` when no Version
    /// serves.
    pub declared_access: Option<DeclaredAccess>,
    /// In the order of the list.
    pub contributors: Vec<Entry>,
    pub everyone: bool,
    pub groups: i64,
    pub people: i64,
    pub disabled: Option<Disabled>,
    /// The first day usage is counted from (`YYYY-MM-DD`, UTC).
    pub usage_from: Day,
    pub requests: i64,
    pub users: i64,
}

/// One Contributor of an Application as the one aggregated column
/// `contributors` of [`Registry::every_application`] holds it (the entry's
/// own columns and the person's name and email), in the order of the list.
#[derive(Deserialize)]
struct ContributorRow {
    kind: EntryKind,
    name: String,
    person: Option<String>,
    email: Option<String>,
    #[serde(default)]
    group_name: Option<String>,
    added_by: String,
    added_at: Timestamp,
}

impl FromRow for AdminApplication {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let Json(listed): Json<Vec<ContributorRow>> = column(row, "contributors")?;
        let contributors = listed
            .into_iter()
            .map(|one| Entry {
                named: Named::of_stored(one.kind, one.name),
                name: one.person,
                email: one.email,
                group_name: one.group_name,
                added_by: one.added_by,
                added_at: one.added_at,
            })
            .collect();
        Ok(Self {
            name: column(row, "name")?,
            description: column(row, "description")?,
            serving_version: column::<Option<i32>>(row, "serving_version")?
                .map(number_of)
                .transpose()?,
            created_by: column(row, "created_by")?,
            created_at: column(row, "created_at")?,
            latest_version: column::<Option<i32>>(row, "latest_version")?
                .map(number_of)
                .transpose()?,
            declared_access: column::<Option<Json<StoredDeclaration>>>(row, "declared_access")?
                .map(|Json(stored)| stored.into_declared()),
            disabled: disabled_of(
                column::<Finite>(row, "disabled_at")?.0,
                column(row, "disabled_by")?,
            ),
            contributors,
            everyone: column(row, "everyone")?,
            groups: column(row, "groups")?,
            people: column(row, "shared_people")?,
            usage_from: column(row, "usage_from")?,
            requests: column(row, "requests")?,
            users: column(row, "users")?,
        })
    }
}

log::record_type! {
    /// An Application was disabled.
    ApplicationDisabled<'a> = "application-disabled", Info { application: &'a str, by: &'a str }
}

log::record_type! {
    /// An Application was enabled again.
    ApplicationEnabled<'a> = "application-enabled", Info { application: &'a str, by: &'a str }
}
