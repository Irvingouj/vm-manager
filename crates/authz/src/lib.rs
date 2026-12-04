//! The Authorization decision (blackbox/CONTRACT.md, "Lower seam: the
//! Authorization decision" and "The Application's own database: The
//! Authorization decision"; ADR 0003): whether an operation may run, decided
//! from the request in flight, who it acts as, whether its target is the
//! Application's own database, and, for a Resource, the serving Version's
//! Declared access, whether the Resource is registered, and the Grants
//! that reach the User (their own, their Groups', everyone's). It knows nothing of HTTP, Postgres or V8.
//!
//! The interface is the contract's, exactly. Its tests are in `tests/` and
//! were written before the decision itself.

/// How much of a Resource a Grant opens. Each level includes the one before:
/// `Structure` < `Read` < `Write`.
///
/// The one type for the three words, wherever they are written or read (a
/// Manifest, a Grant, a refusal, a log field, a column): `word` and `of` are
/// the only place the words are spelt, and serde reads and writes the same
/// ones. (This crate has no access to `vibe`'s `words!` macro, so the enum is
/// written out here; a unit test of `vibe` pins the words.)
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum AccessLevel {
    #[serde(rename = "structure")]
    Structure,
    #[serde(rename = "read")]
    Read,
    #[serde(rename = "write")]
    Write,
}

impl AccessLevel {
    /// Every level, lowest first.
    pub const ALL: &'static [Self] = &[Self::Structure, Self::Read, Self::Write];

    /// The word on the wire, in the log and in a column.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::Structure => "structure",
            Self::Read => "read",
            Self::Write => "write",
        }
    }

    /// The level a word names, exactly as written.
    #[must_use]
    pub fn of(word: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|level| level.word() == word)
    }
}

/// Who holds a Grant: a person, by their user id; a Group from the
/// directory; a Group of the platform; or everyone signed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Holder<'a> {
    User(&'a str),
    Group(&'a str),
    PlatformGroup(&'a str),
    Everyone,
}

/// A Platform administrator's statement that a holder may reach the
/// Resource at a level.
#[derive(Clone, Copy, Debug)]
pub struct Grant<'a> {
    pub holder: Holder<'a>,
    pub level: AccessLevel,
}

/// Who an operation acts as: the User of the request in flight, or the
/// Application itself (only ever on its own database).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, serde::Serialize, serde::Deserialize)]
pub enum Actor {
    #[serde(rename = "user")]
    User,
    #[serde(rename = "application")]
    Application,
}

impl Actor {
    /// Both actors.
    pub const ALL: &'static [Self] = &[Self::User, Self::Application];

    /// The word on the wire, in the log and in a column.
    #[must_use]
    pub const fn word(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Application => "application",
        }
    }

    /// The actor a word names, exactly as written.
    #[must_use]
    pub fn of(word: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|actor| actor.word() == word)
    }
}

/// Everything the decision may depend on.
#[derive(Clone, Copy, Debug)]
pub struct Question<'a> {
    /// Is there a request in flight?
    pub request_in_flight: bool,
    /// Who the operation acts as.
    pub actor: Actor,
    /// The id of the User whose request it is. Looked at only where
    /// `groups` is.
    pub user: &'a str,
    /// Is the target the Application's own database? When true, `declared`,
    /// `registered`, `grants` and `groups` do not matter.
    pub own_database: bool,
    /// The Groups from the directory of the User whose request it is.
    pub groups: &'a [&'a str],
    /// The Groups of the platform the User is a member of now.
    pub platform_groups: &'a [&'a str],
    /// What the serving Version declares for the Resource asked for, if anything.
    pub declared: Option<AccessLevel>,
    /// Is a Resource of that name registered?
    pub registered: bool,
    /// The Grants on that Resource.
    pub grants: &'a [Grant<'a>],
    /// The level the operation needs.
    pub needed: AccessLevel,
}

/// The answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision<'a> {
    /// `through` is the Grant that decided; `None` on the Application's own
    /// database.
    Allow {
        through: Option<Holder<'a>>,
    },
    Refuse(Reason<'a>),
}

/// Why an operation is refused, in the order the checks are made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason<'a> {
    NoRequest,
    NotOwnDatabase,
    NotDeclared,
    NotRegistered,
    DeclaredLower {
        declared: AccessLevel,
        needed: AccessLevel,
    },
    NoGrant {
        held: Option<AccessLevel>,
        through: Option<Holder<'a>>,
        needed: AccessLevel,
    },
}

/// Decides whether the operation in `question` may run.
///
/// The checks are made in the contract's order, and the first that fails
/// refuses: a request in flight; then the Application's own database is
/// allowed, to either actor, with nothing else asked; then acting as the
/// Application on a Resource is refused; then, for the User on a Resource: a
/// declaration of the Resource; the Resource registered; declared at the
/// level needed or above; a Grant that reaches the User at the level needed
/// or above. A User holds the highest level of the Grants that reach them
/// ([`held`]); ids and Groups are compared exactly, byte for byte.
///
/// It allocates nothing: one pass over `grants`, each compared with the
/// User's id and Groups. The caller passes the Grants of the Resource it
/// holds for this User (their own, their Groups', everyone's), so the pass
/// is over at most two more than their Groups.
pub fn decide<'a>(question: &Question<'a>) -> Decision<'a> {
    if !question.request_in_flight {
        return Decision::Refuse(Reason::NoRequest);
    }
    if question.own_database {
        return Decision::Allow { through: None };
    }
    if question.actor == Actor::Application {
        return Decision::Refuse(Reason::NotOwnDatabase);
    }
    let Some(declared) = question.declared else {
        return Decision::Refuse(Reason::NotDeclared);
    };
    if !question.registered {
        return Decision::Refuse(Reason::NotRegistered);
    }
    if declared < question.needed {
        return Decision::Refuse(Reason::DeclaredLower {
            declared,
            needed: question.needed,
        });
    }
    let found = held(
        Whom {
            user: question.user,
            groups: question.groups,
            platform_groups: question.platform_groups,
        },
        question.grants,
    );
    match found {
        Some(Held { level, through }) if level >= question.needed => Decision::Allow {
            through: Some(through),
        },
        _ => Decision::Refuse(Reason::NoGrant {
            held: found.map(|held| held.level),
            through: found.map(|held| held.through),
            needed: question.needed,
        }),
    }
}

/// The level a User holds, and the Grant that gives it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Held<'a> {
    pub level: AccessLevel,
    pub through: Holder<'a>,
}

/// The User a level is asked for: their id, their Groups from the
/// directory and their Groups of the platform.
#[derive(Clone, Copy, Debug)]
pub struct Whom<'a> {
    pub user: &'a str,
    pub groups: &'a [&'a str],
    pub platform_groups: &'a [&'a str],
}

/// Whether a Grant held by `holder` reaches the User `whom`: a Group from
/// the directory through `groups` only, a Group of the platform through
/// `platform_groups` only.
fn reaches(holder: Holder<'_>, whom: Whom<'_>) -> bool {
    match holder {
        Holder::User(id) => !whom.user.is_empty() && id == whom.user,
        Holder::Group(group) => whom.groups.contains(&group),
        Holder::PlatformGroup(group) => whom.platform_groups.contains(&group),
        Holder::Everyone => true,
    }
}

/// A Group's place among Groups: its name's bytes, then the directory's
/// before the platform's of one name.
fn group_place(holder: Holder<'_>) -> Option<(&[u8], u8)> {
    match holder {
        Holder::Group(name) => Some((name.as_bytes(), 0)),
        Holder::PlatformGroup(name) => Some((name.as_bytes(), 1)),
        Holder::User(_) | Holder::Everyone => None,
    }
}

/// Of two holders giving one level, whether `a` is named before `b`: the
/// person's own, then Groups by name in byte order with the directory's
/// first of two of one name, then everyone.
fn named_before(a: Holder<'_>, b: Holder<'_>) -> bool {
    match (a, b) {
        (Holder::User(_), Holder::User(_)) => false,
        (Holder::User(_), _) => true,
        (_, Holder::User(_)) | (Holder::Everyone, _) => false,
        (_, Holder::Everyone) => true,
        _ => match (group_place(a), group_place(b)) {
            (Some(a), Some(b)) => a < b,
            _ => false,
        },
    }
}

/// The highest level of the Grants that reach the User `whom` (their own,
/// their Groups' of both kinds, everyone's), and the Grant that decides, by
/// the order [`named_before`] says, if any: the level a User holds on a
/// Resource, by the same ordering the decision uses (the platform's API
/// shows it as `your_access`). Allocates nothing.
pub fn held<'a>(whom: Whom<'_>, grants: &[Grant<'a>]) -> Option<Held<'a>> {
    let mut best: Option<Held<'a>> = None;
    for grant in grants {
        if !reaches(grant.holder, whom) {
            continue;
        }
        let better = match best {
            None => true,
            Some(held) => {
                grant.level > held.level
                    || (grant.level == held.level && named_before(grant.holder, held.through))
            }
        };
        if better {
            best = Some(Held {
                level: grant.level,
                through: grant.holder,
            });
        }
    }
    best
}
