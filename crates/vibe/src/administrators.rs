//! The administrators' list (blackbox/CONTRACT.md, "The administrators'
//! list, and Group information that is missing"; ADR 0025): who is a
//! Platform administrator, one list in the platform database of people
//! (by id), Groups, and addresses of people who have not signed in yet,
//! each entry a [`crate::who::Named`].
//!
//! **The list is the database's; the program follows it.** Memory holds
//! what each entry names, with the list's generation (one row,
//! `administrators_generation`, raised under its row lock by every write
//! that changes the list, in the write's transaction). Who is a Platform
//! administrator is decided from memory at each request
//! ([`Administrators::standing`]): a read lock and a pass over at most 100
//! entries, nothing asked of the database.
//!
//! - A change this program makes (the API, the Dashboard, connecting
//!   OIDC, a binding at a sign-in) is put in memory once it is committed,
//!   with the list as the transaction left it: it holds from the next
//!   request.
//! - A change another process makes (`vibe setup administrator` on the
//!   installation's host) is found by the [`Follower`], which reads the
//!   generation every [`FOLLOW_EVERY`] and the list when it moved: it holds
//!   within that time and the read's.
//! - **A write whose answer is lost** (blackbox/CONTRACT.md, "A write whose
//!   answer is lost") makes memory unknown at once, and the follower is
//!   woken. While it is unknown, nobody is decided a Platform administrator
//!   or not ([`Standing::NotKnown`], answered `503`; the stand-in's Group
//!   still decides, as it is no part of the list). The follower reads the
//!   generation `FOR SHARE NOWAIT`: a write still on its way holds the row's
//!   lock (it took it first, and its answer for it came), so it is waited
//!   out, never read past. The rule is the registry's, made simpler: one
//!   list, one generation.
//!
//! **The Groups of the platform and their members are followed by the same
//! row, the same follower and the same rule** (crate::platform_groups): a
//! second generation in the row (`groups_generation`), raised under the
//! same lock by every write of a Group or its members; the follower reads
//! both generations in one look, and each list again when its own moved. A
//! write of the Groups whose answer is lost makes their memory unknown and
//! wakes the follower, as for the list. The Groups are in this one memory
//! rather than a third mechanism because the administrators' list names
//! them: who is a Platform administrator is decided from both, under one
//! follower that cannot have read one without the other's lock.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::log;
use crate::platform_db::{
    Client, DbError, FromRow, PendingWrite, PlatformDatabase, Prepared, all, column,
};
use crate::platform_groups::{Followed, GroupsMemory, Held, Losses, Reach, Taken, members_of_all};
use crate::task::OwnedTask;
use crate::user::{ProviderGroup, User, UserId};
use crate::who::{
    Address, Asked, Entry, EntryKind, EntryView, GroupsBound, Named, Person, administrators_named,
    person_of, unknown_group,
};

/// The longest a request for Platform administrators reads or writes the
/// platform database (blackbox/CONTRACT.md, "What Platform administrators
/// see and stop: Bounds and costs").
pub(crate) const ADMIN_READ_TIME: Duration = Duration::from_secs(10);

/// The most entries the list holds.
pub const MAX_ADMINISTRATORS: i64 = 100;

/// How often the follower reads the list's generation: a change made by
/// another process holds within this and the read's time (the contract
/// gives 5 seconds; chosen by the agent).
pub const FOLLOW_EVERY: Duration = Duration::from_secs(1);

/// How often the follower looks while memory does not know the list or
/// the Groups of the platform: a write whose answer was lost is read soon
/// after its commit lands (chosen by the agent: ten looks a second, each
/// one statement that does not wait for a lock).
pub const FOLLOW_UNKNOWN_EVERY: Duration = Duration::from_millis(100);

words! {
    /// Who added an entry, when it was not a User: `added_by`'s words.
    AddedBy {
        /// While OIDC was connected with the setup credential.
        SetupCredential => "setup-credential",
        /// With the command on the installation's host.
        Host => "host",
        /// The Group of an installation connected before the list.
        Upgrade => "upgrade",
    }
}

/// Who changes the list.
#[derive(Clone, Copy, Debug)]
pub enum By<'a> {
    /// A Platform administrator (or a User connecting OIDC).
    User(&'a UserId),
    /// One of the words.
    Agent(AddedBy),
}

impl By<'_> {
    /// `added_by` as stored.
    pub fn text(&self) -> &str {
        match self {
            Self::User(id) => id.as_str(),
            Self::Agent(word) => word.word(),
        }
    }
}

/// Whether a User is a Platform administrator now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    Administrator,
    NotAnAdministrator,
    /// Memory does not know the list now (a write's answer was lost): the
    /// request is answered `503`.
    NotKnown,
}

/// A gate's one decision for the signed-in User. Commands take only a
/// borrowed approval and derive the actor from it.
#[derive(Debug)]
pub(crate) enum Admission {
    Approved(Approval),
    NotAnAdministrator,
    NotKnown,
}

#[derive(Clone, Debug)]
pub(crate) struct Approval(UserId);

impl Approval {
    pub(crate) fn actor(&self) -> &UserId {
        &self.0
    }
}

/// The list in memory, followed from the platform database.
pub struct Administrators {
    database: Arc<PlatformDatabase>,
    held: Followed<[Named]>,
    /// The Groups of the platform and their members, followed by the same
    /// row and the same follower.
    groups: Arc<GroupsMemory>,
    /// Wakes the follower at once when memory became unknown.
    wake: Notify,
}

/// The whole list under the generation lock. A delayed confirmation cannot
/// put an old list back over a loss reported since we released that lock.
pub(crate) struct PendingList<'a> {
    administrators: &'a Administrators,
    generation: i64,
    named: Arc<[Named]>,
    before: Losses,
}

impl PendingList<'_> {
    pub(crate) fn publish(self) {
        if let Taken::LostMeanwhile =
            self.administrators
                .held
                .take(self.generation, self.named, self.before)
        {
            self.administrators.wake.notify_one();
        }
    }
}

/// The task that follows the list: owned by whoever started the program;
/// dropping it ends the task.
pub struct Follower {
    _task: OwnedTask,
}

/// The list loaded, and the task that follows it.
pub struct Loaded {
    pub administrators: Arc<Administrators>,
    pub follower: Follower,
}

/// A change of the list: made whole or not at all.
#[derive(Debug, Default)]
pub struct Change {
    pub add: Vec<Asked>,
    pub remove: Vec<Asked>,
}

/// What a change came to, in its transaction: made (the caller commits and
/// puts it in memory), or refused (nothing is committed).
#[derive(Debug)]
pub enum Applied {
    Made(Made),
    /// More than one person has this address.
    AmbiguousEmail(String),
    /// An address named that is none (the readers refuse it before).
    NotAnAddress,
    /// The same entry in `add` and in `remove`, once addresses are
    /// resolved.
    SameInBoth(String),
    /// The list would be left empty: the entries the change removed.
    LastAdministrator(Vec<Entry>),
    /// More than [`MAX_ADMINISTRATORS`] after the change: the entries it
    /// added.
    TooMany(Vec<Entry>),
    /// A Group of the platform named that is not there.
    UnknownGroup(Named),
    /// The list would be empty (a connection that names nobody over an
    /// empty list).
    NoAdministrator,
}

/// A change made: the list after, and what it added and removed, each as
/// kept, in the list's order; the generation it left.
#[derive(Debug)]
pub struct Made {
    pub generation: i64,
    pub list: Vec<Entry>,
    pub added: Vec<Entry>,
    pub removed: Vec<Entry>,
}

impl Made {
    /// Whether it changed anything.
    pub fn changed(&self) -> bool {
        !self.added.is_empty() || !self.removed.is_empty()
    }

    /// What each entry names now, in order: what memory decides by.
    fn named(&self) -> Arc<[Named]> {
        // Copied once a change, at most 100 entries: memory keeps its own.
        self.list.iter().map(|e| e.named.clone()).collect()
    }

    /// The `administrators-changed` record, when the change changed
    /// something (the command on the host writes none: it is not the
    /// program's).
    pub fn report(&self, by: &str) {
        if self.changed() {
            log::report(&AdministratorsChanged {
                by,
                added: self.added.iter().map(EntryView::of).collect(),
                removed: self.removed.iter().map(EntryView::of).collect(),
            });
        }
    }
}

/// When a change is refused for leaving the list empty.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Empty {
    /// A change of the list: `last-administrator`, with what it removed.
    LastAdministrator,
    /// A connection: `no-administrator`.
    NoAdministrator,
}

log::record_type! {
    /// The administrators' list was changed (not by the command on the
    /// host): by whom, and the entries added and removed, as kept.
    AdministratorsChanged<'a> = "administrators-changed", Info {
        by: &'a str,
        added: Vec<EntryView<'a>>,
        removed: Vec<EntryView<'a>>,
    }
}

/// `GET /v1/administrators`, and what the tool reads of it.
#[derive(Debug, Serialize, Deserialize)]
pub struct ListView<'a> {
    pub administrators: Vec<EntryView<'a>>,
}

impl<'a> ListView<'a> {
    pub fn of(list: &'a [Entry]) -> Self {
        Self {
            administrators: list.iter().map(EntryView::of).collect(),
        }
    }
}

/// `POST /v1/administrators`: the list after, and what the change added and
/// removed, as kept; and what the tool reads of it.
#[derive(Debug, Serialize, Deserialize)]
pub struct ChangedView<'a> {
    pub administrators: Vec<EntryView<'a>>,
    pub added: Vec<EntryView<'a>>,
    pub removed: Vec<EntryView<'a>>,
}

impl<'a> ChangedView<'a> {
    pub fn of(made: &'a Made) -> Self {
        Self {
            administrators: made.list.iter().map(EntryView::of).collect(),
            added: made.added.iter().map(EntryView::of).collect(),
            removed: made.removed.iter().map(EntryView::of).collect(),
        }
    }
}

/// `vibe setup administrator --json`: the list after, and what it added.
#[derive(Debug, Serialize, Deserialize)]
pub struct AddedView<'a> {
    pub administrators: Vec<EntryView<'a>>,
    pub added: Vec<EntryView<'a>>,
}

impl<'a> AddedView<'a> {
    pub fn of(made: &'a Made) -> Self {
        Self {
            administrators: made.list.iter().map(EntryView::of).collect(),
            added: made.added.iter().map(EntryView::of).collect(),
        }
    }
}

/// What each entry of the list names, in order, read on `client`.
async fn named_of<C: Prepared>(client: &C) -> Result<Arc<[Named]>, DbError> {
    Ok(administrators_named(client).await?.into())
}

/// Every entry of the list as kept, in order, read on `client`.
pub async fn entries_of<C: Prepared>(client: &C) -> Result<Vec<Entry>, DbError> {
    let rows = client
        .query(
            "SELECT a.kind, a.name AS entry_name, u.name AS person_name,
                    u.email AS person_email, dg.display_name AS group_name, a.added_by, a.added_at
               FROM administrators a LEFT JOIN users u ON a.kind = 'user' AND u.id = a.name
                  LEFT JOIN directory_groups dg ON a.kind = 'group' AND dg.group_id = a.name
              ORDER BY a.id",
            &[],
        )
        .await?;
    all(&rows)
}

/// The kinds and the names of `entries`, as two arrays for `unnest`.
fn arrays(entries: &[Named]) -> (Vec<EntryKind>, Vec<&str>) {
    (
        entries.iter().map(Named::stored_kind).collect(),
        entries.iter().map(Named::stored_name).collect(),
    )
}

/// Makes `change` in `client`'s transaction, which the caller commits only
/// when it is [`Applied::Made`]: the list's lock row first, every address
/// resolved (a person known by it is their entry; an unknown one added is
/// kept pending; one removed takes the person's entry and the pending
/// entry of the address), then what is removed, then what is added, then
/// the list counted. The one writer of the list: the API, the Dashboard,
/// a connection and the command on the host all come here.
pub async fn apply<C: Prepared>(
    client: &C,
    by: By<'_>,
    change: Change,
    empty: Empty,
) -> Result<Applied, DbError> {
    let generation = locked_generation(client).await?;
    // A Group of the platform that does not exist is refused where it is
    // added and where it is taken away alike.
    if let Some(unknown) = unknown_group(
        client,
        change
            .add
            .iter()
            .chain(&change.remove)
            .filter_map(|asked| match asked {
                Asked::Entry(named) => Some(named),
                Asked::Email(_) => None,
            }),
    )
    .await?
    {
        return Ok(Applied::UnknownGroup(unknown));
    }
    let mut add: Vec<Named> = Vec::with_capacity(change.add.len());
    for asked in change.add {
        match asked {
            Asked::Entry(named) => add.push(named),
            Asked::Email(email) => match person_of(client, &email).await? {
                Person::One(named) => add.push(named),
                Person::Several => return Ok(Applied::AmbiguousEmail(email)),
                Person::Nobody => match Address::from_owned(email) {
                    Ok(address) => add.push(Named::Pending(address)),
                    Err(_) => return Ok(Applied::NotAnAddress),
                },
            },
        }
    }
    let mut remove: Vec<Named> = Vec::with_capacity(change.remove.len());
    for asked in change.remove {
        match asked {
            Asked::Entry(named) => remove.push(named),
            Asked::Email(email) => {
                match person_of(client, &email).await? {
                    Person::One(named) => remove.push(named),
                    Person::Several => return Ok(Applied::AmbiguousEmail(email)),
                    Person::Nobody => {}
                }
                if let Ok(address) = Address::from_owned(email) {
                    remove.push(Named::Pending(address));
                }
            }
        }
    }
    // The same entry on both sides can only come of an address (the
    // readers refuse it otherwise): a person by their id on one side and
    // by address on the other. At most 100 by 100.
    if let Some(same) = add.iter().find(|a| remove.contains(a)) {
        return Ok(Applied::SameInBoth(same.stored_name().to_owned()));
    }
    let removed = if remove.is_empty() {
        Vec::new()
    } else {
        let (kinds, names) = arrays(&remove);
        let rows = client
            .query(
                "WITH asked AS (SELECT * FROM unnest($1::text[], $2::text[]) AS t (kind, name)),
                     gone AS (
                        DELETE FROM administrators a USING asked
                        WHERE a.kind = asked.kind
                          AND (a.name = asked.name
                               OR (a.kind = 'email' AND lower(a.name) = lower(asked.name)))
                        RETURNING a.id, a.kind, a.name, a.added_by, a.added_at
                     )
                 SELECT g.kind, g.name AS entry_name, u.name AS person_name,
                        u.email AS person_email, dg.display_name AS group_name, g.added_by, g.added_at
                   FROM gone g LEFT JOIN users u ON g.kind = 'user' AND u.id = g.name
                  LEFT JOIN directory_groups dg ON g.kind = 'group' AND dg.group_id = g.name
                  ORDER BY g.id",
                &[&kinds, &names],
            )
            .await?;
        all::<Entry>(&rows)?
    };
    let added = if add.is_empty() {
        Vec::new()
    } else {
        let (kinds, names) = arrays(&add);
        let by_text = by.text();
        let rows = client
            .query(
                "WITH added AS (
                    INSERT INTO administrators (kind, name, added_by)
                    SELECT t.kind, t.name, $3
                    FROM unnest($1::text[], $2::text[]) WITH ORDINALITY AS t (kind, name, n)
                    ORDER BY t.n
                    ON CONFLICT DO NOTHING
                    RETURNING id, kind, name, added_by, added_at
                 )
                 SELECT a.kind, a.name AS entry_name, u.name AS person_name,
                        u.email AS person_email, dg.display_name AS group_name, a.added_by, a.added_at
                   FROM added a LEFT JOIN users u ON a.kind = 'user' AND u.id = a.name
                  LEFT JOIN directory_groups dg ON a.kind = 'group' AND dg.group_id = a.name
                  ORDER BY a.id",
                &[&kinds, &names, &by_text],
            )
            .await?;
        all::<Entry>(&rows)?
    };
    let counted = counted(client).await?;
    if counted == 0 {
        match empty {
            Empty::LastAdministrator if !removed.is_empty() => {
                return Ok(Applied::LastAdministrator(removed));
            }
            Empty::LastAdministrator => {}
            Empty::NoAdministrator => return Ok(Applied::NoAdministrator),
        }
    }
    if counted > MAX_ADMINISTRATORS {
        return Ok(Applied::TooMany(added));
    }
    let generation = if added.is_empty() && removed.is_empty() {
        generation
    } else {
        let next = generation.saturating_add(1);
        client
            .execute(
                "UPDATE administrators_generation SET generation = $1 WHERE id = 1",
                &[&next],
            )
            .await?;
        next
    };
    let list = entries_of(client).await?;
    Ok(Applied::Made(Made {
        generation,
        list,
        added,
        removed,
    }))
}

/// The list's generation, its row locked until `client`'s transaction ends:
/// every change of the list takes this lock first.
async fn locked_generation<C: Prepared>(client: &C) -> Result<i64, DbError> {
    let row = client
        .query_one(
            "SELECT generation FROM administrators_generation WHERE id = 1 FOR UPDATE",
            &[],
        )
        .await?;
    column(&row, "generation")
}

/// How many entries the list has, read on `client`.
async fn counted<C: Prepared>(client: &C) -> Result<i64, DbError> {
    let row = client
        .query_one("SELECT count(*) AS count FROM administrators", &[])
        .await?;
    column(&row, "count")
}

/// Whether the list has no entry, read on `client`: a connection that
/// names nobody is refused before the provider is asked.
pub async fn is_empty<C: Prepared>(client: &C) -> Result<bool, DbError> {
    let row = client
        .query_one(
            "SELECT NOT EXISTS (SELECT 1 FROM administrators) AS empty",
            &[],
        )
        .await?;
    column(&row, "empty")
}

/// `vibe setup administrator`: `add` added by `host` in a transaction of its
/// own on `database`, committed only when made. It never removes. A running
/// program follows it through the list's generation.
pub async fn add_on_host(database: &PlatformDatabase, add: Vec<Asked>) -> Result<Applied, DbError> {
    database
        .pool()
        .run(async |client: &mut Client| {
            let transaction = client.transaction().await?;
            let change = Change {
                add,
                remove: Vec::new(),
            };
            let applied = apply(
                &transaction,
                By::Agent(AddedBy::Host),
                change,
                Empty::LastAdministrator,
            )
            .await?;
            if let Applied::Made(_) = &applied {
                transaction.commit().await?;
            }
            Ok(applied)
        })
        .await
}

/// The two generations of the row, as one look reads them.
struct Generations {
    list: i64,
    groups: i64,
}

impl FromRow for Generations {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            list: column(row, "generation")?,
            groups: column(row, "groups_generation")?,
        })
    }
}

impl Administrators {
    /// The list and the Groups of the platform read from the platform
    /// database, and their follower started.
    pub async fn load(database: Arc<PlatformDatabase>) -> Result<Loaded, DbError> {
        let (generations, named, members) = database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let row = transaction
                    .query_one(
                        "SELECT generation, groups_generation FROM administrators_generation
                          WHERE id = 1 FOR SHARE",
                        &[],
                    )
                    .await?;
                let generations = Generations::from_row(&row)?;
                let named = named_of(&transaction).await?;
                let members = members_of_all(&transaction).await?;
                transaction.commit().await?;
                Ok((generations, named, members))
            })
            .await?;
        let administrators = Arc::new(Self {
            database,
            held: Followed::new(generations.list, named),
            groups: Arc::new(GroupsMemory::new(generations.groups, members)),
            wake: Notify::new(),
        });
        let task = OwnedTask::spawn(follow(Arc::clone(&administrators)));
        Ok(Loaded {
            administrators,
            follower: Follower { _task: task },
        })
    }

    pub(crate) fn admit(&self, user: &User, stand_in: Option<&ProviderGroup<'_>>) -> Admission {
        match self.standing(user, stand_in) {
            // The gate keeps the User for the page or API record. Only
            // administrator requests need a separate id for commands.
            Standing::Administrator => Admission::Approved(Approval(user.id.clone())),
            Standing::NotAnAdministrator => Admission::NotAnAdministrator,
            Standing::NotKnown => Admission::NotKnown,
        }
    }

    /// Whether `user` is a Platform administrator now: their id is on the
    /// list, or one of their Groups as last read; with the stand-in, also
    /// when one of their stated Groups is `stand_in`'s
    /// (`--administrators-group`). The one decision, at each request.
    pub fn standing(&self, user: &User, stand_in: Option<&ProviderGroup<'_>>) -> Standing {
        if stand_in.is_some_and(|group| user.is_in(group)) {
            return Standing::Administrator;
        }
        let membership = self.groups.now();
        let person = membership.person(user.id.as_str());
        match &*self.held.read() {
            Held::Known { value: named, .. } => {
                // An entry that names them decides; one naming a Group of
                // the platform whose members memory does not know leaves it
                // unknown, unless another names them.
                let mut unknown = false;
                for entry in named.iter() {
                    match entry.reach(user, person) {
                        Reach::In => return Standing::Administrator,
                        Reach::Unknown => unknown = true,
                        Reach::Out => {}
                    }
                }
                if unknown {
                    Standing::NotKnown
                } else {
                    Standing::NotAnAdministrator
                }
            }
            Held::Unknown => Standing::NotKnown,
        }
    }

    /// The Groups of the platform in memory: what every decision takes a
    /// membership of.
    pub fn groups(&self) -> &Arc<GroupsMemory> {
        &self.groups
    }

    /// A change of the Groups committed in a transaction of this program's
    /// from generation `from` to `to`: `change` applied to memory
    /// ([`GroupsMemory::changed`]); the follower woken when memory could
    /// not take it.
    pub fn groups_changed(
        &self,
        from: i64,
        to: i64,
        change: impl FnOnce(&crate::platform_groups::Members) -> crate::platform_groups::Members,
    ) {
        match self.groups.changed(from, to, change) {
            crate::platform_groups::Installed::Holds => {}
            crate::platform_groups::Installed::Unknown => self.wake.notify_one(),
        }
    }

    /// A binding at a sign-in that changed members, committed: put in
    /// memory, one copy for all its Groups.
    pub fn groups_bound(&self, bound: &GroupsBound) {
        self.groups_changed(bound.from, bound.to, |members| {
            let mut next = members.clone();
            for group in &bound.groups {
                next.set_group(&group.name, group.users.iter().map(String::as_str));
            }
            next
        });
    }

    /// A write of the Groups whose answer was lost: their memory is
    /// unknown until the follower has read them again.
    pub fn groups_lost(&self) {
        self.groups.lost();
        self.wake.notify_one();
    }

    /// The list as kept, read from the platform database (a person's name
    /// and address as last read are not in memory).
    pub async fn list(&self) -> Result<Vec<Entry>, DbError> {
        self.database
            .pool()
            .run(async |client: &mut Client| entries_of(client).await)
            .await
    }

    /// Makes `change` by `by`, in a transaction of its own: what it came
    /// to. Made, it is in memory before this answers; when the answer of
    /// the write is lost, memory is unknown until the follower reads it.
    pub async fn change(&self, by: By<'_>, change: Change) -> Result<Applied, DbError> {
        let mut pending = PendingWrite::new(self, |administrators| administrators.lost());
        let applied = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let applied = apply(&transaction, by, change, Empty::LastAdministrator).await?;
                if let Applied::Made(made) = &applied {
                    let list = self.pending_change(made);
                    pending.commit(transaction, |_| list.publish()).await?;
                }
                Ok(applied)
            })
            .await;
        pending.answer(applied)
    }

    /// The list as the transaction leaves it, ready for publication once
    /// the commit is confirmed.
    pub(crate) fn pending_change(&self, made: &Made) -> PendingList<'_> {
        self.pending_list(made.generation, made.named())
    }

    /// Capture the loss count while the transaction still holds the
    /// generation lock. The follower checks the same count on read-back.
    pub(crate) fn pending_list(&self, generation: i64, named: Arc<[Named]>) -> PendingList<'_> {
        PendingList {
            administrators: self,
            generation,
            named,
            before: self.held.losses(),
        }
    }

    /// A write of the list whose answer was lost: memory is unknown until
    /// the follower has read the list in a way that cannot be earlier than
    /// the write.
    pub fn lost(&self) {
        self.held.lost();
        self.wake.notify_one();
    }

    /// The generation memory holds, `None` when it is unknown.
    fn generation(&self) -> Option<i64> {
        self.held.read().generation()
    }

    /// One look: both generations read `FOR SHARE NOWAIT` (a write on its
    /// way is waited out), and each list when its generation moved or
    /// memory does not know it.
    async fn look(&self) -> Result<(), DbError> {
        // The losses first: a loss after this, during the look, keeps what
        // the look reads out of memory.
        let losses = self.held.losses();
        let group_losses = self.groups.losses();
        let held = self.generation();
        let held_groups = self.groups.generation();
        let read = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                // Row locks only: nothing of this transaction must last, so
                // its commit need not wait to be flushed or replicated (a
                // look whose commit waited would hold the row's lock, and
                // keep every write of the lists waiting behind it).
                transaction
                    .batch_execute("SET LOCAL synchronous_commit = off")
                    .await?;
                let row = transaction
                    .query_one(
                        "SELECT generation, groups_generation FROM administrators_generation
                          WHERE id = 1 FOR SHARE NOWAIT",
                        &[],
                    )
                    .await?;
                let generations = Generations::from_row(&row)?;
                let named = if held == Some(generations.list) {
                    None
                } else {
                    Some(named_of(&transaction).await?)
                };
                let members = if held_groups == Some(generations.groups) {
                    None
                } else {
                    Some(members_of_all(&transaction).await?)
                };
                transaction.commit().await?;
                Ok((generations, named, members))
            })
            .await;
        match read {
            Ok((generations, named, members)) => {
                // A change made meanwhile may have put a later list in
                // memory: memory never goes back (`Held::take`).
                // Lost meanwhile: nothing is taken, and the loss woke the
                // follower, which looks again.
                if let Some(named) = named {
                    let _taken = self.held.take(generations.list, named, losses);
                }
                if let Some(members) = members {
                    let _taken = self.groups.take(generations.groups, members, group_losses);
                }
                Ok(())
            }
            Err(error)
                if error.code() == Some(&tokio_postgres::error::SqlState::LOCK_NOT_AVAILABLE) =>
            {
                // A write on its way: looked at again at the next turn.
                Ok(())
            }
            Err(error) => Err(error),
        }
    }
}

/// The follower's work: a look every [`FOLLOW_EVERY`], or at once when
/// memory became unknown. Ends with its owner ([`Follower`]).
async fn follow(administrators: Arc<Administrators>) {
    let mut tick = tokio::time::interval(FOLLOW_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // While memory does not know the list or the Groups (a write whose
    // answer was lost, still on its way), it is looked at again sooner: a
    // request is answered `503` until then.
    let mut soon = tokio::time::interval(FOLLOW_UNKNOWN_EVERY);
    soon.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let said = crate::throttle::Throttle::default();
    loop {
        let unknown =
            administrators.generation().is_none() || administrators.groups.generation().is_none();
        tokio::select! {
            _ = tick.tick() => {}
            _ = soon.tick(), if unknown => {}
            () = administrators.wake.notified() => {}
        }
        if let Err(error) = administrators.look().await
            && said.claim(Duration::from_secs(60))
        {
            // Memory stays as it was (or unknown), and the next turn reads
            // again.
            log::report(&crate::platform_db::PlatformDatabaseFailed {
                error: error.to_string(),
            });
        }
    }
}

#[cfg(test)]
impl Approval {
    pub(crate) fn scripted(user: &User) -> Self {
        Self(user.id.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::log::{Severity, pin};

    #[test]
    fn the_record_of_a_change_is_written_with_the_entries_as_kept() {
        pin(
            &AdministratorsChanged {
                by: "u",
                added: Vec::new(),
                removed: Vec::new(),
            },
            Severity::Info,
            r#"{"added":[],"by":"u","event":"administrators-changed","removed":[],"time_ms":0}"#,
        );
    }

    fn generation_of(held: &Held<[Named]>) -> Option<i64> {
        held.generation()
    }

    #[test]
    fn memory_takes_only_a_later_list() {
        let none: Arc<[Named]> = Arc::from(Vec::new());
        let mut held: Held<[Named]> = Held::Unknown;
        held.take(5, Arc::clone(&none));
        assert_eq!(generation_of(&held), Some(5));
        // A change committed G+1 and was installed; a look that read G
        // before it ends after: G is not taken over G+1.
        held.take(6, Arc::clone(&none));
        held.take(5, Arc::clone(&none));
        assert_eq!(generation_of(&held), Some(6));
        held.take(6, Arc::clone(&none));
        assert_eq!(generation_of(&held), Some(6));
        held.take(7, Arc::clone(&none));
        assert_eq!(generation_of(&held), Some(7));
    }

    #[test]
    fn a_look_begun_before_a_loss_does_not_put_back_the_list_it_read() {
        let none: Arc<[Named]> = Arc::from(Vec::new());
        let held: Followed<[Named]> = Followed::new(4, Arc::clone(&none));
        // The follower's look begins, and reads generation 4.
        let before = held.losses();
        // A change commits 5 and its answer is lost (`Administrators::lost`).
        held.lost();
        // The look ends: 4 is not taken over the loss.
        assert_eq!(
            held.take(4, Arc::clone(&none), before),
            crate::platform_groups::Taken::LostMeanwhile
        );
        assert_eq!(held.generation(), None);
        // The look the loss woke, begun after it, is taken.
        let after = held.losses();
        assert_eq!(
            held.take(5, Arc::clone(&none), after),
            crate::platform_groups::Taken::Taken
        );
        assert_eq!(held.generation(), Some(5));
    }

    #[test]
    fn added_by_s_words() {
        assert_eq!(By::Agent(AddedBy::Host).text(), "host");
        assert_eq!(By::User(&"ada".into()).text(), "ada");
    }
}
