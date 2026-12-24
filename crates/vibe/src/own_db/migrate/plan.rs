//! Keep each statement attached to the SQL the parser checked. The
//! transaction can only select a suffix of this same Version's plan.

use tokio::sync::oneshot;
use tokio::time::Instant;

use super::super::{PREPARING, first_difference};
use super::{
    AppliedRow, Migration, OwnDatabases, Problem, Recorded, continues, ensure_time, migration_text,
    steps, timed_out,
};

pub(super) struct Plan<'m> {
    list: &'m [Migration],
    checked: Vec<Checked<'m>>,
}

pub(super) struct Checked<'m> {
    position: usize,
    migration: &'m Migration,
    statements: Vec<migration_text::CheckedStatement>,
}

impl<'m> Checked<'m> {
    pub(super) fn position(&self) -> usize {
        self.position
    }

    pub(super) fn migration(&self) -> &'m Migration {
        self.migration
    }

    /// A deferred trigger can itself rewrite a table. Give it the last
    /// statement number so the next learning run can read that table first.
    pub(super) fn statements(&self) -> impl Iterator<Item = Result<Statement<'_>, Problem>> {
        self.statements
            .iter()
            .map(|statement| {
                let range = &statement.range;
                let sql =
                    self.migration.sql.get(range.clone()).ok_or_else(|| {
                        Problem::internal(steps::MIGRATE.said(
                            "applying migrations: a statement's place in its migration was lost",
                        ))
                    })?;
                Ok(Statement {
                    sql,
                    line: Some(range.start),
                    kind: statement.kind,
                })
            })
            .chain([Ok(Statement {
                sql: "SET CONSTRAINTS ALL IMMEDIATE",
                line: None,
                kind: migration_text::StatementKind::Other,
            })])
    }
}

pub(super) struct Statement<'m> {
    sql: &'m str,
    line: Option<usize>,
    pub(super) kind: migration_text::StatementKind,
}

impl<'m> Statement<'m> {
    pub(super) fn sql(&self) -> &'m str {
        self.sql
    }

    pub(super) fn description(&self, migration: &Migration) -> String {
        match self.line {
            Some(start) => format!(
                "the statement on line {}",
                migration_text::line_of(&migration.sql, start)
            ),
            None => "a deferred trigger it left to run at its end".to_owned(),
        }
    }
}

/// Only a complete record passes verification. In a fresh session the
/// exact prior prefix also establishes that the suffix was rolled back.
pub(super) enum Evidence {
    Complete,
    Previous,
    Inconclusive,
}

/// Always nonempty. Application and recording visit exactly the same
/// checked entries, with positions relative to the original Version.
pub(super) struct Pending<'a> {
    first: &'a Checked<'a>,
    rest: &'a [Checked<'a>],
    expected: &'a [Migration],
}

impl<'a> Pending<'a> {
    pub(super) fn first(&self) -> &'a Checked<'a> {
        self.first
    }

    pub(super) fn rest(&self) -> &'a [Checked<'a>] {
        self.rest
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &'a Checked<'a>> {
        std::iter::once(self.first).chain(self.rest)
    }

    pub(super) fn evidence(&self, record: &[AppliedRow]) -> Evidence {
        let len = record.len();
        if len != self.expected.len() && len != self.first.position {
            return Evidence::Inconclusive;
        }
        let matches =
            record
                .iter()
                .zip(self.expected)
                .enumerate()
                .all(|(index, (row, expected))| {
                    usize::try_from(row.place) == Ok(index)
                        && row.recorded.matches(expected)
                        && row.sql_sha256 == expected.sha256
                });
        if !matches {
            Evidence::Inconclusive
        } else if len == self.expected.len() {
            Evidence::Complete
        } else {
            Evidence::Previous
        }
    }

    pub(super) fn verify(&self, record: &[AppliedRow]) -> Result<(), Problem> {
        match self.evidence(record) {
            Evidence::Complete => Ok(()),
            Evidence::Previous | Evidence::Inconclusive => {
                Err(Problem::internal(steps::MIGRATE.said(
                    "applying migrations: the record of migrations did not read back as written",
                )))
            }
        }
    }
}

impl<'m> Plan<'m> {
    /// Check the whole suffix before opening the migration role. A parser
    /// that outlives this wait can neither dispatch SQL nor yield a plan.
    pub(super) async fn check(
        databases: &OwnDatabases,
        list: &'m [Migration],
        applied: &[Recorded],
        deadline: Instant,
    ) -> Result<Option<Self>, Problem> {
        if !continues(applied, list) {
            return Err(Problem::Diverged);
        }
        let pending = list.get(applied.len()..).ok_or(Problem::Diverged)?;
        if pending.is_empty() {
            return Ok(None);
        }
        let ranges = parse(databases, pending, deadline).await?;
        let checked = list
            .iter()
            .enumerate()
            .skip(applied.len())
            .zip(ranges)
            .map(|((position, migration), statements)| Checked {
                position,
                migration,
                statements,
            })
            .collect();
        Ok(Some(Self { list, checked }))
    }

    /// A competitor may have applied more of this exact list. A shorter
    /// record would require unparsed SQL and must fail closed.
    pub(super) fn under_lock(
        &self,
        applied: &[AppliedRow],
    ) -> Result<Option<Pending<'_>>, Problem> {
        if applied.len() > self.list.len()
            || first_difference(applied.iter().map(|row| &row.recorded), self.list).is_some()
        {
            return Err(Problem::Diverged);
        }
        let mut remaining = self.checked.as_slice();
        while let Some((step, rest)) = remaining.split_first() {
            if step.position >= applied.len() {
                break;
            }
            remaining = rest;
        }
        let Some((first, rest)) = remaining.split_first() else {
            return Ok(None);
        };
        if first.position != applied.len() {
            return Err(Problem::internal(steps::MIGRATE.said(
                "applying migrations: the record of migrations changed meanwhile",
            )));
        }
        Ok(Some(Pending {
            first,
            rest,
            expected: self.list,
        }))
    }
}

/// The JoinSet retains no SQL or ranges from a completed parse. A timed
/// out parser still occupies a place until it returns from the current
/// migration and sees that its receiver has gone away.
async fn parse(
    databases: &OwnDatabases,
    pending: &[Migration],
    deadline: Instant,
) -> Result<Vec<Vec<migration_text::CheckedStatement>>, Problem> {
    ensure_time(deadline)?;
    // A blocking parser needs its own text. Only SQL crosses the
    // thread boundary. The names, digests and original SQL stay here.
    let texts: Vec<String> = pending.iter().map(|m| m.sql.clone()).collect();
    let (done, result) = oneshot::channel();
    {
        let mut parsing = databases.parsing.lock();
        while parsing.try_join_next().is_some() {}
        if parsing.len() >= PREPARING {
            return Err(Problem::internal(steps::MIGRATIONS_TEXT));
        }
        #[expect(
            clippy::disallowed_methods,
            reason = "owner: OwnDatabases.parsing; bound: PREPARING including abandoned parses"
        )]
        let _worker = parsing.spawn_blocking(move || {
            let mut ranges = Vec::with_capacity(texts.len());
            for (index, sql) in texts.into_iter().enumerate() {
                if done.is_closed() {
                    return;
                }
                match migration_text::checked_statements(&sql) {
                    Ok(statements) => ranges.push(statements),
                    Err(refusal) => {
                        drop(done.send(Err((index, refusal))));
                        return;
                    }
                }
            }
            drop(done.send(Ok(ranges)));
        });
    }
    let parsed = tokio::time::timeout_at(deadline, result)
        .await
        .map_err(|_| timed_out())?
        .map_err(|_| Problem::internal(steps::MIGRATIONS_TEXT))?;
    ensure_time(deadline)?;
    let ranges = match parsed {
        Err((index, refusal)) => {
            let migration = pending
                .get(index)
                .ok_or_else(|| Problem::internal(steps::MIGRATIONS_TEXT))?;
            return Err(Problem::refused(migration, refusal.rule, refusal.message));
        }
        Ok(ranges) => ranges,
    };
    if ranges.len() != pending.len() {
        return Err(Problem::internal(steps::MIGRATIONS_TEXT));
    }
    Ok(ranges)
}
