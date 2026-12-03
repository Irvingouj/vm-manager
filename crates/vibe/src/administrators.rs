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

use std::sync::Arc;
use std::time::Duration;

use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;

use crate::log;
use crate::platform_db::{Client, DbError, PlatformDatabase, Prepared, all, column};
use crate::task::OwnedTask;
use crate::user::{ProviderGroup, User, UserId};
use crate::who::{
    Address, AdministratorsBound, Asked, Entry, EntryKind, EntryView, Named, Person,
    administrators_named, person_of,
};

/// The most entries the list holds.
pub const MAX_ADMINISTRATORS: i64 = 100;

/// How often the follower reads the list's generation: a change made by
/// another process holds within this and the read's time (the contract
/// gives 5 seconds; chosen by the agent).
pub const FOLLOW_EVERY: Duration = Duration::from_secs(1);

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

/// What memory holds of the list.
enum Held {
    Known {
        generation: i64,
        named: Arc<[Named]>,
    },
    Unknown,
}

impl Held {
    /// The list at `generation` put in memory when memory does not know it
    /// or holds an earlier one: memory never leads the platform database
    /// and never goes back, whatever order a change and a look end in. The
    /// one rule of a change installed and of a look.
    fn take(&mut self, generation: i64, named: Arc<[Named]>) {
        let later = match self {
            Self::Known {
                generation: had, ..
            } => generation > *had,
            Self::Unknown => true,
        };
        if later {
            *self = Self::Known { generation, named };
        }
    }
}

/// The list in memory, followed from the platform database.
pub struct Administrators {
    database: Arc<PlatformDatabase>,
    held: RwLock<Held>,
    /// Wakes the follower at once when memory became unknown.
    wake: Notify,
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
                    u.email AS person_email, a.added_by, a.added_at
               FROM administrators a LEFT JOIN users u ON a.kind = 'user' AND u.id = a.name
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
                        u.email AS person_email, g.added_by, g.added_at
                   FROM gone g LEFT JOIN users u ON g.kind = 'user' AND u.id = g.name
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
                        u.email AS person_email, a.added_by, a.added_at
                   FROM added a LEFT JOIN users u ON a.kind = 'user' AND u.id = a.name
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

impl Administrators {
    /// The list read from the platform database, and its follower started.
    pub async fn load(database: Arc<PlatformDatabase>) -> Result<Loaded, DbError> {
        let (generation, named) = database
            .pool()
            .run(async |client: &mut Client| {
                let row = client
                    .query_one(
                        "SELECT generation FROM administrators_generation WHERE id = 1",
                        &[],
                    )
                    .await?;
                let generation: i64 = column(&row, "generation")?;
                Ok((generation, named_of(client).await?))
            })
            .await?;
        let administrators = Arc::new(Self {
            database,
            held: RwLock::new(Held::Known { generation, named }),
            wake: Notify::new(),
        });
        let task = OwnedTask::spawn(follow(Arc::clone(&administrators)));
        Ok(Loaded {
            administrators,
            follower: Follower { _task: task },
        })
    }

    /// Whether `user` is a Platform administrator now: their id is on the
    /// list, or one of their Groups as last read; with the stand-in, also
    /// when one of their stated Groups is `stand_in`'s
    /// (`--administrators-group`). The one decision, at each request.
    pub fn standing(&self, user: &User, stand_in: Option<&ProviderGroup<'_>>) -> Standing {
        if stand_in.is_some_and(|group| user.is_in(group)) {
            return Standing::Administrator;
        }
        match &*self.held.read() {
            Held::Known { named, .. } => {
                if named.iter().any(|n| n.names(user)) {
                    Standing::Administrator
                } else {
                    Standing::NotAnAdministrator
                }
            }
            Held::Unknown => Standing::NotKnown,
        }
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
        let applied = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let applied = apply(&transaction, by, change, Empty::LastAdministrator).await?;
                if let Applied::Made(_) = &applied {
                    transaction.commit().await?;
                }
                Ok(applied)
            })
            .await;
        match &applied {
            Ok(Applied::Made(made)) => self.made(made),
            Ok(_) => {}
            Err(_) => self.lost(),
        }
        applied
    }

    /// A change committed in a transaction of this program's: put in
    /// memory.
    pub fn made(&self, made: &Made) {
        self.install(made.generation, made.named());
    }

    /// A binding at a sign-in, committed: put in memory.
    pub fn bound(&self, bound: AdministratorsBound) {
        self.install(bound.generation, bound.named.into());
    }

    /// A write of the list whose answer was lost: memory is unknown until
    /// the follower has read the list in a way that cannot be earlier than
    /// the write.
    pub fn lost(&self) {
        *self.held.write() = Held::Unknown;
        self.wake.notify_one();
    }

    /// Takes `named` at `generation`, unless memory holds it or a later one.
    fn install(&self, generation: i64, named: Arc<[Named]>) {
        self.held.write().take(generation, named);
    }

    /// The generation memory holds, `None` when it is unknown.
    fn generation(&self) -> Option<i64> {
        match &*self.held.read() {
            Held::Known { generation, .. } => Some(*generation),
            Held::Unknown => None,
        }
    }

    /// One look: the generation read `FOR SHARE NOWAIT` (a write on its
    /// way is waited out), and the list when it moved or memory does not
    /// know it.
    async fn look(&self) -> Result<(), DbError> {
        let held = self.generation();
        let read = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let row = transaction
                    .query_one(
                        "SELECT generation FROM administrators_generation WHERE id = 1 FOR SHARE NOWAIT",
                        &[],
                    )
                    .await?;
                let generation: i64 = column(&row, "generation")?;
                if held == Some(generation) {
                    return Ok(None);
                }
                let named = named_of(&transaction).await?;
                transaction.commit().await?;
                Ok(Some((generation, named)))
            })
            .await;
        match read {
            Ok(Some((generation, named))) => {
                // A change made meanwhile may have put a later list in
                // memory: memory never goes back (`Held::take`).
                self.held.write().take(generation, named);
                Ok(())
            }
            Ok(None) => Ok(()),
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
    let said = crate::throttle::Throttle::default();
    loop {
        tokio::select! {
            _ = tick.tick() => {}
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

    fn generation_of(held: &Held) -> Option<i64> {
        match held {
            Held::Known { generation, .. } => Some(*generation),
            Held::Unknown => None,
        }
    }

    #[test]
    fn memory_takes_only_a_later_list() {
        let none: Arc<[Named]> = Arc::from(Vec::new());
        let mut held = Held::Unknown;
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
    fn added_by_s_words() {
        assert_eq!(By::Agent(AddedBy::Host).text(), "host");
        assert_eq!(By::User(&"ada".into()).text(), "ada");
    }
}
