//! A Resource's Grants as memory holds them, by holder (blackbox/
//! CONTRACT.md, "A Grant is given to a person, a Group or everyone"): a
//! person's by their id, a Group's by the Group, everyone's, and a pending
//! address's by the address as kept. Each kind is its own map, so that the
//! Authorization decision is given the Grants that reach one User (their
//! own, their Groups', everyone's) by one look-up each, and never a pass
//! over the Grants of other people: with 1,000 Grants on a Resource, a
//! decision costs one look-up in a map of at most 1,000 for the person
//! (about ten comparisons), one for each of their Groups, and one read of
//! everyone's. A Group of the platform's Grant reaches the members memory
//! knows of it now (crate::platform_groups): the person looked up once,
//! then one look-up of the Group and one of its set for each such Grant
//! on the Resource, whatever the number of Groups the person is in.

use std::collections::{BTreeMap, BTreeSet};

use crate::platform_groups::{Membership, Reach};
use crate::resource_name::Group;
use crate::user::UserId;
use crate::who::{EntryKind, Named};

use super::resource::Granted;

/// A Resource's Grants, by holder.
#[derive(Debug, Default)]
pub(crate) struct Holders {
    everyone: Option<Granted>,
    groups: BTreeMap<Group, Granted>,
    /// The Groups of the platform's, by name.
    platform_groups: BTreeMap<Group, Granted>,
    /// Of those, the names that break the rule of a Group (edited by
    /// hand): listed as written, they reach nobody. Decided when the Grant
    /// is put in memory, so that a decision does not check a name.
    odd_platform_groups: BTreeSet<Group>,
    people: BTreeMap<UserId, Granted>,
    /// A stored id that fails the rule of a `UserId` (edited by hand): it
    /// is listed as written and reaches nobody.
    odd_people: BTreeMap<String, Granted>,
    /// By the address as it was first given; two that differ only in
    /// letter case are one holder (the platform database's unique index),
    /// so a look-up compares letter case ignored.
    pending: BTreeMap<String, Granted>,
}

impl Holders {
    /// How many Grants there are, of the four kinds together.
    pub(crate) fn len(&self) -> usize {
        usize::from(self.everyone.is_some())
            + self.groups.len()
            + self.platform_groups.len()
            + self.people.len()
            + self.odd_people.len()
            + self.pending.len()
    }

    /// The key of the pending Grant of `address`, letter case ignored.
    ///
    /// A pass over the pending addresses, each lower-cased as it is
    /// compared: only an administrator's write and a binding look one up
    /// (never a request's decision), and there are at most 1,000. A map
    /// keyed by the lower-cased address would find it in one look-up but
    /// list in the order of that key, not of the address as kept, which is
    /// the order the API answers in; a second map beside it would be two
    /// homes for one Grant. So the pass stays, and [`Holders::get`] and
    /// [`Holders::get_mut`] take the Grant in the same pass.
    fn pending_key(&self, address: &str) -> Option<&String> {
        let lower = address.to_lowercase();
        self.pending
            .keys()
            .find(|kept| kept.to_lowercase() == lower)
    }

    /// The pending Grant of `address`, letter case ignored: one pass.
    fn pending_of(&self, address: &str) -> Option<&Granted> {
        let lower = address.to_lowercase();
        self.pending
            .iter()
            .find(|(kept, _)| kept.to_lowercase() == lower)
            .map(|(_, granted)| granted)
    }

    /// The same, to change in place: one pass, no key copied.
    fn pending_of_mut(&mut self, address: &str) -> Option<&mut Granted> {
        let lower = address.to_lowercase();
        self.pending
            .iter_mut()
            .find(|(kept, _)| kept.to_lowercase() == lower)
            .map(|(_, granted)| granted)
    }

    /// The Grant `named` holds, if any.
    pub(crate) fn get(&self, named: &Named) -> Option<&Granted> {
        match named {
            Named::Everyone => self.everyone.as_ref(),
            Named::Group(group) => self.groups.get(group.as_str()),
            Named::OddGroup(text) => self.groups.get(text.as_str()),
            Named::PlatformGroup(group) => self.platform_groups.get(group.as_str()),
            Named::OddPlatformGroup(text) => self.platform_groups.get(text.as_str()),
            Named::User(id) => self.people.get(id.as_str()),
            Named::OddUser(text) => self.odd_people.get(text.as_str()),
            Named::Pending(address) => self.pending_of(address.as_str()),
            Named::OddPending(text) => self.pending_of(text),
        }
    }

    /// The Grant `named` holds, to change in place.
    pub(crate) fn get_mut(&mut self, named: &Named) -> Option<&mut Granted> {
        match named {
            Named::Everyone => self.everyone.as_mut(),
            Named::Group(group) => self.groups.get_mut(group.as_str()),
            Named::OddGroup(text) => self.groups.get_mut(text.as_str()),
            Named::PlatformGroup(group) => self.platform_groups.get_mut(group.as_str()),
            Named::OddPlatformGroup(text) => self.platform_groups.get_mut(text.as_str()),
            Named::User(id) => self.people.get_mut(id.as_str()),
            Named::OddUser(text) => self.odd_people.get_mut(text.as_str()),
            Named::Pending(address) => self.pending_of_mut(address.as_str()),
            Named::OddPending(text) => self.pending_of_mut(text),
        }
    }

    /// Takes `granted` as the Grant of `named` (an address as the database
    /// keeps it).
    pub(crate) fn insert(&mut self, named: Named, granted: Granted) {
        match named {
            Named::Everyone => self.everyone = Some(granted),
            Named::Group(group) => {
                self.groups.insert(group, granted);
            }
            Named::OddGroup(text) => {
                self.groups.insert(Group::from_stored(text), granted);
            }
            Named::PlatformGroup(group) => {
                self.platform_groups.insert(group, granted);
            }
            Named::OddPlatformGroup(text) => {
                let group = Group::from_stored(text);
                // Copied once, when a Grant edited by hand is put in memory.
                self.odd_platform_groups.insert(group.clone());
                self.platform_groups.insert(group, granted);
            }
            Named::User(id) => {
                self.people.insert(id, granted);
            }
            Named::OddUser(text) => {
                self.odd_people.insert(text, granted);
            }
            Named::Pending(address) => {
                if let Some(key) = self.pending_key(address.as_str()).cloned() {
                    self.pending.remove(&key);
                }
                self.pending.insert(address.into_string(), granted);
            }
            Named::OddPending(text) => {
                if let Some(key) = self.pending_key(&text).cloned() {
                    self.pending.remove(&key);
                }
                self.pending.insert(text, granted);
            }
        }
    }

    /// Takes away the Grant of `named`; what it was.
    pub(crate) fn remove(&mut self, named: &Named) -> Option<Granted> {
        match named {
            Named::Everyone => self.everyone.take(),
            Named::Group(group) => self.groups.remove(group.as_str()),
            Named::OddGroup(text) => self.groups.remove(text.as_str()),
            Named::PlatformGroup(group) => self.platform_groups.remove(group.as_str()),
            Named::OddPlatformGroup(text) => {
                self.odd_platform_groups.remove(text.as_str());
                self.platform_groups.remove(text.as_str())
            }
            Named::User(id) => self.people.remove(id.as_str()),
            Named::OddUser(text) => self.odd_people.remove(text.as_str()),
            Named::Pending(address) => {
                let key = self.pending_key(address.as_str()).cloned()?;
                self.pending.remove(&key)
            }
            Named::OddPending(text) => {
                let key = self.pending_key(text).cloned()?;
                self.pending.remove(&key)
            }
        }
    }

    /// The Grants that reach the User `user` in `groups`, as the
    /// Authorization decision takes them, into `out`: their own, each of
    /// their Groups' from the directory, each Group of the platform's whose
    /// member `membership` says they are (its name also into `platform`),
    /// everyone's. One look-up each. `None` when a Group of the platform
    /// holds a Grant here and memory does not know its members now: never
    /// decided on a guess.
    pub(crate) fn reaching<'a>(
        &'a self,
        user: &str,
        groups: &[&str],
        membership: &Membership,
        out: &mut Vec<authz::Grant<'a>>,
        platform: &mut Vec<&'a str>,
    ) -> Option<()> {
        // The person looked up once, whatever the number of Grants.
        let person = membership.person(user);
        for (group, granted) in &self.platform_groups {
            if !self.odd_platform_groups.is_empty() && self.odd_platform_groups.contains(group) {
                continue;
            }
            match person.reach(group) {
                Reach::In => {
                    platform.push(group.as_str());
                    out.push(authz::Grant {
                        holder: authz::Holder::PlatformGroup(group.as_str()),
                        level: granted.level,
                    });
                }
                Reach::Out => {}
                Reach::Unknown => return None,
            }
        }
        if let Some((id, granted)) = self.people.get_key_value(user) {
            out.push(authz::Grant {
                holder: authz::Holder::User(id.as_str()),
                level: granted.level,
            });
        }
        for group in groups {
            // A stored Group that breaks the rule (edited by hand) is in
            // nobody's Groups.
            if Group::check(group).is_err() {
                continue;
            }
            if let Some((group, granted)) = self.groups.get_key_value(*group) {
                out.push(authz::Grant {
                    holder: authz::Holder::Group(group.as_str()),
                    level: granted.level,
                });
            }
        }
        if let Some(granted) = &self.everyone {
            out.push(authz::Grant {
                holder: authz::Holder::Everyone,
                level: granted.level,
            });
        }
        Some(())
    }

    /// How many Grants Groups of the platform hold: what one decision
    /// looks up membership for.
    pub(crate) fn platform_group_count(&self) -> usize {
        self.platform_groups.len()
    }

    /// Each Grant in the API's order (everyone's first, then Groups by
    /// name in byte order, of two of one name the directory's first, then
    /// people by id in byte order, then pending addresses by address in
    /// byte order), with what holds it.
    pub(crate) fn each(&self) -> impl Iterator<Item = HeldBy<'_>> {
        let everyone = self.everyone.iter().map(|granted| HeldBy {
            kind: EntryKind::Everyone,
            name: "",
            granted,
        });
        let directory = self.groups.iter().map(|(group, granted)| HeldBy {
            kind: EntryKind::Group,
            name: group.as_str(),
            granted,
        });
        let platform = self.platform_groups.iter().map(|(group, granted)| HeldBy {
            kind: EntryKind::PlatformGroup,
            name: group.as_str(),
            granted,
        });
        let groups = Merged {
            first: directory.peekable(),
            second: platform.peekable(),
        };
        let people = self.people.iter().map(|(id, granted)| HeldBy {
            kind: EntryKind::User,
            name: id.as_str(),
            granted,
        });
        let odd = self.odd_people.iter().map(|(id, granted)| HeldBy {
            kind: EntryKind::User,
            name: id.as_str(),
            granted,
        });
        let pending = self.pending.iter().map(|(address, granted)| HeldBy {
            kind: EntryKind::Email,
            name: address.as_str(),
            granted,
        });
        // A person by an id edited by hand is in its place among the ids.
        let people = Merged {
            first: people.peekable(),
            second: odd.peekable(),
        };
        everyone.chain(groups).chain(people).chain(pending)
    }
}

/// Two runs of Grants, each in byte order of its names, in one order: by
/// name in byte order, of two of one name the first run's first (both kinds
/// of Group, the directory's first; people by a valid id and by one edited
/// by hand, which never share a name).
struct Merged<F: Iterator, S: Iterator> {
    first: std::iter::Peekable<F>,
    second: std::iter::Peekable<S>,
}

impl<'a, F, S> Iterator for Merged<F, S>
where
    F: Iterator<Item = HeldBy<'a>>,
    S: Iterator<Item = HeldBy<'a>>,
{
    type Item = HeldBy<'a>;

    fn next(&mut self) -> Option<HeldBy<'a>> {
        let first = match (self.first.peek(), self.second.peek()) {
            (Some(f), Some(s)) => f.name.as_bytes() <= s.name.as_bytes(),
            (Some(_), None) => true,
            (None, _) => false,
        };
        if first {
            self.first.next()
        } else {
            self.second.next()
        }
    }
}

/// One Grant and what holds it, borrowed from memory.
pub(crate) struct HeldBy<'a> {
    pub(crate) kind: EntryKind,
    pub(crate) name: &'a str,
    pub(crate) granted: &'a Granted,
}

impl HeldBy<'_> {
    /// Its holder, owned (copied once, into an answer).
    pub(crate) fn named(&self) -> Named {
        Named::of_stored(self.kind, self.name.to_owned())
    }
}
