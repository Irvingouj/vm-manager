//! The Groups of the platform as Platform administrators keep them
//! (blackbox/CONTRACT.md, "Groups of the platform"; ADR 0025): made,
//! described, their members changed, and removed with every entry that
//! names them, each in one transaction of the platform database, and put
//! in memory (crate::platform_groups, crate::administrators,
//! crate::resources, crate::registry) once it is committed.
//!
//! - **Locks**, in the order every writer takes them, so that no two wait
//!   on each other: the row of the generations (`administrators_generation`)
//!   first, for a change of members and a removal (as a change of the
//!   administrators' list and a binding at a sign-in take it); then the
//!   Group's row (`FOR NO KEY UPDATE` to change its members or its
//!   description, `FOR UPDATE` to remove it: a writer of an entry that names
//!   the Group holds it `FOR KEY SHARE` until it commits, crate::who's
//!   `unknown_group`, so a removal waits for it and no entry naming the
//!   Group is written after the removal read them); then the Resources by
//!   id, then the Applications by id, as a binding takes them.
//! - **A write whose answer is lost** leaves what it may have changed
//!   unknown in memory, each by its own mechanism: the Groups' members
//!   (`Administrators::groups_lost`), the administrators' list
//!   (`Administrators::lost`), each Resource whose Grant it was taking
//!   (`Resources::removal_lost`), each Application whose lists it was
//!   changing (`Registry::binding_lost`).

use std::borrow::Cow;
use std::sync::Arc;

use authz::AccessLevel;
use serde::{Deserialize, Serialize};
use tokio_postgres::Row;

use crate::administrators::{Administrators, Change};
use crate::application_name::ApplicationName;
use crate::calendar::Timestamp;
use crate::log;
use crate::platform_db::{Client, DbError, FromRow, PlatformDatabase, Prepared, all, column};
use crate::platform_groups::{Description, MAX_GROUPS, MAX_MEMBERS, users_of};
use crate::registry::{BoundLists, List, Registry};
use crate::resource_name::{Group, ResourceName};
use crate::resources::{GrantGone, Resources};
use crate::who::{Address, Asked, Entry, EntryKind, EntryView, Named, Person, Source, person_of};
use crate::words::Stored;

/// A Group of the platform as kept: its row, its members in the order they
/// were added, and every entry that names it.
#[derive(Debug)]
pub struct GroupRead {
    pub name: Group,
    pub description: Description,
    pub created_by: String,
    pub created_at: Timestamp,
    pub members: Vec<Entry>,
    pub named_by: NamedBy,
}

/// Every entry that names a Group of the platform: whether the
/// administrators' list does, its Grants by Resource, and the Applications
/// it is shared with and is a Contributor of, each by name in byte order.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct NamedBy {
    pub administrators: bool,
    pub grants: Vec<GrantNaming>,
    pub shared_with: Vec<ApplicationName>,
    pub contributors: Vec<ApplicationName>,
}

/// A Grant a Group of the platform holds: on which Resource, at which
/// level.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrantNaming {
    pub resource: ResourceName,
    pub access: AccessLevel,
}

impl NamedBy {
    /// Whether anything names the Group.
    pub fn is_empty(&self) -> bool {
        !self.administrators
            && self.grants.is_empty()
            && self.shared_with.is_empty()
            && self.contributors.is_empty()
    }
}

/// A Group of the platform as the API answers it.
#[derive(Debug, Serialize, Deserialize)]
pub struct GroupView<'a> {
    pub name: Cow<'a, str>,
    pub source: Source,
    pub description: Cow<'a, str>,
    pub created_by: Cow<'a, str>,
    pub created_at: Timestamp,
    pub members: Vec<EntryView<'a>>,
    pub named_by: NamedBy,
}

impl<'a> GroupView<'a> {
    pub fn of(group: &'a GroupRead) -> Self {
        Self {
            name: Cow::Borrowed(group.name.as_str()),
            source: Source::Platform,
            description: Cow::Borrowed(group.description.as_str()),
            created_by: Cow::Borrowed(&group.created_by),
            created_at: group.created_at,
            members: group.members.iter().map(EntryView::of).collect(),
            // Copied once an answer: at most 1,000 Grants and 2,000 names.
            named_by: group.named_by.clone(),
        }
    }
}

/// The answer of a change of members: the Group, and what was added and
/// removed, each as kept.
#[derive(Debug, Serialize, Deserialize)]
pub struct MembersChangedView<'a> {
    #[serde(flatten)]
    pub group: GroupView<'a>,
    pub added: Vec<EntryView<'a>>,
    pub removed: Vec<EntryView<'a>>,
}

/// The answer of a removal: the Group as it was.
#[derive(Debug, Serialize, Deserialize)]
pub struct RemovedView<'a> {
    pub removed: GroupView<'a>,
}

/// The answer of `GET /v1/groups`.
#[derive(Debug, Serialize, Deserialize)]
pub struct ListView<'a> {
    pub groups: Vec<Listed<'a>>,
}

/// One Group of the platform in the listing: nothing of its members.
#[derive(Debug, Serialize, Deserialize)]
pub struct Listed<'a> {
    pub name: Cow<'a, str>,
    pub description: Cow<'a, str>,
    pub source: Source,
}

/// One Group of the platform in the listing, as read.
#[derive(Debug)]
pub struct Summary {
    pub name: Group,
    pub description: Description,
    /// How many members it has, pending addresses counted.
    pub members: i64,
}

impl FromRow for Summary {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            name: Group::from_stored(column(row, "name")?),
            description: Description::from_stored(column(row, "description")?),
            members: column(row, "members")?,
        })
    }
}

impl<'a> ListView<'a> {
    pub fn of(groups: &'a [Summary]) -> Self {
        Self {
            groups: groups
                .iter()
                .map(|group| Listed {
                    name: Cow::Borrowed(group.name.as_str()),
                    description: Cow::Borrowed(group.description.as_str()),
                    source: Source::Platform,
                })
                .collect(),
        }
    }
}

log::record_type! {
    /// A Group of the platform was made.
    GroupCreated<'a> = "group-created", Info { group: &'a str, by: &'a str }
}

log::record_type! {
    /// A Group of the platform's description was changed.
    GroupChanged<'a> = "group-changed", Info { group: &'a str, by: &'a str }
}

log::record_type! {
    /// A Group of the platform's members were changed: who was added and
    /// who removed, as kept.
    GroupMembersChanged<'a> = "group-members-changed", Info {
        group: &'a str,
        by: &'a str,
        added: Vec<EntryView<'a>>,
        removed: Vec<EntryView<'a>>,
    }
}

log::record_type! {
    /// A Group of the platform was removed, and every entry that named it.
    GroupRemoved<'a> = "group-removed", Info {
        group: &'a str,
        by: &'a str,
        named_by: &'a NamedBy,
    }
}

/// What making a Group came to.
#[derive(Debug)]
pub enum Made {
    Made(Box<GroupRead>),
    NameTaken,
    TooMany,
}

/// What describing a Group came to.
#[derive(Debug)]
pub enum Described {
    /// The Group after it, and whether its description was another before.
    Described {
        group: Box<GroupRead>,
        change: DescriptionChange,
    },
    NotFound,
}

/// Whether describing a Group changed its description.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DescriptionChange {
    /// It was this already: nothing was written.
    Same,
    /// It was another, and is this now.
    Changed,
}

/// What a change of a Group's members came to.
#[derive(Debug)]
pub enum MembersChanged {
    Changed {
        group: Box<GroupRead>,
        added: Vec<Entry>,
        removed: Vec<Entry>,
    },
    NotFound,
    AmbiguousEmail(String),
    /// The same person on both sides once addresses are resolved.
    SameInBoth(String),
    /// More than [`MAX_MEMBERS`] after the change: the entries it added.
    TooMany(Vec<Entry>),
}

/// What removing a Group came to.
#[derive(Debug)]
pub enum Removed {
    Removed(Box<GroupRead>),
    NotFound,
    /// The administrators' list would be left with no entry: the one entry
    /// that would have gone, the Group's.
    LastAdministrator(Vec<Entry>),
    /// These Applications' Contributors would be left with no entry.
    LastContributor(Vec<ApplicationName>),
}

/// The Groups of the platform, written through the platform database and
/// put in the memories that decide by them.
pub struct Groups {
    database: Arc<PlatformDatabase>,
    administrators: Arc<Administrators>,
    resources: Arc<Resources>,
    registry: Arc<Registry>,
}

/// A Group's row.
struct GroupRow {
    id: i64,
    name: Group,
    description: Description,
    created_by: String,
    created_at: Timestamp,
}

impl FromRow for GroupRow {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "id")?,
            name: Group::from_stored(column(row, "name")?),
            description: Description::from_stored(column(row, "description")?),
            created_by: column(row, "created_by")?,
            created_at: column(row, "created_at")?,
        })
    }
}

/// A Grant that names a Group, with its Resource's id.
struct GrantRow {
    resource_id: i64,
    naming: GrantNaming,
}

impl FromRow for GrantRow {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let Stored(access): Stored<AccessLevel> = column(row, "access")?;
        Ok(Self {
            resource_id: column(row, "resource_id")?,
            naming: GrantNaming {
                resource: column(row, "resource_name")?,
                access,
            },
        })
    }
}

/// An entry of an Application's list that names a Group.
struct ListRow {
    application_id: i64,
    application: ApplicationName,
    list: List,
}

impl FromRow for ListRow {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            application_id: column(row, "application_id")?,
            application: column(row, "application_name")?,
            list: column(row, "list")?,
        })
    }
}

/// What names a Group, with the ids a removal locks.
struct Naming {
    named_by: NamedBy,
    resource_ids: Vec<i64>,
    application_ids: Vec<i64>,
    /// The Applications it is a Contributor of, by id.
    contributing: Vec<i64>,
}

/// Every entry that names the Group of the platform `name`, read on
/// `client`.
async fn naming<C: Prepared>(client: &C, name: &str) -> Result<Naming, DbError> {
    let kind = EntryKind::PlatformGroup;
    let administrators = client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM administrators WHERE kind = $1 AND name = $2) AS named",
            &[&kind, &name],
        )
        .await?;
    let administrators: bool = column(&administrators, "named")?;
    let rows = client
        .query(
            "SELECT g.resource_id, r.name AS resource_name, g.access
               FROM grants g JOIN resources r ON r.id = g.resource_id
              WHERE g.kind = $1 AND g.name = $2
              ORDER BY r.name COLLATE \"C\"",
            &[&kind, &name],
        )
        .await?;
    let grants = all::<GrantRow>(&rows)?;
    let rows = client
        .query(
            "SELECT e.application_id, a.name AS application_name, e.list
               FROM application_entries e JOIN applications a ON a.id = e.application_id
              WHERE e.kind = $1 AND e.name = $2
              ORDER BY a.name COLLATE \"C\"",
            &[&kind, &name],
        )
        .await?;
    let lists = all::<ListRow>(&rows)?;
    let mut named_by = NamedBy {
        administrators,
        ..NamedBy::default()
    };
    let mut resource_ids = Vec::with_capacity(grants.len());
    for grant in grants {
        resource_ids.push(grant.resource_id);
        named_by.grants.push(grant.naming);
    }
    let mut application_ids = Vec::with_capacity(lists.len());
    let mut contributing = Vec::new();
    for entry in lists {
        application_ids.push(entry.application_id);
        match entry.list {
            List::Contributors => {
                contributing.push(entry.application_id);
                named_by.contributors.push(entry.application);
            }
            List::SharedWith => named_by.shared_with.push(entry.application),
        }
    }
    resource_ids.sort_unstable();
    resource_ids.dedup();
    application_ids.sort_unstable();
    application_ids.dedup();
    Ok(Naming {
        named_by,
        resource_ids,
        application_ids,
        contributing,
    })
}

/// The members of the Group whose row is `id`, in the order they were
/// added, read on `client`.
async fn members_of<C: Prepared>(client: &C, id: i64) -> Result<Vec<Entry>, DbError> {
    let rows = client
        .query(
            "SELECT m.kind, m.name AS entry_name, u.name AS person_name,
                    u.email AS person_email, dg.display_name AS group_name, m.added_by, m.added_at
               FROM platform_group_members m
               LEFT JOIN users u ON m.kind = 'user' AND u.id = m.name
                  LEFT JOIN directory_groups dg ON m.kind = 'group' AND dg.group_id = m.name
              WHERE m.group_id = $1
              ORDER BY m.id",
            &[&id],
        )
        .await?;
    all(&rows)
}

/// The Group named `name`, read whole on `client`, its row locked as
/// `lock` says.
async fn group_row<C: Prepared>(
    client: &C,
    name: &str,
    lock: RowLock,
) -> Result<Option<GroupRow>, DbError> {
    let row = match lock {
        RowLock::None => {
            client
                .query_opt(
                    "SELECT id, name, description, created_by, created_at
                       FROM platform_groups WHERE name = $1",
                    &[&name],
                )
                .await?
        }
        RowLock::Change => {
            client
                .query_opt(
                    "SELECT id, name, description, created_by, created_at
                       FROM platform_groups WHERE name = $1 FOR NO KEY UPDATE",
                    &[&name],
                )
                .await?
        }
        RowLock::Remove => {
            client
                .query_opt(
                    "SELECT id, name, description, created_by, created_at
                       FROM platform_groups WHERE name = $1 FOR UPDATE",
                    &[&name],
                )
                .await?
        }
    };
    row.as_ref().map(GroupRow::from_row).transpose()
}

/// How a Group's row is locked when it is read.
#[derive(Clone, Copy)]
enum RowLock {
    /// Not: a read.
    None,
    /// For a change of its members or its description.
    Change,
    /// For its removal.
    Remove,
}

/// The Group of `row` whole: its members and what names it.
async fn whole<C: Prepared>(client: &C, row: GroupRow) -> Result<GroupRead, DbError> {
    let members = members_of(client, row.id).await?;
    let named_by = naming(client, row.name.as_str()).await?.named_by;
    Ok(GroupRead {
        name: row.name,
        description: row.description,
        created_by: row.created_by,
        created_at: row.created_at,
        members,
        named_by,
    })
}

/// The two generations of the row every change of the Groups locks first.
struct Generations {
    list: i64,
    groups: i64,
}

impl FromRow for Generations {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            list: column(row, "generation")?,
            groups: column(row, "groups_generation")?,
        })
    }
}

/// How many entries the administrators' list has besides the Group's.
async fn administrators_left<C: Prepared>(
    client: &C,
    kind: EntryKind,
    group: &Group,
) -> Result<i64, DbError> {
    let left = client
        .query_one(
            "SELECT count(*) AS count FROM administrators
              WHERE NOT (kind = $1 AND name = $2)",
            &[&kind, &group.as_str()],
        )
        .await?;
    column(&left, "count")
}

/// Of the Applications `contributing` (by id), those whose Contributors
/// would be left empty without the Group, by name in byte order.
async fn left_without_contributor<C: Prepared>(
    client: &C,
    contributing: &[i64],
    kind: EntryKind,
    group: &Group,
) -> Result<Vec<ApplicationName>, DbError> {
    let rows = client
        .query(
            "SELECT a.name AS application_name FROM applications a
              WHERE a.id = ANY($1)
                AND NOT EXISTS (
                    SELECT 1 FROM application_entries e
                     WHERE e.application_id = a.id AND e.list = 'contributors'
                       AND NOT (e.kind = $2 AND e.name = $3))
              ORDER BY a.name COLLATE \"C\"",
            &[&contributing, &kind, &group.as_str()],
        )
        .await?;
    rows.iter()
        .map(|row| column(row, "application_name"))
        .collect()
}

/// A Resource whose counter a removal raised, and the counter now.
struct Raised {
    id: i64,
    revision: i64,
}

impl FromRow for Raised {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            id: column(row, "id")?,
            revision: column(row, "grants_revision")?,
        })
    }
}

/// The administrators' list's entry naming the Group of the platform
/// `group` (one at most): what a removal refused as `last-administrator`
/// says would have gone.
async fn administrators_entry_of<C: Prepared>(
    client: &C,
    group: &Group,
) -> Result<Vec<Entry>, DbError> {
    let rows = client
        .query(
            "SELECT a.kind, a.name AS entry_name, u.name AS person_name,
                    u.email AS person_email, dg.display_name AS group_name, a.added_by, a.added_at
               FROM administrators a LEFT JOIN users u ON a.kind = 'user' AND u.id = a.name
                  LEFT JOIN directory_groups dg ON a.kind = 'group' AND dg.group_id = a.name
              WHERE a.kind = $1 AND a.name = $2
              ORDER BY a.id",
            &[&EntryKind::PlatformGroup, &group.as_str()],
        )
        .await?;
    all(&rows)
}

/// The generations, their row locked until `client`'s transaction ends.
async fn locked_generations<C: Prepared>(client: &C) -> Result<Generations, DbError> {
    let row = client
        .query_one(
            "SELECT generation, groups_generation FROM administrators_generation
              WHERE id = 1 FOR UPDATE",
            &[],
        )
        .await?;
    Generations::from_row(&row)
}

/// Raises the Groups' generation to `to`, in `client`'s transaction.
async fn raise_groups<C: Prepared>(client: &C, to: i64) -> Result<(), DbError> {
    client
        .execute(
            "UPDATE administrators_generation SET groups_generation = $1 WHERE id = 1",
            &[&to],
        )
        .await?;
    Ok(())
}

/// What a removal may have changed, known before its commit: what is made
/// unknown when the commit's answer is lost.
#[derive(Default)]
struct Touched {
    resource_ids: Vec<i64>,
    lists: Option<BoundLists>,
    /// The generation of the administrators' list it was writing, when it
    /// took the list's entry.
    list: Option<i64>,
}

/// What a removal committed, to put in memory.
struct Committed {
    group: GroupRead,
    groups_from: i64,
    groups_to: i64,
    list: Option<ListAfter>,
    gone: Vec<GrantGone>,
    lists: BoundLists,
}

/// The administrators' list as a removal left it.
struct ListAfter {
    generation: i64,
    named: Vec<Named>,
}

/// A removal in its transaction: committed, or refused (rolled back).
enum Removing {
    Committed(Box<Committed>),
    Refused(Removed),
}

/// A change of members in its transaction.
enum Changing {
    Committed {
        group: Box<GroupRead>,
        added: Vec<Entry>,
        removed: Vec<Entry>,
        moved: Option<Moved>,
    },
    Refused(MembersChanged),
}

/// The Groups' generation a change moved, and the members by id of the
/// one Group it changed.
struct Moved {
    from: i64,
    to: i64,
    users: Vec<String>,
}

impl Groups {
    pub fn new(
        database: Arc<PlatformDatabase>,
        administrators: Arc<Administrators>,
        resources: Arc<Resources>,
        registry: Arc<Registry>,
    ) -> Self {
        Self {
            database,
            administrators,
            resources,
            registry,
        }
    }

    /// Every Group of the platform, by name in byte order, with how many
    /// members each has.
    pub async fn list(&self) -> Result<Vec<Summary>, DbError> {
        self.database
            .pool()
            .run(async |client: &mut Client| {
                let rows = client
                    .query(
                        "SELECT g.name, g.description,
                                (SELECT count(*) FROM platform_group_members m
                                  WHERE m.group_id = g.id) AS members
                           FROM platform_groups g
                          ORDER BY g.name COLLATE \"C\"",
                        &[],
                    )
                    .await?;
                all(&rows)
            })
            .await
    }

    /// The Group named `name`, whole; `None` when there is none.
    pub async fn read(&self, name: &str) -> Result<Option<GroupRead>, DbError> {
        self.database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                // One snapshot for the three reads: the Group, its members
                // and what names it as of one moment, so that a page or an
                // answer never shows a member added after an entry it does
                // not show, or a Group removed between two of the reads.
                // Read only, it never waits on a write and never fails for
                // one.
                transaction
                    .batch_execute("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
                    .await?;
                let Some(row) = group_row(&transaction, name, RowLock::None).await? else {
                    return Ok(None);
                };
                let read = whole(&transaction, row).await?;
                transaction.commit().await?;
                Ok(Some(read))
            })
            .await
    }

    /// Makes the Group `name` with `description`, by `by`: no member, and
    /// nothing names it. Counted under the generations' lock, so that two
    /// at once cannot both find room at the bound.
    pub async fn create(
        &self,
        name: &Group,
        description: &Description,
        by: &str,
    ) -> Result<Made, DbError> {
        let made = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                locked_generations(&transaction).await?;
                let counted = transaction
                    .query_one("SELECT count(*) AS count FROM platform_groups", &[])
                    .await?;
                let count: i64 = column(&counted, "count")?;
                let inserted = transaction
                    .query_opt(
                        "INSERT INTO platform_groups (name, description, created_by)
                         VALUES ($1, $2, $3)
                         ON CONFLICT (name) DO NOTHING
                         RETURNING id, name, description, created_by, created_at",
                        &[&name.as_str(), &description.as_str(), &by],
                    )
                    .await?;
                let Some(inserted) = inserted else {
                    return Ok(Made::NameTaken);
                };
                if count >= MAX_GROUPS {
                    return Ok(Made::TooMany);
                }
                let row = GroupRow::from_row(&inserted)?;
                let read = whole(&transaction, row).await?;
                transaction.commit().await?;
                Ok(Made::Made(Box::new(read)))
            })
            .await?;
        if let Made::Made(group) = &made {
            log::report(&GroupCreated {
                group: group.name.as_str(),
                by,
            });
        }
        Ok(made)
    }

    /// Describes the Group `name` again, by `by`.
    pub async fn describe(
        &self,
        name: &str,
        description: &Description,
        by: &str,
    ) -> Result<Described, DbError> {
        let described = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let Some(row) = group_row(&transaction, name, RowLock::Change).await? else {
                    return Ok(Described::NotFound);
                };
                let change = if row.description == *description {
                    DescriptionChange::Same
                } else {
                    transaction
                        .execute(
                            "UPDATE platform_groups SET description = $2 WHERE id = $1",
                            &[&row.id, &description.as_str()],
                        )
                        .await?;
                    DescriptionChange::Changed
                };
                let row = GroupRow {
                    description: description.clone(),
                    ..row
                };
                let read = whole(&transaction, row).await?;
                transaction.commit().await?;
                Ok(Described::Described {
                    group: Box::new(read),
                    change,
                })
            })
            .await?;
        if let Described::Described {
            group,
            change: DescriptionChange::Changed,
        } = &described
        {
            log::report(&GroupChanged {
                group: group.name.as_str(),
                by,
            });
        }
        Ok(described)
    }

    /// Changes the members of the Group `name`, by `by`, whole or not at
    /// all: in memory before this answers.
    pub async fn change_members(
        &self,
        name: &str,
        change: Change,
        by: &str,
    ) -> Result<MembersChanged, DbError> {
        let changing = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let generations = locked_generations(&transaction).await?;
                let Some(row) = group_row(&transaction, name, RowLock::Change).await? else {
                    return Ok(Changing::Refused(MembersChanged::NotFound));
                };
                let mut add: Vec<Named> = Vec::with_capacity(change.add.len());
                for asked in change.add {
                    match asked {
                        Asked::Entry(named) => add.push(named),
                        Asked::Email(email) => match person_of(&transaction, &email).await? {
                            Person::One(named) => add.push(named),
                            Person::Several => {
                                return Ok(Changing::Refused(MembersChanged::AmbiguousEmail(
                                    email,
                                )));
                            }
                            Person::Nobody => match Address::from_owned(email) {
                                Ok(address) => add.push(Named::Pending(address)),
                                Err(_) => {
                                    return Err(DbError::unexpected(
                                        "an address no reader lets through",
                                    ));
                                }
                            },
                        },
                    }
                }
                let mut remove: Vec<Named> = Vec::with_capacity(change.remove.len());
                for asked in change.remove {
                    match asked {
                        Asked::Entry(named) => remove.push(named),
                        Asked::Email(email) => {
                            match person_of(&transaction, &email).await? {
                                Person::One(named) => remove.push(named),
                                Person::Several => {
                                    return Ok(Changing::Refused(
                                        MembersChanged::AmbiguousEmail(email),
                                    ));
                                }
                                Person::Nobody => {}
                            }
                            if let Ok(address) = Address::from_owned(email) {
                                remove.push(Named::Pending(address));
                            }
                        }
                    }
                }
                // At most 100 by 100.
                if let Some(same) = add.iter().find(|a| remove.contains(a)) {
                    return Ok(Changing::Refused(MembersChanged::SameInBoth(
                        same.stored_name().to_owned(),
                    )));
                }
                let removed = if remove.is_empty() {
                    Vec::new()
                } else {
                    let kinds: Vec<EntryKind> = remove.iter().map(Named::stored_kind).collect();
                    let names: Vec<&str> = remove.iter().map(Named::stored_name).collect();
                    let rows = transaction
                        .query(
                            "WITH asked AS (SELECT * FROM unnest($2::text[], $3::text[]) AS t (kind, name)),
                                 gone AS (
                                    DELETE FROM platform_group_members m USING asked
                                    WHERE m.group_id = $1 AND m.kind = asked.kind
                                      AND (m.name = asked.name
                                           OR (m.kind = 'email' AND lower(m.name) = lower(asked.name)))
                                    RETURNING m.id, m.kind, m.name, m.added_by, m.added_at
                                 )
                             SELECT g.kind, g.name AS entry_name, u.name AS person_name,
                                    u.email AS person_email, dg.display_name AS group_name, g.added_by, g.added_at
                               FROM gone g LEFT JOIN users u ON g.kind = 'user' AND u.id = g.name
                  LEFT JOIN directory_groups dg ON g.kind = 'group' AND dg.group_id = g.name
                              ORDER BY g.id",
                            &[&row.id, &kinds, &names],
                        )
                        .await?;
                    all::<Entry>(&rows)?
                };
                let added = if add.is_empty() {
                    Vec::new()
                } else {
                    let kinds: Vec<EntryKind> = add.iter().map(Named::stored_kind).collect();
                    let names: Vec<&str> = add.iter().map(Named::stored_name).collect();
                    let rows = transaction
                        .query(
                            "WITH added AS (
                                INSERT INTO platform_group_members (group_id, kind, name, added_by)
                                SELECT $1, t.kind, t.name, $4
                                FROM unnest($2::text[], $3::text[]) WITH ORDINALITY AS t (kind, name, n)
                                ORDER BY t.n
                                ON CONFLICT DO NOTHING
                                RETURNING id, kind, name, added_by, added_at
                             )
                             SELECT a.kind, a.name AS entry_name, u.name AS person_name,
                                    u.email AS person_email, dg.display_name AS group_name, a.added_by, a.added_at
                               FROM added a LEFT JOIN users u ON a.kind = 'user' AND u.id = a.name
                  LEFT JOIN directory_groups dg ON a.kind = 'group' AND dg.group_id = a.name
                              ORDER BY a.id",
                            &[&row.id, &kinds, &names, &by],
                        )
                        .await?;
                    all::<Entry>(&rows)?
                };
                let counted = transaction
                    .query_one(
                        "SELECT count(*) AS count FROM platform_group_members WHERE group_id = $1",
                        &[&row.id],
                    )
                    .await?;
                let count: i64 = column(&counted, "count")?;
                if count > MAX_MEMBERS {
                    return Ok(Changing::Refused(MembersChanged::TooMany(added)));
                }
                let moved = if added.is_empty() && removed.is_empty() {
                    None
                } else {
                    let to = generations.groups.saturating_add(1);
                    raise_groups(&transaction, to).await?;
                    Some(Moved {
                        from: generations.groups,
                        to,
                        users: users_of(&transaction, row.id).await?,
                    })
                };
                let read = whole(&transaction, row).await?;
                transaction.commit().await?;
                Ok(Changing::Committed {
                    group: Box::new(read),
                    added,
                    removed,
                    moved,
                })
            })
            .await;
        match changing {
            Ok(Changing::Committed {
                group,
                added,
                removed,
                moved,
            }) => {
                if let Some(moved) = moved {
                    let name = group.name.as_str();
                    self.administrators
                        .groups_changed(moved.from, moved.to, |members| {
                            members.with_group(name, moved.users.iter().map(String::as_str))
                        });
                    log::report(&GroupMembersChanged {
                        group: name,
                        by,
                        added: added.iter().map(EntryView::of).collect(),
                        removed: removed.iter().map(EntryView::of).collect(),
                    });
                }
                Ok(MembersChanged::Changed {
                    group,
                    added,
                    removed,
                })
            }
            Ok(Changing::Refused(refused)) => Ok(refused),
            Err(error) => {
                // The commit may have happened without its answer.
                self.administrators.groups_lost();
                Err(error)
            }
        }
    }

    /// Removes the Group `name`, by `by`, with every entry that names it,
    /// in one transaction: in every memory before this answers.
    pub async fn remove(&self, name: &str, by: &str) -> Result<Removed, DbError> {
        let mut touched = Touched::default();
        let removing = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let generations = locked_generations(&transaction).await?;
                let Some(row) = group_row(&transaction, name, RowLock::Remove).await? else {
                    return Ok(Removing::Refused(Removed::NotFound));
                };
                let group_name = row.name.as_str().to_owned();
                // No entry naming it can be written from here on (its row
                // is held), so what names it now is all there will be.
                let first = naming(&transaction, &group_name).await?;
                if !first.resource_ids.is_empty() {
                    transaction
                        .query(
                            "SELECT id FROM resources WHERE id = ANY($1) ORDER BY id FOR NO KEY UPDATE",
                            &[&first.resource_ids],
                        )
                        .await?;
                }
                if !first.application_ids.is_empty() {
                    transaction
                        .query(
                            "SELECT id FROM applications WHERE id = ANY($1) ORDER BY id FOR UPDATE",
                            &[&first.application_ids],
                        )
                        .await?;
                }
                // Read again under the locks: an entry taken away meanwhile
                // is not there to remove.
                let naming = naming(&transaction, &group_name).await?;
                let kind = EntryKind::PlatformGroup;
                if naming.named_by.administrators
                    && administrators_left(&transaction, kind, &row.name).await? == 0
                {
                    let entries = administrators_entry_of(&transaction, &row.name).await?;
                    return Ok(Removing::Refused(Removed::LastAdministrator(entries)));
                }
                if !naming.contributing.is_empty() {
                    let left =
                        left_without_contributor(&transaction, &naming.contributing, kind, &row.name)
                            .await?;
                    if !left.is_empty() {
                        return Ok(Removing::Refused(Removed::LastContributor(left)));
                    }
                }
                let members = members_of(&transaction, row.id).await?;
                let group = GroupRead {
                    name: row.name,
                    description: row.description,
                    created_by: row.created_by,
                    created_at: row.created_at,
                    members,
                    // Copied once a removal: what the answer and the record
                    // say, beside what is removed by it.
                    named_by: naming.named_by.clone(),
                };
                // The administrators' entry.
                let list = if naming.named_by.administrators {
                    touched.list = Some(generations.list);
                    transaction
                        .execute(
                            "DELETE FROM administrators WHERE kind = $1 AND name = $2",
                            &[&kind, &group_name],
                        )
                        .await?;
                    let generation = generations.list.saturating_add(1);
                    transaction
                        .execute(
                            "UPDATE administrators_generation SET generation = $1 WHERE id = 1",
                            &[&generation],
                        )
                        .await?;
                    Some(ListAfter {
                        generation,
                        named: crate::who::administrators_named(&transaction).await?,
                    })
                } else {
                    None
                };
                // Each Grant, as a revoke takes it: the Resource's counter
                // raised from the one sequence.
                touched.resource_ids.clone_from(&naming.resource_ids);
                // Two statements for every Resource at once.
                let gone = if naming.resource_ids.is_empty() {
                    Vec::new()
                } else {
                    transaction
                        .execute(
                            "DELETE FROM grants WHERE resource_id = ANY($1) AND kind = $2 AND name = $3",
                            &[&naming.resource_ids, &kind, &group_name],
                        )
                        .await?;
                    let raised = transaction
                        .query(
                            "UPDATE resources SET grants_revision = nextval('grant_revisions')
                              WHERE id = ANY($1)
                             RETURNING id, grants_revision",
                            &[&naming.resource_ids],
                        )
                        .await?;
                    all::<Raised>(&raised)?
                        .into_iter()
                        .map(|raised| GrantGone {
                            resource_id: raised.id,
                            revision: raised.revision,
                        })
                        .collect()
                };
                // Each entry of an Application's lists.
                let lists = if naming.application_ids.is_empty() {
                    BoundLists::default()
                } else {
                    transaction
                        .execute(
                            "DELETE FROM application_entries WHERE kind = $1 AND name = $2",
                            &[&kind, &group_name],
                        )
                        .await?;
                    transaction
                        .execute(
                            "UPDATE applications SET lists_generation = lists_generation + 1
                              WHERE id = ANY($1)",
                            &[&naming.application_ids],
                        )
                        .await?;
                    Registry::lists_bound(&transaction, &naming.application_ids).await?
                };
                let lists = touched.lists.insert(lists);
                transaction
                    .execute("DELETE FROM platform_groups WHERE id = $1", &[&row.id])
                    .await?;
                let groups_to = generations.groups.saturating_add(1);
                raise_groups(&transaction, groups_to).await?;
                transaction.commit().await?;
                Ok(Removing::Committed(Box::new(Committed {
                    group,
                    groups_from: generations.groups,
                    groups_to,
                    list,
                    gone,
                    lists: std::mem::take(lists),
                })))
            })
            .await;
        match removing {
            Ok(Removing::Committed(committed)) => {
                let Committed {
                    group,
                    groups_from,
                    groups_to,
                    list,
                    gone,
                    lists,
                } = *committed;
                let name = group.name.as_str();
                self.administrators
                    .groups_changed(groups_from, groups_to, |members| {
                        members.without_group(name)
                    });
                if let Some(list) = list {
                    self.administrators
                        .list_changed(list.generation, list.named);
                }
                self.resources
                    .holder_removed(&Named::PlatformGroup(group.name.clone()), &gone);
                self.registry.bound(lists);
                log::report(&GroupRemoved {
                    group: name,
                    by,
                    named_by: &group.named_by,
                });
                Ok(Removed::Removed(Box::new(group)))
            }
            Ok(Removing::Refused(refused)) => Ok(refused),
            Err(error) => {
                // The commit may have happened without its answer: what it
                // was changing is unknown in each memory until read again.
                self.administrators.groups_lost();
                if touched.list.is_some() {
                    self.administrators.lost();
                }
                self.resources.removal_lost(&touched.resource_ids);
                if let Some(lists) = &touched.lists {
                    self.registry.binding_lost(lists);
                }
                Err(error)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_names_a_group_by_default() {
        assert!(NamedBy::default().is_empty());
        let named = NamedBy {
            administrators: true,
            ..NamedBy::default()
        };
        assert!(!named.is_empty());
    }
}
