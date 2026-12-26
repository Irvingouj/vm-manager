use std::borrow::Cow;
use std::time::Duration;

use tokio_postgres::Row;

use crate::migration_text::MigrationRule;
use crate::platform_db::{Cause, DbError, FromRow};

/// One migration of a Version, as `drizzle-kit` generated it.
#[derive(Clone, Debug)]
pub struct Migration {
    pub name: String,
    pub sql: String,
    /// Of `sql`'s UTF-8 bytes, in lower-case hex.
    pub sha256: String,
}

impl Migration {
    pub fn new(name: String, sql: String) -> Self {
        let sha256 = crate::hex::sha256(sql.as_bytes());
        Self { name, sql, sha256 }
    }
}

/// A migration as a Version's record or the own database's record holds
/// it.
#[derive(Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Recorded {
    pub name: String,
    pub sha256: String,
}

/// A migration as the own database's record holds it, by the columns
/// `name` and `sha256`.
impl FromRow for Recorded {
    type Error = tokio_postgres::Error;

    fn from_row(row: &Row) -> Result<Self, tokio_postgres::Error> {
        Ok(Self {
            name: row.try_get("name")?,
            sha256: row.try_get("sha256")?,
        })
    }
}

/// A Version already has digests. The tool computes one from a project
/// file only after its name matches an existing position.
pub(crate) trait ProposedMigration {
    fn name(&self) -> &str;
    fn sha256(&self) -> Cow<'_, str>;
}

impl ProposedMigration for Migration {
    fn name(&self) -> &str {
        &self.name
    }

    fn sha256(&self) -> Cow<'_, str> {
        Cow::Borrowed(&self.sha256)
    }
}

pub(crate) struct Difference<'record, 'project> {
    pub position: usize,
    pub recorded: &'record str,
    pub reason: Mismatch<'project>,
}

pub(crate) enum Mismatch<'a> {
    Missing,
    Name(&'a str),
    Content,
}

impl Recorded {
    fn difference<'a>(&self, proposed: &'a impl ProposedMigration) -> Option<Mismatch<'a>> {
        if self.name != proposed.name() {
            Some(Mismatch::Name(proposed.name()))
        } else if self.sha256 != proposed.sha256() {
            Some(Mismatch::Content)
        } else {
            None
        }
    }

    pub(super) fn matches(&self, migration: &Migration) -> bool {
        self.difference(migration).is_none()
    }
}

/// The recorded migrations must be an exact prefix. Report the first
/// difference, even when the proposed list is also shorter.
pub(crate) fn first_difference<'r, 'p>(
    earlier: impl IntoIterator<Item = &'r Recorded>,
    list: &'p [impl ProposedMigration],
) -> Option<Difference<'r, 'p>> {
    earlier
        .into_iter()
        .enumerate()
        .find_map(|(position, record)| {
            let reason = match list.get(position) {
                Some(proposed) => record.difference(proposed)?,
                None => Mismatch::Missing,
            };
            Some(Difference {
                position,
                recorded: &record.name,
                reason,
            })
        })
}

pub fn continues(earlier: &[Recorded], list: &[Migration]) -> bool {
    earlier.len() <= list.len() && first_difference(earlier, list).is_none()
}

/// Why a Version's own database could not be prepared.
#[derive(Debug, thiserror::Error)]
pub enum Problem {
    /// The list does not begin with the migrations the own database has
    /// had.
    #[error("the list does not begin with the migrations the own database has had")]
    Diverged,
    /// The shared deadline expired before COMMIT was sent.
    #[error("the Version's migrations timed out")]
    MigrationTimedOut,
    /// A migration failed in the database; nothing was applied.
    #[error("a migration failed in the database ({code})")]
    Failed {
        migration: String,
        /// Postgres's SQLSTATE.
        code: String,
        /// Postgres's message.
        message: String,
    },
    /// A migration broke a rule of the platform's; nothing was applied.
    #[error("a migration broke the platform's rule {}", rule.word())]
    Refused {
        /// The migration whose text broke the rule, or after which the
        /// check failed.
        migration: String,
        /// The rule, in kebab-case.
        rule: MigrationRule,
        /// What was found, where, and what to do instead.
        message: String,
    },
    /// The own database could not be made ready or reached. `step` is a
    /// fixed name and description, `cause` why, as it was seen (with
    /// Postgres's SQLSTATE if it gave one): never Postgres's message, which
    /// could name a role beside the word password.
    #[error("the own database could not be made ready or reached ({})", step.words)]
    Unavailable { step: Step, cause: Cause },
    /// The own database is not served now (no key, a value that does not
    /// open, a row still in clear): nothing was applied and nothing
    /// recorded (blackbox/CONTRACT.md, "Resources and Grants in full: At
    /// start").
    #[error("the own database is not served now")]
    NotServed,
    /// The program was started without the installation's key, and this
    /// Application has no own database: a first Version is `409`
    /// `no-secret-key` and nothing of it is kept.
    #[error("the program was started without the installation's key")]
    NoSecretKey,
}

/// A step of making, readying or using an own database: a short fixed name
/// (lower-case words joined by `-`, the same in every run) and what it
/// does, in words. The names are the program's own list: those of the
/// consts below, each documented by its words.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub name: &'static str,
    pub words: &'static str,
}

impl Step {
    const fn new(name: &'static str, words: &'static str) -> Self {
        Self { name, words }
    }

    /// The same step, said more precisely.
    pub(super) const fn said(self, words: &'static str) -> Self {
        Self {
            name: self.name,
            words,
        }
    }
}

/// The steps of an own database (see [`Step`]).
pub mod steps {
    use super::Step;

    pub const KEYS: Step = Step::new("own-database-keys", "reading the own database's keys");
    pub const ROTATE_KEYS: Step = Step::new(
        "own-database-rotate-keys",
        "rotating the own database's identity keys",
    );
    pub const VERIFIERS: Step = Step::new(
        "own-database-verifiers",
        "deriving the own database's role verifiers",
    );
    pub const COMPARE: Step = Step::new(
        "own-database-compare",
        "comparing the own database's structure",
    );
    pub const CAPTURE: Step = Step::new("own-database-capture", "putting the capture back");
    pub const CAPTURE_CHECK: Step = Step::new(
        "own-database-capture-check",
        "writing the capture-check entry",
    );
    pub const KEPT: Step = Step::new(
        "own-database-kept",
        "reading what is kept of the own database",
    );
    pub const STRUCTURE_KEEP: Step = Step::new(
        "own-database-structure-keep",
        "keeping the own database's structure",
    );
    pub const STRUCTURE_READ: Step = Step::new(
        "own-database-structure-read",
        "reading the own database's structure",
    );
    pub const NAME: Step = Step::new("own-database-name", "naming the own database");
    pub const RECORD_READY: Step = Step::new(
        "own-database-record-ready",
        "recording the own database as ready",
    );
    pub const PASSWORDS: Step = Step::new(
        "own-database-passwords",
        "choosing the own database's passwords",
    );
    pub const ROLES: Step = Step::new("own-database-roles", "creating the own database's roles");
    pub const CREATE: Step = Step::new("own-database-create", "creating the own database");
    pub const OWNER: Step = Step::new(
        "own-database-owner",
        "giving the own database to its platform role",
    );
    pub const PRIVILEGES: Step = Step::new(
        "own-database-privileges",
        "setting up the own database's privileges",
    );
    pub const SCHEMA: Step = Step::new(
        "own-database-schema",
        "making sure of the platform's schema vm",
    );
    pub const SET_UP: Step = Step::new("own-database-set-up", "setting up the own database");
    pub const TURN: Step = Step::new(
        "own-database-turn",
        "waiting for the own database's migrations to end",
    );
    pub const FORM: Step = Step::new("own-database-form", "bringing the own database to form");
    pub const FORM_READ: Step =
        Step::new("own-database-form-read", "reading the own database's form");
    pub const FORM_RECORD: Step = Step::new(
        "own-database-form-record",
        "recording the own database's form",
    );
    pub const CONNECT: Step = Step::new(
        "own-database-connect",
        "connecting to the own database as its platform role",
    );
    pub const MIGRATION_ROLE_OPEN: Step = Step::new(
        "own-database-migration-role-open",
        "letting the migration role log in",
    );
    pub const MIGRATION_ROLE_CLOSE: Step = Step::new(
        "own-database-migration-role-close",
        "closing the migration role",
    );
    pub const MIGRATION_ROLE_SESSIONS: Step = Step::new(
        "own-database-migration-role-sessions",
        "ending the migration role's sessions",
    );
    pub const MIGRATION_CONNECT: Step = Step::new(
        "own-database-migration-connect",
        "connecting to the own database as its migration role",
    );
    pub const MIGRATIONS_RECORD: Step = Step::new(
        "own-database-migrations-record",
        "reading the record of migrations",
    );
    pub const MIGRATIONS_TEXT: Step = Step::new(
        "own-database-migrations-text",
        "reading the migrations' text",
    );
    pub const MIGRATE: Step = Step::new("own-database-migrate", "applying migrations");
    pub const PASSWORDS_REPLACED: Step = Step::new(
        "own-database-passwords-replaced",
        "replacing the own database's role passwords",
    );
}

impl Problem {
    /// A fixed description, for the program's log.
    pub(super) fn step(&self) -> &'static str {
        match self {
            Self::Diverged => "the migrations diverged",
            Self::MigrationTimedOut => "the Version's migrations timed out",
            Self::Failed { .. } => "a migration failed",
            Self::Refused { .. } => "a migration was refused",
            Self::Unavailable { step, .. } => step.words,
            Self::NotServed => "the own database is not served",
            Self::NoSecretKey => "a first Version without the installation's key",
        }
    }

    pub(super) fn unavailable(step: Step, error: &DbError) -> Self {
        Self::Unavailable {
            step,
            // Copied: a small value (an SQLSTATE at most), once per failure.
            cause: error.cause().clone(),
        }
    }

    pub(super) fn postgres(step: Step, error: &tokio_postgres::Error) -> Self {
        Self::Unavailable {
            step,
            cause: Cause::of(error),
        }
    }

    /// `limit` passed: the whole time `step` was given.
    pub(super) fn timed_out(step: Step, limit: Duration) -> Self {
        Self::Unavailable {
            step,
            cause: Cause::TimedOut(limit),
        }
    }

    /// What `work` comes to, if it ends within `limit`: else `step` timed out.
    pub(super) async fn within<T>(
        step: Step,
        limit: Duration,
        work: impl Future<Output = T>,
    ) -> Result<T, Self> {
        tokio::time::timeout(limit, work)
            .await
            .map_err(|_| Self::timed_out(step, limit))
    }

    /// Something that should not happen happened: `step` says what. Not a
    /// timeout, not Postgres's refusal: an answer the program did not
    /// expect.
    pub(super) fn internal(step: Step) -> Self {
        Self::Unavailable {
            step,
            cause: Cause::Server(None),
        }
    }

    pub(super) fn refused(migration: &Migration, rule: MigrationRule, message: String) -> Self {
        Self::Refused {
            migration: migration.name.clone(),
            rule,
            message,
        }
    }
}
