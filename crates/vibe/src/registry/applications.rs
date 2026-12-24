use std::collections::HashMap;

use crate::platform_db::Client;
use serde::Deserialize;
use tokio_postgres::Row;
use tokio_postgres::types::Json;

use crate::calendar::Finite;
use crate::platform_db::{DbError, FromRow, PendingWrite, Transaction, all, column};
use crate::user::User;

use super::Registry;
use super::contributor::Decision;
use super::rows::{Key, added_to, number_of, record_of, removed_from};
use super::types::ApplicationName;
use super::types::{
    ApplicationRecord, Change, Changed, Created, EntryKind, GroupsUnknown, List, ListedApplication,
    Listing, Lists, Named, ShownApplication, ShownPerson, Standing, StoredDeclaration,
};
use crate::who::{Asked, Resolved, resolved_to_add, unknown_group};

pub(crate) struct Admission {
    pub(crate) id: i64,
    pub(crate) standing: Standing,
}

impl FromRow for Admission {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "id")?,
            standing: Standing::from_row(row)?,
        })
    }
}

impl FromRow for ListedApplication {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            name: column(row, "name")?,
            description: column(row, "description")?,
            serving_version: column::<Option<i32>>(row, "serving_version")?
                .map(number_of)
                .transpose()?,
            contributor: column(row, "contributor")?,
            disabled_since: column::<Finite>(row, "disabled_since")?.0,
        })
    }
}

/// An Application's `name` and what the Dashboard shows of it.
struct ShownRow {
    name: String,
    shown: ShownApplication,
}

/// One Contributor as the one aggregated column `contributors` of
/// [`Registry::shown`] holds it, in the order of the list.
#[derive(Deserialize)]
struct ShownContributorRow {
    kind: EntryKind,
    name: String,
    person: Option<String>,
    email: Option<String>,
}

impl FromRow for ShownRow {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let Json(listed): Json<Vec<ShownContributorRow>> = column(row, "contributors")?;
        let contributors = listed
            .into_iter()
            .map(|one| ShownPerson {
                named: Named::of_stored(one.kind, one.name),
                name: one.person,
                email: one.email,
            })
            .collect();
        Ok(Self {
            name: column(row, "name")?,
            shown: ShownApplication {
                declared: column::<Option<Json<StoredDeclaration>>>(row, "declared_access")?
                    .map(|Json(stored)| stored.levels())
                    .unwrap_or_default(),
                contributors_count: column(row, "contributors_count")?,
                contributors,
            },
        })
    }
}

impl FromRow for Standing {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        // The column `is_contributor!` makes: null while it names a Group
        // of the platform whose members memory does not know.
        Ok(match column::<Option<bool>>(row, "is_contributor")? {
            Some(true) => Self::Contributor,
            Some(false) => Self::NotAContributor,
            None => Self::GroupsUnknown,
        })
    }
}

/// An absent Application has no row to lock. Serialize creation with static
/// file operations on that name. A hash collision only makes another name wait.
pub(super) async fn lock_name(
    transaction: &Transaction<'_>,
    name: &ApplicationName,
) -> Result<(), DbError> {
    transaction
        .execute(
            "SELECT pg_advisory_xact_lock(20261224, hashtext($1))",
            &[&name.as_str()],
        )
        .await?;
    Ok(())
}

impl Registry {
    /// Creates the Application `name`, with `creator` as its first
    /// Contributor (added by them, when it was created), shared with
    /// nobody. The name must have passed [`ApplicationName::new`].
    pub async fn create_application(
        &self,
        name: &ApplicationName,
        description: Option<&str>,
        creator: &str,
    ) -> Result<Created, DbError> {
        let mut pending = PendingWrite::new(None, |id| {
            if let Some(id) = id {
                self.finish_creation(name, *id, None);
            }
        });
        let created = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                lock_name(&transaction, name).await?;
                let made = transaction
                    .query_opt(
                        "WITH created AS (
                            INSERT INTO applications (name, description, created_by)
                            VALUES ($1, $2, $3)
                            ON CONFLICT (name) DO NOTHING
                            RETURNING id, created_at
                        )
                        INSERT INTO application_entries
                            (application_id, list, kind, name, added_by, added_at)
                        SELECT id, 'contributors', 'user', $3, $3, created_at FROM created
                        RETURNING application_id",
                        &[&name.as_str(), &description, &creator],
                    )
                    .await?;
                let Some(made) = made else {
                    return Ok(Created::NameTaken);
                };
                let id = column(&made, "application_id")?;
                let application = record_of(&transaction, Key::Id(id))
                    .await?
                    .ok_or_else(|| DbError::unexpected("an Application gone during creation"))?;
                pending.affected = Some(id);
                self.creating(name, id);
                pending
                    .commit(transaction, |_| {
                        self.finish_creation(name, id, Some(Lists::of(&application)));
                    })
                    .await?;
                Ok(Created::Created(Box::new(application)))
            })
            .await;
        pending.answer(created)
    }

    /// Forgets the Versions of `name` older than its newest `keep`, in one
    /// statement, never the serving one; answers how many were forgotten.
    /// For the local run (blackbox/CONTRACT.md, "The local loop: What a run
    /// does", step 6), whose Application would otherwise keep every bundle
    /// it was ever built with.
    ///
    /// Safe for what refers to a Version: only `applications.serving_version`
    /// does by a key, and the serving Version is kept; the newest is kept, so
    /// the next number (the greatest plus one) is never one used before; a
    /// log entry and an Operation log entry hold a Version's number as a
    /// number only, and read the same without its row; the own database
    /// records the migrations it applied by name and text, and a new Version
    /// is compared with the newest, which is kept. Going back to a forgotten
    /// Version is not possible, and the local run never goes back.
    pub(super) async fn forget_versions(
        &self,
        name: &ApplicationName,
        keep: u32,
    ) -> Result<u64, DbError> {
        let keep = i32::try_from(keep).unwrap_or(i32::MAX);
        self.database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .execute(
                        "DELETE FROM versions v
                          USING applications a
                          WHERE a.expires_at IS NULL AND a.name = $1 AND v.application_id = a.id
                            AND v.number IS DISTINCT FROM a.serving_version
                            AND v.number <= (SELECT max(number) FROM versions
                                              WHERE application_id = a.id) - $2::integer",
                        &[&name.as_str(), &keep],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await
    }

    /// The Application `name`, if there is one, with both its lists.
    pub async fn application(
        &self,
        name: &ApplicationName,
    ) -> Result<Option<ApplicationRecord>, DbError> {
        self.database
            .pool()
            .run(async |client: &mut Client| record_of(client, Key::Name(name)).await)
            .await
    }

    /// The Applications `user` is a Contributor of or can open, each once,
    /// by name (compared byte by byte, whatever the database's collation);
    /// with [`Listing::Paged`], those they are a Contributor of first, and
    /// one page of them. One query, with the Groups of the platform `user`
    /// is in as memory holds them; [`GroupsUnknown`], before any query,
    /// while memory does not know them (any Application's entries may name
    /// one).
    pub async fn listed_for(
        &self,
        user: &User,
        listing: Listing,
    ) -> Result<Result<Vec<ListedApplication>, GroupsUnknown>, DbError> {
        let Some(platform) = self.membership().groups_of(user.id.as_str()) else {
            return Ok(Err(GroupsUnknown));
        };
        let (contributors_first, limit, offset) = match listing {
            Listing::All => (false, None, 0_i64),
            Listing::Paged { limit, offset } => (true, Some(limit), offset),
        };
        let rows = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query(
                        concat!(
                            "SELECT name, description, serving_version, contributor, disabled_since FROM (
                               SELECT a.name, a.description, a.serving_version, a.disabled_at AS disabled_since, ",
                            is_contributor!("a.id", "$1", "$2", "$6"),
                            " AS contributor FROM applications a
                              WHERE a.expires_at IS NULL AND a.id IN (SELECT e.application_id FROM application_entries e
                                             WHERE ",
                            names_person!("$1", "$2", "$6"),
                            ")) l ORDER BY $5 AND contributor DESC, name COLLATE \"C\" LIMIT $3 OFFSET $4"
                        ),
                        &[
                            &user.id.as_str(),
                            &user.groups,
                            &limit,
                            &offset,
                            &contributors_first,
                            &platform,
                        ],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        all(&rows).map(Ok)
    }

    /// What the Dashboard shows of each of the Applications `names` besides
    /// what [`Registry::listed_for`] gives: the Resources its serving
    /// Version declares, how many Contributors it has, and its first
    /// `first` Contributors in the order of the list, a person with the
    /// name and the email the platform last read of them. One query, whatever the number
    /// of names; at most `first` Contributors of each are read.
    pub async fn shown(
        &self,
        names: &[&str],
        first: i64,
    ) -> Result<HashMap<String, ShownApplication>, DbError> {
        let rows = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query(
                        "SELECT a.name, v.declared_access,
                                (SELECT count(*) FROM application_entries e
                                  WHERE e.application_id = a.id AND e.list = 'contributors')
                                  AS contributors_count,
                                c.contributors
                         FROM applications a
                         LEFT JOIN versions v ON v.application_id = a.id
                                             AND v.number = a.serving_version
                         CROSS JOIN LATERAL (
                            SELECT coalesce(jsonb_agg(jsonb_build_object(
                                       'kind', f.kind, 'name', f.name,
                                       'person', u.name, 'email', u.email)
                                     ORDER BY f.id), '[]'::jsonb) AS contributors
                            FROM (SELECT e.id, e.kind, e.name FROM application_entries e
                                  WHERE e.application_id = a.id AND e.list = 'contributors'
                                  ORDER BY e.id LIMIT $2) f
                            LEFT JOIN users u ON f.kind = 'user' AND u.id = f.name
                         ) c
                         WHERE a.expires_at IS NULL AND a.name = ANY ($1)",
                        &[&names, &first],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        let mut shown = HashMap::with_capacity(rows.len());
        for row in &rows {
            let ShownRow { name, shown: one } = ShownRow::from_row(row)?;
            shown.insert(name, one);
        }
        Ok(shown)
    }

    /// What `user` may do with `name`; `None` when there is no such
    /// Application. One query, with the Groups of the platform `user` is in
    /// as memory holds them.
    pub async fn standing(
        &self,
        name: &ApplicationName,
        user: &User,
    ) -> Result<Option<Standing>, DbError> {
        Ok(self
            .admission(name, user)
            .await?
            .map(|found| found.standing))
    }

    pub(crate) async fn admission(
        &self,
        name: &ApplicationName,
        user: &User,
    ) -> Result<Option<Admission>, DbError> {
        let platform = self.membership().groups_of(user.id.as_str());
        let row = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                client
                    .query_opt(
                        concat!(
                            "SELECT a.id, ",
                            is_contributor!("a.id", "$2", "$3", "$4"),
                            " AS is_contributor FROM applications a WHERE a.expires_at IS NULL AND a.name = $1"
                        ),
                        &[&name.as_str(), &user.id.as_str(), &user.groups, &platform],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await?;
        row.as_ref().map(Admission::from_row).transpose()
    }

    /// Lock any named platform Groups before the Application, then check
    /// Contributor standing. Resolve addresses before removals and additions.
    /// Check the bound and last Contributor on the resulting list. Any
    /// refusal rolls the whole change back.
    pub(super) async fn change(
        &self,
        name: &ApplicationName,
        by: &User,
        expected: i64,
        change: Change,
    ) -> Result<Changed, DbError> {
        let list = change.list;
        let bound = change.list.bound();
        let contributors = change.list == List::Contributors;
        let mut pending = PendingWrite::new(name, |name| self.after_lost(name, expected));
        let changed = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                // Match Group removal's lock order. Report a missing Group only
                // after checking the Application and the User's standing.
                let unknown = unknown_group(
                    &transaction,
                    change
                        .add
                        .iter()
                        .chain(&change.remove)
                        .filter_map(|asked| match asked {
                            Asked::Entry(named) => Some(named),
                            Asked::Email(_) => None,
                        }),
                )
                .await?;
                let writer = match self.contributor(transaction, name, by, expected).await? {
                    Decision::Allowed(writer) => writer,
                    Decision::Refused(reason) => return Ok(Changed::Denied(reason)),
                };
                let id = writer.id();
                let actor = writer.actor();
                let transaction = writer.transaction();
                if let Some(unknown) = unknown {
                    return Ok(Changed::UnknownGroup(unknown));
                }
                // An address is the person known by it; nobody, it is kept
                // pending (added) or names the pending entry (removed).
                let mut resolved: [Vec<Named>; 2] = [Vec::new(), Vec::new()];
                for (asked, into) in [change.add, change.remove].into_iter().zip(&mut resolved) {
                    into.reserve(asked.len());
                    for one in asked {
                        match resolved_to_add(transaction, one).await? {
                            Resolved::Named(named) => into.push(named),
                            Resolved::Ambiguous(email) => {
                                return Ok(Changed::AmbiguousEmail(email));
                            }
                            Resolved::NotAnAddress => {
                                return Err(DbError::unexpected(
                                    "an address no reader lets through",
                                ));
                            }
                        }
                    }
                }
                let [add, remove] = resolved;
                // The same entry on both sides can only come of an email
                // (the API refuses it otherwise): a person by their id on
                // one side and by email on the other. At most 100 by 100.
                let mut add = add;
                if let Some(at) = add.iter().position(|a| remove.contains(a)) {
                    return Ok(Changed::SameInBoth(match add.swap_remove(at) {
                        Named::User(name) => name.into_string(),
                        Named::Group(name) | Named::PlatformGroup(name) => name.into_string(),
                        Named::Pending(address) => address.into_string(),
                        Named::Everyone => "everyone".to_owned(),
                        Named::OddUser(name)
                        | Named::OddGroup(name)
                        | Named::OddPlatformGroup(name)
                        | Named::OddPending(name) => name,
                    }));
                }
                let removed = removed_from(transaction, id, list, &remove).await?;
                let added = added_to(transaction, id, list, &add, actor).await?;
                let counted = transaction
                    .query_one(
                        "SELECT count(*) AS count FROM application_entries
                         WHERE application_id = $1 AND list = $2",
                        &[&id, &list],
                    )
                    .await?;
                let count: i64 = column(&counted, "count")?;
                if contributors && count == 0 {
                    return Ok(Changed::LastContributor(removed));
                }
                if count > bound {
                    return Ok(Changed::TooMany(added));
                }
                if !added.is_empty() || !removed.is_empty() {
                    transaction
                        .execute(
                            "UPDATE applications SET lists_generation = lists_generation + 1
                             WHERE id = $1",
                            &[&id],
                        )
                        .await?;
                }
                let application = record_of(transaction, Key::Id(id)).await?.ok_or_else(|| {
                    DbError::unexpected("an Application gone while it was locked")
                })?;
                self.before_commit(name, id);
                pending
                    .commit(writer.into_transaction(), |name| {
                        self.install_lists(name, id, Lists::of(&application));
                    })
                    .await?;
                Ok(Changed::Changed {
                    application: Box::new(application),
                    added,
                    removed,
                })
            })
            .await;
        pending.answer(changed)
    }
}

/// The lists of the Applications a binding at a sign-in changed
/// (crate::who), as its transaction left them: put into memory once it is
/// committed ([`Registry::bound`]), or the Applications forgotten when its
/// commit's answer is lost ([`Registry::binding_lost`]).
#[derive(Debug, Default)]
pub struct BoundLists(Vec<ListsOf>);

/// One Application's lists, by its name.
#[derive(Debug)]
struct ListsOf {
    id: i64,
    name: ApplicationName,
    lists: Lists,
}

impl Registry {
    /// The lists of the Applications whose ids are `ids`, read on `client`
    /// (the binding's transaction, to see what it changed): two queries
    /// each, for each Application a binding changed.
    pub async fn lists_bound<C: crate::platform_db::Prepared>(
        &self,
        client: &C,
        ids: &[i64],
    ) -> Result<BoundLists, DbError> {
        let mut read = Vec::with_capacity(ids.len());
        for id in ids {
            let Some(record) = record_of(client, Key::Id(*id)).await? else {
                continue;
            };
            let Ok(name) = ApplicationName::shaped(&record.name) else {
                continue;
            };
            self.before_commit(&name, *id);
            read.push(ListsOf {
                id: *id,
                lists: Lists::of(&record),
                name,
            });
        }
        Ok(BoundLists(read))
    }

    /// Puts into memory what a committed binding left the lists, over a
    /// lower generation, as a change of them does.
    pub fn bound(&self, lists: BoundLists) {
        for ListsOf { id, name, lists } in lists.0 {
            self.install_lists(&name, id, lists);
        }
    }

    /// A binding whose commit's answer was lost: each Application it
    /// changed is forgotten at once and read back at its next request, as
    /// after any change whose answer is lost.
    pub fn binding_lost(&self, lists: &BoundLists) {
        for ListsOf { id, name, .. } in &lists.0 {
            self.after_lost(name, *id);
        }
    }
}
