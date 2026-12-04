//! Who is in each Group of the platform, as memory holds it (blackbox/
//! CONTRACT.md, "Groups of the platform"; ADR 0025): a Group made in the
//! platform by a Platform administrator, its members people kept there by
//! hand. Memory holds every Group's members by user id, in step with the
//! platform database, so that a decision ("is this User in the Group this
//! entry names") asks nothing of the database: one look-up of the person
//! and one of the Group, whatever the number of Groups the person is in.
//!
//! - **Followed as the administrators' list is** (crate::administrators):
//!   one more generation in the same row (`groups_generation`, raised under
//!   the row's lock by every write that changes a Group or its members, in
//!   the write's transaction), the same rule of what memory takes
//!   ([`Held::take`]), the same follower, the same answer to a write whose
//!   answer is lost (memory unknown until the follower has read it again).
//!   A change this program commits is put in memory before it is answered
//!   ([`GroupsMemory::changed`]): the one Group it changed, replaced. Two
//!   writes that reach memory in another order than they committed make it
//!   unknown until the follower, woken at once, has read it again; meanwhile
//!   what a Group of the platform decides is answered as unknown.
//! - **What it costs** (from code, not measured): each person who is a
//!   member of a Group has one index (a `u32`) beside their id, in an index
//!   of people shared by every version of memory built from one read; a
//!   Group holds the set of its members' indexes. 1,000 Groups of 1,000
//!   members are 1,000,000 indexes, about 5 bytes each in a hash set (4 and
//!   its control byte, at a load of 7/8): about 6 MB, plus the ids once
//!   each. A decision looks the person up once ([`Membership::person`]:
//!   one read lock of the index and one hash of their id), then, for each
//!   Group of the platform an entry it weighs names, one look-up of the
//!   Group in the map of at most 1,000 (about ten comparisons of names)
//!   and one of their index in its set; someone in no Group at all is
//!   answered for every Group with no look-up. A person's list of their Groups
//!   (`GET /v1/me`) is one look-up per Group (at most 1,000). A change of
//!   one Group's members copies the map of Groups (at most 1,000 pairs of
//!   pointers) and makes the one Group's set anew (at most 1,000 indexes),
//!   built outside the lock every decision reads; it copies none of the
//!   index of people. A person new to every Group adds one entry to that
//!   index (their id, once). A binding at a sign-in is one copy for all
//!   the Groups it changed.
//! - **An index is never given back** while memory is built from one read:
//!   someone taken out of every Group keeps theirs. What bounds it: memory
//!   is built anew, with an index of only those who are members, at every
//!   read of the follower that takes it (the start, and after a write
//!   whose answer was lost), and by the change after the index has passed
//!   2,000,000 people (twice the most members memory can hold).

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use parking_lot::RwLock;
use tokio_postgres::Row;

use crate::platform_db::{DbError, FromRow, Prepared, all, column};
use crate::resource_name::Group;

/// The most Groups of the platform (chosen by the agent).
pub const MAX_GROUPS: i64 = 1000;

/// The most members of one Group, pending addresses counted (chosen by the
/// agent).
pub const MAX_MEMBERS: i64 = 1000;

/// The longest description, in bytes.
pub const MAX_DESCRIPTION_BYTES: usize = 1024;

/// A Group's description: at most 1,024 bytes, no control character but a
/// line end. Empty when none was given.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Description(String);

/// A text that is no description.
#[derive(Debug, PartialEq, Eq, thiserror::Error)]
#[error("description is more than 1024 bytes, or holds a control character other than a line end")]
pub struct NotADescription;

impl Description {
    pub fn from_owned(text: String) -> Result<Self, NotADescription> {
        let fits = text.len() <= MAX_DESCRIPTION_BYTES
            && text
                .chars()
                .all(|c| c == '\n' || c == '\r' || !c.is_control());
        if fits {
            Ok(Self(text))
        } else {
            Err(NotADescription)
        }
    }

    /// A description as stored (no write of the program stores one that
    /// breaks the rule; one edited by hand is shown as written).
    pub(crate) fn from_stored(text: String) -> Self {
        Self(text)
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// What memory holds of what is followed by a generation (the
/// administrators' list, the Groups of the platform): the value at a
/// generation, or nothing known (a write's answer was lost).
pub enum Held<T: ?Sized> {
    Known { generation: i64, value: Arc<T> },
    Unknown,
}

impl<T: ?Sized> Held<T> {
    /// `value` at `generation` put in memory when memory does not know it
    /// or holds an earlier one: memory never leads the platform database
    /// and never goes back, whatever order a change and a look end in. The
    /// one rule of a change installed and of a look.
    pub fn take(&mut self, generation: i64, value: Arc<T>) {
        let later = match self {
            Self::Known {
                generation: had, ..
            } => generation > *had,
            Self::Unknown => true,
        };
        if later {
            *self = Self::Known { generation, value };
        }
    }

    /// The generation held, `None` when nothing is known.
    pub fn generation(&self) -> Option<i64> {
        match self {
            Self::Known { generation, .. } => Some(*generation),
            Self::Unknown => None,
        }
    }
}

/// When the shared index of people holds more ids than this (twice the
/// most members memory can hold, 1,000 Groups of 1,000), the next change
/// builds memory again with an index of only those who are members now.
const PEOPLE_KEPT_AT_MOST: usize = 2_000_000;

/// Each person ever made a member of a Group since memory was last built
/// from a read, and their index. Shared by every version of [`Members`]
/// built from that read, and only ever added to: an index is given to a
/// person once and stays theirs, so a version made before a person came
/// has them in none of its sets and still answers rightly.
#[derive(Debug, Default)]
struct People {
    index: HashMap<Arc<str>, u32>,
    ids: Vec<Arc<str>>,
}

impl People {
    /// The index of `user`, made when they have none: one entry, an
    /// `Arc<str>` of the id shared by the map and the list.
    fn index_for(&mut self, user: &str) -> u32 {
        if let Some(index) = self.index.get(user) {
            return *index;
        }
        // At most PEOPLE_KEPT_AT_MOST and a change's people: far below
        // `u32::MAX`.
        let index = u32::try_from(self.ids.len()).unwrap_or(u32::MAX);
        let id: Arc<str> = Arc::from(user);
        self.index.insert(Arc::clone(&id), index);
        self.ids.push(id);
        index
    }
}

/// Every Group of the platform and who is in it, by user id.
///
/// A copy (`clone`) shares the index of people and copies the map of
/// Groups: a pointer to each Group's name and to its set, at most 1,000.
#[derive(Clone, Debug, Default)]
pub struct Members {
    /// Each person who is or was a member, and their index: shared.
    people: Arc<RwLock<People>>,
    /// Each Group, by name in byte order, and its members' indexes.
    groups: BTreeMap<Arc<str>, Arc<HashSet<u32>>>,
}

impl Members {
    /// The Group `name` holding exactly `users`, in this version: the one
    /// Group's set made anew, a person new to every Group given an index.
    pub fn set_group<'a>(&mut self, name: &str, users: impl Iterator<Item = &'a str>) {
        let set: HashSet<u32> = {
            let mut people = self.people.write();
            users.map(|user| people.index_for(user)).collect()
        };
        self.groups.insert(Arc::from(name), Arc::new(set));
    }

    /// The same, with the Group `name` holding exactly `users`.
    #[must_use]
    pub fn with_group<'a>(&self, name: &str, users: impl Iterator<Item = &'a str>) -> Self {
        let mut next = self.clone();
        next.set_group(name, users);
        next
    }

    /// The same, without the Group `name`.
    #[must_use]
    pub fn without_group(&self, name: &str) -> Self {
        let mut next = self.clone();
        next.groups.remove(name);
        next
    }

    /// The same, built again with an index of only those who are members
    /// now when the shared index has grown past [`PEOPLE_KEPT_AT_MOST`]:
    /// what bounds it while the program runs.
    #[must_use]
    fn kept_within(self, most: usize) -> Self {
        let people = self.people.read();
        if people.ids.len() <= most {
            drop(people);
            return self;
        }
        let mut fresh = People::default();
        let mut groups = BTreeMap::new();
        for (name, set) in &self.groups {
            let set: HashSet<u32> = set
                .iter()
                .filter_map(|index| usize::try_from(*index).ok())
                .filter_map(|index| people.ids.get(index))
                .map(|id| fresh.index_for(id))
                .collect();
            groups.insert(Arc::clone(name), Arc::new(set));
        }
        drop(people);
        Self {
            people: Arc::new(RwLock::new(fresh)),
            groups,
        }
    }

    /// The index of `user`, `None` for someone who was never a member of
    /// any Group: one read lock of the index and one hash of the id.
    fn index_of(&self, user: &str) -> Option<u32> {
        self.people.read().index.get(user).copied()
    }

    /// The names of the Groups `user` is a member of, by name: one look-up
    /// for each Group.
    fn groups_of(&self, user: &str) -> Vec<&str> {
        let Some(index) = self.index_of(user) else {
            return Vec::new();
        };
        self.groups
            .iter()
            .filter(|(_, set)| set.contains(&index))
            .map(|(name, _)| &**name)
            .collect()
    }

    /// Whether two versions share one index of people (tests).
    #[cfg(test)]
    fn shares_people_with(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.people, &other.people)
    }
}

/// Whether a person is in a Group of the platform, as memory knows it now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    In,
    Out,
    /// Memory does not know the Groups' members now (a write whose answer
    /// was lost): never decided on a guess.
    Unknown,
}

/// The Groups of the platform and their members as memory knows them at
/// one moment: what a decision is handed. Taken anew at each decision, so
/// that a change holds for the later operations of a request in flight.
#[derive(Clone, Debug)]
pub struct Membership(Option<Arc<Members>>);

impl Membership {
    /// No Group of the platform at all, known (the local run, tests).
    pub fn none() -> Self {
        Self(Some(Arc::new(Members::default())))
    }

    /// The person whose id is `user`, looked up once: what one decision
    /// asks of each Group of the platform an entry names.
    pub fn person(&self, user: &str) -> Member<'_> {
        match &self.0 {
            None => Member::Unknown,
            Some(members) => match members.index_of(user) {
                Some(index) => Member::Indexed { members, index },
                None => Member::InNoGroup,
            },
        }
    }

    /// The names of the Groups `user` is a member of now, by name; `None`
    /// while memory does not know them.
    pub fn groups_of(&self, user: &str) -> Option<Vec<String>> {
        self.0.as_ref().map(|members| {
            members
                .groups_of(user)
                .into_iter()
                .map(str::to_owned)
                .collect()
        })
    }
}

/// One person as a decision holds them, looked up once in a
/// [`Membership`]: their index, in no Group at all, or memory does not
/// know the Groups now.
#[derive(Clone, Copy, Debug)]
pub enum Member<'a> {
    Indexed { members: &'a Members, index: u32 },
    InNoGroup,
    Unknown,
}

impl Member<'_> {
    /// Whether they are in `group`: one look-up of the Group and one of
    /// its set. A name that breaks the rule of a Group is decided where
    /// the entry naming it is read (`Named::OddPlatformGroup` reaches
    /// nobody), not here.
    pub fn reach(self, group: &Group) -> Reach {
        match self {
            Self::Unknown => Reach::Unknown,
            Self::InNoGroup => Reach::Out,
            Self::Indexed { members, index } => {
                if members
                    .groups
                    .get(group.as_str())
                    .is_some_and(|set| set.contains(&index))
                {
                    Reach::In
                } else {
                    Reach::Out
                }
            }
        }
    }
}

/// What [`GroupsMemory::changed`] came to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Installed {
    /// Memory holds the change now (put there, or read by the follower
    /// first).
    Holds,
    /// Memory could not take it and is unknown: the follower must read.
    Unknown,
}

/// What a look's [`GroupsMemory::take`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[must_use]
pub enum Taken {
    /// Taken, unless memory held it or a later one.
    Taken,
    /// Memory was made unknown after the look began: nothing taken.
    LostMeanwhile,
}

/// What memory held when a change came to it.
enum Found {
    Base(Arc<Members>),
    Already,
    Other,
}

/// The Groups of the platform in memory: what each decision takes a
/// [`Membership`] of, kept by crate::administrators's follower.
pub struct GroupsMemory {
    held: Followed<Members>,
}

/// What memory holds of what a follower reads by a generation (the
/// administrators' list, the Groups of the platform), and how many times it
/// was made unknown, counted under the write lock: a look begun before a
/// loss does not put back what it read ([`Followed::take`]), since what it
/// read may be earlier than the write whose answer was lost.
pub struct Followed<T: ?Sized> {
    held: RwLock<Held<T>>,
    losses: AtomicU64,
}

/// How many times memory was made unknown, read before a look began.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Losses(u64);

impl<T: ?Sized> Followed<T> {
    /// Memory holding `value` at `generation`.
    pub fn new(generation: i64, value: Arc<T>) -> Self {
        Self {
            held: RwLock::new(Held::Known { generation, value }),
            losses: AtomicU64::new(0),
        }
    }

    /// What memory holds, for one decision.
    pub fn read(&self) -> parking_lot::RwLockReadGuard<'_, Held<T>> {
        self.held.read()
    }

    /// What memory holds, to change it ([`Followed::forget`] to make it
    /// unknown).
    pub fn write(&self) -> parking_lot::RwLockWriteGuard<'_, Held<T>> {
        self.held.write()
    }

    /// The generation memory holds, `None` when it is unknown.
    pub fn generation(&self) -> Option<i64> {
        self.held.read().generation()
    }

    /// How many times memory was made unknown so far: read before a look's
    /// transaction, and given to [`Followed::take`] after it.
    pub fn losses(&self) -> Losses {
        Losses(self.losses.load(Ordering::SeqCst))
    }

    /// Memory made unknown, `held` being its write lock: the loss counted.
    pub fn forget(&self, held: &mut Held<T>) {
        self.losses.fetch_add(1, Ordering::SeqCst);
        *held = Held::Unknown;
    }

    /// A write whose answer was lost: memory is unknown until a look begun
    /// after it is taken.
    pub fn lost(&self) {
        let mut held = self.held.write();
        self.forget(&mut held);
    }

    /// `value` at `generation`, read by a look begun when the losses were
    /// `before`: taken by [`Held::take`] unless memory was made unknown
    /// meanwhile.
    pub fn take(&self, generation: i64, value: Arc<T>, before: Losses) -> Taken {
        let mut held = self.held.write();
        if self.losses() != before {
            return Taken::LostMeanwhile;
        }
        held.take(generation, value);
        Taken::Taken
    }
}

impl GroupsMemory {
    /// Memory holding `members` at `generation`.
    pub fn new(generation: i64, members: Members) -> Self {
        Self {
            held: Followed::new(generation, Arc::new(members)),
        }
    }

    /// How many times memory was made unknown so far ([`Followed::losses`]).
    pub fn losses(&self) -> Losses {
        self.held.losses()
    }

    /// Memory of no Group, known (the local run, tests).
    pub fn empty() -> Self {
        Self::new(0, Members::default())
    }

    /// What memory knows now: one read lock and one pointer copied.
    pub fn now(&self) -> Membership {
        match &*self.held.read() {
            Held::Known { value, .. } => Membership(Some(Arc::clone(value))),
            Held::Unknown => Membership(None),
        }
    }

    /// The generation memory holds, `None` when it is unknown.
    pub fn generation(&self) -> Option<i64> {
        self.held.generation()
    }

    /// Takes `members` at `generation`: a look of the follower, which read
    /// `before` before its transaction ([`Followed::take`]).
    pub fn take(&self, generation: i64, members: Members, before: Losses) -> Taken {
        self.held.take(generation, Arc::new(members), before)
    }

    /// A change this program committed, from generation `from` to `to`:
    /// `change` applied to what memory holds when memory holds `from`
    /// exactly. The next value is built outside the lock every decision
    /// reads, and put in under it only when memory still holds `from`.
    /// Memory that holds `to` or later already has it (the follower read
    /// it). Memory that holds anything else cannot have the change applied
    /// to it and is made unknown, for the follower to read at once. That
    /// happens when two writes of this program, committed as G to G+1 and
    /// G+1 to G+2 (they wait for one another on the generations' row),
    /// reach memory in the other order: then, from the later one's arrival
    /// until the follower has read the Groups again (one statement, woken
    /// at once, within the database's bounds), what an entry naming a
    /// Group of the platform decides is answered as unknown (`503` with
    /// `retry-after`, `grants-unknown`), never guessed.
    pub fn changed(
        &self,
        from: i64,
        to: i64,
        change: impl FnOnce(&Members) -> Members,
    ) -> Installed {
        let found = match &*self.held.read() {
            Held::Known { generation, value } if *generation == from => {
                Found::Base(Arc::clone(value))
            }
            Held::Known { generation, .. } if *generation >= to => Found::Already,
            Held::Known { .. } | Held::Unknown => Found::Other,
        };
        let next = match found {
            Found::Base(base) => Arc::new(change(&base).kept_within(PEOPLE_KEPT_AT_MOST)),
            Found::Already => return Installed::Holds,
            Found::Other => return self.behind(to),
        };
        let mut held = self.held.write();
        match &*held {
            Held::Known { generation, .. } if *generation == from => {
                *held = Held::Known {
                    generation: to,
                    value: next,
                };
                Installed::Holds
            }
            Held::Known { generation, .. } if *generation >= to => Installed::Holds,
            Held::Known { .. } | Held::Unknown => {
                self.held.forget(&mut held);
                Installed::Unknown
            }
        }
    }

    /// A change to `to` that memory was found behind of under the read lock:
    /// looked at again under the write lock, since the follower may have put
    /// it in meanwhile (memory at `to` or later holds it); else memory is
    /// made unknown.
    fn behind(&self, to: i64) -> Installed {
        let mut held = self.held.write();
        if let Held::Known { generation, .. } = &*held
            && *generation >= to
        {
            return Installed::Holds;
        }
        self.held.forget(&mut held);
        Installed::Unknown
    }

    /// A write of the Groups whose answer was lost: memory is unknown until
    /// the follower has read them in a way that cannot be earlier than the
    /// write.
    pub fn lost(&self) {
        self.held.lost();
    }
}

/// One Group and one of its members by id (none for a Group with no
/// member): the rows memory is read from.
struct MemberRow {
    group: Group,
    member: Option<String>,
}

impl FromRow for MemberRow {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            group: Group::from_stored(column(row, "group_name")?),
            member: column(row, "member")?,
        })
    }
}

/// Every Group of the platform and its members by id, read on `client`:
/// what memory is loaded and followed from (one statement; a pending
/// address is a member of nothing).
pub async fn members_of_all<C: Prepared>(client: &C) -> Result<Members, DbError> {
    let rows = client
        .query(
            "SELECT g.name AS group_name, m.name AS member
               FROM platform_groups g
               LEFT JOIN platform_group_members m ON m.group_id = g.id AND m.kind = 'user'
              ORDER BY g.name",
            &[],
        )
        .await?;
    let mut people = People::default();
    let mut groups: BTreeMap<Arc<str>, HashSet<u32>> = BTreeMap::new();
    for row in all::<MemberRow>(&rows)? {
        let set = groups.entry(Arc::from(row.group.as_str())).or_default();
        if let Some(user) = row.member.as_deref() {
            set.insert(people.index_for(user));
        }
    }
    Ok(Members {
        people: Arc::new(RwLock::new(people)),
        groups: groups
            .into_iter()
            .map(|(name, set)| (name, Arc::new(set)))
            .collect(),
    })
}

/// The members by id of the Group whose row is `group_id`, read on
/// `client`: what a change puts in memory for that Group.
pub async fn users_of<C: Prepared>(client: &C, group_id: i64) -> Result<Vec<String>, DbError> {
    let rows = client
        .query(
            "SELECT name FROM platform_group_members WHERE group_id = $1 AND kind = 'user'",
            &[&group_id],
        )
        .await?;
    rows.iter().map(|row| column(row, "name")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g(name: &str) -> Group {
        Group::new(name).expect("a Group")
    }

    fn reach(members: &Members, group: &str, user: &str) -> Reach {
        Membership(Some(Arc::new(members.clone())))
            .person(user)
            .reach(&g(group))
    }

    #[test]
    fn a_member_is_in_the_group_that_holds_them_and_no_other() {
        let members = Members::default()
            .with_group("sre", ["ada", "bob"].into_iter())
            .with_group("ops", ["bob"].into_iter())
            .with_group("empty", std::iter::empty());
        assert_eq!(reach(&members, "sre", "ada"), Reach::In);
        assert_eq!(reach(&members, "ops", "ada"), Reach::Out);
        assert_eq!(reach(&members, "nowhere", "ada"), Reach::Out);
        assert_eq!(members.groups_of("bob"), ["ops", "sre"]);
        let after = members.with_group("sre", ["bob"].into_iter());
        assert_eq!(reach(&after, "sre", "ada"), Reach::Out);
        assert_eq!(
            reach(&members, "sre", "ada"),
            Reach::In,
            "the earlier is unchanged"
        );
        assert!(after.without_group("sre").groups_of("bob") == ["ops"]);
    }

    #[test]
    fn two_versions_share_the_index_of_people_and_a_new_person_is_one_more_entry() {
        let members = Members::default().with_group("sre", ["ada", "bob"].into_iter());
        let fewer = members.with_group("sre", ["ada"].into_iter());
        let other = fewer.with_group("ops", ["bob"].into_iter());
        assert!(members.shares_people_with(&fewer));
        assert!(fewer.shares_people_with(&other));
        assert_eq!(members.people.read().ids.len(), 2, "nobody new: no entry");
        let newcomer = other.with_group("ops", ["bob", "cy"].into_iter());
        assert!(newcomer.shares_people_with(&members));
        assert_eq!(members.people.read().ids.len(), 3);
        // A version made before cy came has cy in none of its sets.
        assert_eq!(reach(&other, "ops", "cy"), Reach::Out);
        assert_eq!(reach(&newcomer, "ops", "cy"), Reach::In);
        assert_eq!(other.groups_of("cy"), Vec::<&str>::new());
    }

    #[test]
    fn a_change_is_applied_only_over_the_generation_it_was_made_on() {
        let memory = GroupsMemory::new(4, Members::default());
        let add = |m: &Members| m.with_group("g", ["ada"].into_iter());
        assert_eq!(memory.changed(4, 5, add), Installed::Holds);
        assert_eq!(memory.generation(), Some(5));
        // The follower read it first: nothing to do.
        assert_eq!(memory.changed(4, 5, add), Installed::Holds);
        assert_eq!(memory.generation(), Some(5));
        // Memory behind what the change was made on: unknown.
        assert_eq!(memory.changed(7, 8, add), Installed::Unknown);
        assert_eq!(memory.generation(), None);
        assert_eq!(memory.now().person("ada").reach(&g("g")), Reach::Unknown);
    }

    #[test]
    fn two_changes_in_commit_order_hold_and_in_the_other_order_make_memory_unknown() {
        let first = |m: &Members| m.with_group("g", ["ada"].into_iter());
        let second = |m: &Members| m.with_group("g", ["ada", "bob"].into_iter());

        let in_order = GroupsMemory::new(1, Members::default());
        assert_eq!(in_order.changed(1, 2, first), Installed::Holds);
        assert_eq!(in_order.changed(2, 3, second), Installed::Holds);
        assert_eq!(in_order.generation(), Some(3));
        assert_eq!(in_order.now().person("bob").reach(&g("g")), Reach::In);

        let reversed = GroupsMemory::new(1, Members::default());
        assert_eq!(reversed.changed(2, 3, second), Installed::Unknown);
        assert_eq!(reversed.changed(1, 2, first), Installed::Unknown);
        assert_eq!(reversed.generation(), None);
        assert_eq!(reversed.now().person("ada").reach(&g("g")), Reach::Unknown);
        assert_eq!(reversed.now().groups_of("ada"), None);
        // The follower's read puts it right.
        let before = reversed.losses();
        assert_eq!(
            reversed.take(
                3,
                Members::default().with_group("g", ["ada", "bob"].into_iter()),
                before,
            ),
            Taken::Taken
        );
        assert_eq!(reversed.now().person("bob").reach(&g("g")), Reach::In);
    }

    #[test]
    fn a_look_that_began_before_a_loss_does_not_put_back_what_it_read() {
        let memory = GroupsMemory::new(4, Members::default());
        // The follower's look begins and reads generation 4.
        let before = memory.losses();
        // A write commits 5 and its answer is lost.
        memory.lost();
        // The look ends: what it read is not taken over the loss.
        assert_eq!(
            memory.take(
                4,
                Members::default().with_group("g", ["ada"].into_iter()),
                before
            ),
            Taken::LostMeanwhile
        );
        assert_eq!(memory.generation(), None);
        assert_eq!(memory.now().groups_of("ada"), None);
        // The next look, begun after the loss, is taken.
        let after = memory.losses();
        assert_eq!(
            memory.take(
                5,
                Members::default().with_group("g", ["ada"].into_iter()),
                after
            ),
            Taken::Taken
        );
        assert_eq!(memory.generation(), Some(5));
        // A change out of order makes memory unknown, and counts as a loss.
        let before = memory.losses();
        assert_eq!(memory.changed(7, 8, |m| m.clone()), Installed::Unknown);
        assert_eq!(
            memory.take(5, Members::default(), before),
            Taken::LostMeanwhile
        );
    }

    #[test]
    fn a_change_found_behind_is_looked_at_again_under_the_write_lock() {
        // A change 5 to 6 finds memory at 4 under the read lock (the change
        // 4 to 5 has not reached memory). Before it takes the write lock,
        // the follower reads 6, the change included: memory keeps 6.
        let memory = GroupsMemory::new(4, Members::default());
        let looked = memory.losses();
        assert_eq!(
            memory.take(
                6,
                Members::default().with_group("g", ["ada"].into_iter()),
                looked
            ),
            Taken::Taken
        );
        assert_eq!(memory.behind(6), Installed::Holds);
        assert_eq!(memory.generation(), Some(6));
        assert_eq!(memory.now().person("ada").reach(&g("g")), Reach::In);
        // Still behind under the write lock: unknown, counted as a loss.
        let before = memory.losses();
        assert_eq!(memory.behind(7), Installed::Unknown);
        assert_eq!(memory.generation(), None);
        assert_ne!(memory.losses(), before);
    }

    #[test]
    fn an_index_past_its_bound_is_built_again_of_the_members_only() {
        let members = Members::default().with_group("g", ["ada"].into_iter());
        {
            let mut people = members.people.write();
            for n in 0..10 {
                people.index_for(&format!("gone-{n}"));
            }
        }
        let small = members.kept_within(10);
        assert_eq!(small.people.read().ids.len(), 1);
        assert_eq!(reach(&small, "g", "ada"), Reach::In);
    }

    #[test]
    fn a_person_looked_up_once_answers_for_each_group() {
        let members = Members::default()
            .with_group("sre", ["ada"].into_iter())
            .with_group("ops", ["bob"].into_iter());
        let membership = Membership(Some(Arc::new(members)));
        let ada = membership.person("ada");
        assert_eq!(ada.reach(&g("sre")), Reach::In);
        assert_eq!(ada.reach(&g("ops")), Reach::Out);
        assert_eq!(ada.reach(&g("nowhere")), Reach::Out);
        assert!(matches!(membership.person("nobody"), Member::InNoGroup));
        assert_eq!(membership.person("nobody").reach(&g("sre")), Reach::Out);
        assert_eq!(
            Membership(None).person("ada").reach(&g("sre")),
            Reach::Unknown
        );
    }

    #[test]
    fn a_description_holds_line_ends_and_no_other_control() {
        assert!(Description::from_owned("one\ntwo\r\n".to_owned()).is_ok());
        assert!(Description::from_owned("a\u{7}".to_owned()).is_err());
        assert!(Description::from_owned("x".repeat(1025)).is_err());
        assert!(Description::from_owned(String::new()).is_ok());
    }
}
