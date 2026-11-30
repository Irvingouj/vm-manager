//! The Authorization decision (blackbox/CONTRACT.md, "Lower seam: the
//! Authorization decision" and "The Application's own database: The
//! Authorization decision"; ADR 0003): whether an operation may run, decided
//! from the request in flight, who it acts as, whether its target is the
//! Application's own database, and, for a Resource, the serving Version's
//! Declared access, whether the Resource is registered, and the Grants of
//! the User's Groups. It knows nothing of HTTP, Postgres or V8.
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

/// A Platform administrator's statement that a Group may reach the Resource
/// at a level.
#[derive(Clone, Copy, Debug)]
pub struct Grant<'a> {
    pub group: &'a str,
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
    /// Is the target the Application's own database? When true, `declared`,
    /// `registered`, `grants` and `groups` do not matter.
    pub own_database: bool,
    /// The Groups of the User whose request it is.
    pub groups: &'a [&'a str],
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
pub enum Decision {
    Allow,
    Refuse(Reason),
}

/// Why an operation is refused, in the order the checks are made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reason {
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
/// level needed or above; a Grant to one of the User's Groups at the level
/// needed or above. A User holds the highest level any of their Groups is
/// granted; Groups are compared exactly, byte for byte.
pub fn decide(question: &Question<'_>) -> Decision {
    if !question.request_in_flight {
        return Decision::Refuse(Reason::NoRequest);
    }
    if question.own_database {
        return Decision::Allow;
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
    let held = held(question.groups, question.grants);
    match held {
        Some(level) if level >= question.needed => Decision::Allow,
        _ => Decision::Refuse(Reason::NoGrant {
            held,
            needed: question.needed,
        }),
    }
}

/// The highest level any of `groups` is granted, if any: the level a User
/// holds on a Resource, by the same ordering the decision uses (the
/// platform's API shows it as `your_access`).
pub fn held(groups: &[&str], grants: &[Grant<'_>]) -> Option<AccessLevel> {
    grants
        .iter()
        .filter(|grant| groups.contains(&grant.group))
        .map(|grant| grant.level)
        .max()
}
