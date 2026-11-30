use crate::platform_db::Client;
use serde_json::Value;
use tokio_postgres::Row;

use crate::calendar::{Finite, Timestamp};
use crate::log;
use crate::platform_db::{DbError, FromRow, all, column};

use super::Registry;
use super::rows::{Key, disabled_of, number_of, record_of};
use super::types::ApplicationName;
use super::types::{
    ApplicationRecord, Disabled, Entry, EntryKind, Found, LostWrite, MAX_CONTRIBUTORS, Named,
    Switch,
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

impl Registry {
    /// Disables `name` (`disable`) as the Platform administrator `by`, or
    /// enables it, within `limit` (blackbox/CONTRACT.md, "What Platform
    /// administrators see and stop: Disabling and enabling"). One
    /// transaction: one `UPDATE` that changes the row only where it is not
    /// already so (two disables at once take the row's lock in turn, and
    /// the second, re-reading the row, changes nothing), then the
    /// Application read as it leaves it. Then memory, before this returns:
    /// a disable put in stops the requests in flight. `None` when there is
    /// no such Application; else the Application and whether it changed.
    ///
    /// Its COMMIT is sent only once the `UPDATE` (which takes the row's
    /// lock) has answered; a failure or the end of `limit` forgets the
    /// Application at once, as every write whose answer is lost does.
    pub async fn set_disabled(
        &self,
        name: &ApplicationName,
        switch: Switch,
        by: &str,
        limit: std::time::Duration,
    ) -> Result<Option<Switched>, DbError> {
        let write = self.database.pool().run(async |client: &mut Client| {
            let transaction = client.transaction().await?;
            let row = if switch == Switch::Disable {
                transaction
                    .query_opt(
                        "UPDATE applications
                         SET disabled_at = now(), disabled_by = $2,
                             disabled_generation = disabled_generation + 1
                         WHERE name = $1 AND disabled_at IS NULL
                         RETURNING disabled_generation",
                        &[&name.as_str(), &by],
                    )
                    .await
            } else {
                transaction
                    .query_opt(
                        "UPDATE applications
                         SET disabled_at = NULL, disabled_by = NULL,
                             disabled_generation = disabled_generation + 1
                         WHERE name = $1 AND disabled_at IS NOT NULL
                         RETURNING disabled_generation",
                        &[&name.as_str()],
                    )
                    .await
            }?;
            let generation: Option<i64> = row
                .as_ref()
                .map(|row| column(row, "disabled_generation"))
                .transpose()?;
            let record = record_of(&transaction, Key::Name(name)).await?;
            transaction.commit().await?;
            Ok((generation, record))
        });
        let written = match tokio::time::timeout(limit, write).await {
            Ok(written) => written,
            Err(_) => Err(DbError::timed_out("disabling or enabling", limit)),
        };
        let (generation, record) = match written {
            Ok(written) => written,
            Err(error) => {
                // The commit may land after this answer: forgotten at once.
                let lost = if matches!(self.find(name), Found::NoSuchApplication) {
                    LostWrite::OfCreation
                } else {
                    LostWrite::OfExisting
                };
                self.after_lost(name, lost);
                return Err(error);
            }
        };
        let Some(record) = record else {
            return Ok(None);
        };
        let changed = generation.is_some();
        if let Some(generation) = generation {
            self.install_disabled(name, switch, generation);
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
            change: if changed {
                SwitchChange::Made
            } else {
                SwitchChange::AlreadyThere
            },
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
                           c.kinds, c.names AS entry_names, c.people AS contributor_people,
                           c.emails AS contributor_emails, c.added_by AS contributor_added_by,
                           c.added_at AS contributor_added_at,
                           s.everyone, s.groups, s.people AS shared_people,
                           to_char(p.from_day, 'YYYY-MM-DD') AS usage_from, u.requests, u.users
                         FROM p, applications a
                         LEFT JOIN versions v ON v.application_id = a.id
                                             AND v.number = a.serving_version
                         CROSS JOIN LATERAL (
                            SELECT coalesce(array_agg(f.kind ORDER BY f.id), '{}') AS kinds,
                                   coalesce(array_agg(f.name ORDER BY f.id), '{}') AS names,
                                   coalesce(array_agg(w.name ORDER BY f.id), '{}') AS people,
                                   coalesce(array_agg(w.email ORDER BY f.id), '{}') AS emails,
                                   coalesce(array_agg(f.added_by ORDER BY f.id), '{}') AS added_by,
                                   coalesce(array_agg(f.added_at ORDER BY f.id), '{}') AS added_at
                            FROM (SELECT e.id, e.kind, e.name, e.added_by, e.added_at
                                  FROM application_entries e
                                  WHERE e.application_id = a.id AND e.list = 'contributors'
                                  ORDER BY e.id LIMIT $3) f
                            LEFT JOIN users w ON f.kind = 'user' AND w.id = f.name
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
                         WHERE ($1::text IS NULL OR a.name COLLATE \"C\" > $1::text COLLATE \"C\")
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
    /// The serving Version's Declared access as it was taken; `None` when
    /// no Version serves.
    pub declared_access: Option<Value>,
    /// In the order of the list.
    pub contributors: Vec<Entry>,
    pub everyone: bool,
    pub groups: i64,
    pub people: i64,
    pub disabled: Option<Disabled>,
    /// The first day usage is counted from (`YYYY-MM-DD`, UTC).
    pub usage_from: String,
    pub requests: i64,
    pub users: i64,
}

impl FromRow for AdminApplication {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let kinds: Vec<EntryKind> = column(row, "kinds")?;
        let names: Vec<String> = column(row, "entry_names")?;
        let people: Vec<Option<String>> = column(row, "contributor_people")?;
        let emails: Vec<Option<String>> = column(row, "contributor_emails")?;
        let added_by: Vec<String> = column(row, "contributor_added_by")?;
        let added_at: Vec<Timestamp> = column(row, "contributor_added_at")?;
        let mut contributors = Vec::with_capacity(kinds.len());
        for (((((kind, name), person), email), by), at) in kinds
            .into_iter()
            .zip(names)
            .zip(people)
            .zip(emails)
            .zip(added_by)
            .zip(added_at)
        {
            contributors.push(Entry {
                named: Named::of_stored(kind, name),
                name: person,
                email,
                added_by: by,
                added_at: at,
            });
        }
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
            declared_access: column(row, "declared_access")?,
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
