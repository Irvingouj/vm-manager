use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::sync::atomic::Ordering;

use crate::platform_db::Transaction;
use tokio::time::Instant;
use tokio_postgres::{CancelToken, NoTls, Row};

use crate::application_name::ApplicationName;
use crate::executor::{self, IdentityKey, LabelActor};
use crate::log;
use crate::migration_text::{self, MigrationRule};
use crate::platform_db::{FromRow, SearchPath, Verbatim, all};
use crate::structure::TableName;
use crate::user::UserId;

use super::known::{Known, Names, Secret};
use super::problem::{Migration, Problem, Recorded, continues, steps};
use super::structure::{record_digest, structure_rows};
use super::{
    CANCEL_GRACE, CLOSE_TIMEOUT, CaptureRow, CaptureState, MIGRATION_TIMEOUT, MIGRATIONS_LOCK,
    OwnDatabases,
};

mod plan;
mod transaction;

use plan::{Checked, Plan, Statement};

impl OwnDatabases {
    /// Applies the migrations of `list` the own database has not had, as
    /// sent by the Contributor `sender` for the Application `application`,
    /// within [`MIGRATION_TIMEOUT`]:
    ///
    /// 1. as the platform's role: the own database brought to form, its
    ///    keys and its record of migrations read; the list must continue
    ///    the record;
    /// 2. every pending migration's text split into single statements, and
    ///    its rules checked ([`migration_text`]): nothing is sent unless
    ///    every one passes;
    /// 3. the migration role let in with a fresh password, and the pending
    ///    migrations applied on its session in one transaction
    ///    ([`Deployment::apply`]);
    /// 4. whatever became of them, the migration role closed again.
    pub(super) async fn migrate(
        &self,
        known: &Known,
        application: &ApplicationName,
        sender: &UserId,
        list: &[Migration],
    ) -> Result<(), Problem> {
        let deadline = Instant::now() + MIGRATION_TIMEOUT;
        let _turn = tokio::time::timeout_at(deadline, known.turn.lock())
            .await
            .map_err(|_| timed_out())?;
        tokio::time::timeout_at(deadline, self.ensure_form_in_turn(application, known))
            .await
            .map_err(|_| timed_out())??;
        // What something else changed is found, said and put right before
        // the Version's migrations (blackbox/CONTRACT.md, "What something
        // else changed"); one that cannot be compared now is at the next
        // occasion.
        let names = self.names(known.number)?;
        let applied = tokio::time::timeout_at(deadline, async {
            let connection = self.compare_for_version(application, known, &names).await?;
            // Always read again outside the comparison's snapshot. A
            // successful comparison saves only the connection setup.
            let rows = connection
                .client()
                .query(
                    "SELECT name, sha256 FROM vm.migrations ORDER BY position",
                    &[],
                )
                .await
                .map_err(|e| Problem::postgres(steps::MIGRATIONS_RECORD, &e))?;
            let applied = all::<Recorded>(&rows)
                .map_err(|e| Problem::postgres(steps::MIGRATIONS_RECORD, &e))?;
            Ok::<_, Problem>(applied)
        })
        .await
        .map_err(|_| timed_out())??;
        // The migration reconciles stale keys if needed, then holds the read
        // side of the own database's keys from reading them until its
        // transaction ends: a rotation waits for it, and the migration uses
        // one current pair throughout (ADR 0051).
        let keys = tokio::time::timeout_at(deadline, self.keys_for_use(application, known))
            .await
            .map_err(|_| timed_out())??;
        let key = keys
            .as_ref()
            .map(|state| state.key())
            .ok_or_else(|| Problem::internal(steps::KEYS))?;
        let Some(plan) = Plan::check(self, list, &applied, deadline).await? else {
            return Ok(());
        };
        let deployment = Deployment {
            known,
            application,
            sender,
            key,
            plan,
            deadline,
        };
        ensure_time(deadline)?;
        // Opening may succeed after a lost answer. Attempt the independent
        // close in every case once we have asked to open the role.
        let outcome = match tokio::time::timeout_at(deadline, self.open_owner(&names)).await {
            Ok(Ok(password)) => deployment.apply(self, &names, &password).await,
            Ok(Err(problem)) => Err(problem),
            Err(_) => Err(timed_out()),
        };
        // The migration's transaction has ended: a rotation need not wait
        // for closing the migration role.
        drop(keys);
        let closed = Problem::within(
            steps::MIGRATION_ROLE_CLOSE,
            CLOSE_TIMEOUT,
            self.close_owner(&names, known),
        )
        .await
        .and_then(|closed| closed);
        if let Err(problem) = closed {
            // Tried again before the own database is next used.
            known.in_form.store(false, Ordering::Release);
            log::report(&MigrationRoleNotClosed {
                application: application.as_str(),
                problem: problem.step(),
            });
        }
        outcome
    }
}

/// One Version and its credentials. Retries use this same checked list,
/// identity and deadline, each on a fresh connection.
struct Deployment<'a> {
    known: &'a Known,
    application: &'a ApplicationName,
    sender: &'a UserId,
    key: &'a IdentityKey,
    plan: Plan<'a>,
    deadline: Instant,
}

impl Deployment<'_> {
    async fn apply(
        &self,
        databases: &OwnDatabases,
        names: &Names,
        password: &Secret,
    ) -> Result<(), Problem> {
        let mut learnt = Learnt::new();
        for run in 1..=RUNS {
            let round = if run == RUNS {
                Round::Last
            } else {
                Round::Learning
            };
            ensure_time(self.deadline)?;
            let mut connection = tokio::time::timeout_at(
                self.deadline,
                databases.connect(names, &names.owner, password, SearchPath::Usual),
            )
            .await
            .map_err(|_| timed_out())?
            .map_err(|e| Problem::unavailable(steps::MIGRATION_CONNECT, &e))?;
            match transaction::attempt(connection.client_mut(), databases, self, &learnt, round)
                .await?
            {
                Ran::Committed | Ran::Current => return Ok(()),
                Ran::Learnt(found) => {
                    for (statement, tables) in found {
                        learnt.entry(statement).or_default().extend(tables);
                    }
                }
            }
        }
        Err(Problem::internal(steps::MIGRATE.said(
            "applying migrations: the last run neither committed nor refused",
        )))
    }
}

fn timed_out() -> Problem {
    Problem::MigrationTimedOut
}

// A timeout still polls its inner future once when the deadline has
// passed. Never start a new operation with an expired budget.
fn ensure_time(deadline: Instant) -> Result<(), Problem> {
    if deadline.saturating_duration_since(Instant::now()).is_zero() {
        Err(timed_out())
    } else {
        Ok(())
    }
}

fn unavailable(error: &tokio_postgres::Error) -> Problem {
    Problem::postgres(steps::MIGRATE, error)
}

fn failed(migration: &Migration, error: &tokio_postgres::Error) -> Problem {
    match error.as_db_error() {
        Some(db) => Problem::Failed {
            // The refusal outlives the deployment's borrowed text.
            migration: migration.name.clone(),
            code: db.code().code().to_owned(),
            message: db.message().to_owned(),
        },
        None => unavailable(error),
    }
}

/// Cancellation belongs to the connection. The deadline belongs to the
/// entire deployment, including any earlier sessions.
struct Budget {
    deadline: Instant,
    cancel: CancelToken,
}

impl Budget {
    async fn wait<T>(
        &self,
        work: impl Future<Output = Result<T, tokio_postgres::Error>>,
        on_error: impl FnOnce(&tokio_postgres::Error) -> Problem,
    ) -> Result<T, Problem> {
        ensure_time(self.deadline)?;
        within(self.deadline, &self.cancel, work)
            .await
            .ok_or_else(timed_out)?
            .map_err(|error| on_error(&error))
    }

    async fn host<T>(
        &self,
        work: impl Future<Output = Result<T, tokio_postgres::Error>>,
    ) -> Result<T, Problem> {
        self.wait(work, unavailable).await
    }

    async fn migration<T>(
        &self,
        migration: &Migration,
        work: impl Future<Output = Result<T, tokio_postgres::Error>>,
    ) -> Result<T, Problem> {
        self.wait(work, |error| failed(migration, error)).await
    }
}

/// Migration code can use the transaction but never finish it. Every
/// host statement names the schema of its functions and takes parameters.
/// No operator, type or name on the Application's search path is trusted.
struct Session<'a> {
    transaction: &'a Transaction<'a>,
    budget: &'a Budget,
    deployment: &'a Deployment<'a>,
    key: &'a TransactionKey,
}

impl Session<'_> {
    async fn attach(&self, actor: LabelActor, migration: Option<&str>) -> Result<String, Problem> {
        let who = executor::identity(
            self.deployment.sender,
            self.deployment.application,
            actor,
            None,
            migration,
        )
        .map_err(|_| Problem::Unavailable {
            step: steps::MIGRATE,
            cause: crate::platform_db::Cause::Unwritten,
        })?;
        let ctx = self.deployment.key.attach(&self.key.0, &who);
        self.budget
            .host(
                self.transaction
                    .execute("SELECT pg_catalog.set_config('vm.ctx', $1, true)", &[&ctx]),
            )
            .await?;
        Ok(who)
    }

    async fn platform(&self, migration: Option<&str>) -> Result<(), Problem> {
        self.attach(LabelActor::Platform, migration).await?;
        Ok(())
    }

    /// Readings may run Application code (a policy or cast). Keep the
    /// migration's own identity attached until all checks have finished.
    async fn migrate(
        &self,
        entry: &Checked<'_>,
        rewrites: &mut Rewrites<'_>,
    ) -> Result<executor::RewriteToken, Problem> {
        let migration = entry.migration();
        let name = Some(migration.name.as_str());
        let who = self.attach(LabelActor::Migration, name).await?;
        let token = self.deployment.key.rewrite_token(&self.key.0, &who);
        let transaction = self.transaction;
        let budget = self.budget;
        budget
            .migration(
                migration,
                transaction.query_one(REWRITE_BEGIN, &[&token.as_parameter()]),
            )
            .await?;
        let before = budget
            .migration(migration, capture_state(transaction))
            .await?;
        let snapshot = budget
            .migration(
                migration,
                transaction.query_one("SELECT vm.structure_snapshot() AS structure_snapshot", &[]),
            )
            .await?;
        let StructureSnapshot(structure_before): StructureSnapshot<
            tokio_postgres::types::Json<crate::open::Open>,
        > = StructureSnapshot::from_row(&snapshot).map_err(|e| failed(migration, &e))?;
        drop(snapshot);
        let statements = Statements {
            session: self,
            migration,
            token: &token,
        };
        for (number, statement) in entry.statements().enumerate() {
            let at = StatementAt {
                migration: entry.position(),
                statement: number,
            };
            statements.run(statement?, at, rewrites).await?;
        }
        self.check_capture(migration, &before).await?;
        // No migration code can run under this identity. The next entry
        // sets its own before it makes even the first reading.
        self.platform(name).await?;
        budget
            .migration(
                migration,
                transaction.query_one("SELECT vm.record_structure($1)", &[&structure_before]),
            )
            .await?;
        Ok(token)
    }

    async fn check_capture(
        &self,
        migration: &Migration,
        before: &CaptureState,
    ) -> Result<(), Problem> {
        let transaction = self.transaction;
        self.budget
            .migration(migration, transaction.execute("CLOSE ALL", &[]))
            .await?;
        let after = self
            .budget
            .migration(migration, capture_state(transaction))
            .await?;
        if let Some(table) = changed(before, &after) {
            return Err(Problem::refused(
                migration,
                MigrationRule::CaptureChanged,
                format!(
                    "a Change history capture trigger of the table {table} was disabled, dropped, renamed or replaced during the migration (also when it is put back as it was, rows changed meanwhile have no history): change rows with the capture as it is, and leave the platform's triggers (named vm_capture_...) alone"
                ),
            ));
        }
        self.budget
            .migration(
                migration,
                transaction.query_one("SELECT vm.capture_new_tables()", &[]),
            )
            .await?;
        let problems = self
            .budget
            .migration(
                migration,
                transaction.query("SELECT * FROM vm.capture_problems()", &[]),
            )
            .await?;
        if let Some(row) = problems.first() {
            let CaptureProblem { rule, message } =
                CaptureProblem::from_row(row).map_err(|e| unavailable(&e))?;
            let Some(rule) = MigrationRule::of(&rule) else {
                return Err(Problem::internal(steps::MIGRATE.said(
                    "applying migrations: a check answered a rule the program does not know",
                )));
            };
            return Err(Problem::refused(migration, rule, message));
        }
        Ok(())
    }
}

/// Statements are authenticated with the token for one migration in one
/// transaction. A statement and the question of its effects travel together.
struct Statements<'a> {
    session: &'a Session<'a>,
    migration: &'a Migration,
    token: &'a executor::RewriteToken,
}

impl Statements<'_> {
    async fn run(
        &self,
        statement: Statement<'_>,
        at: StatementAt,
        rewrites: &mut Rewrites<'_>,
    ) -> Result<(), Problem> {
        let transaction = self.session.transaction;
        let budget = self.session.budget;
        let remembered = rewrites.learnt.get(&at);
        let reading = remembered.filter(|_| rewrites.found.is_empty());
        if let Some(tables) = reading {
            let names: Vec<&str> = tables
                .iter()
                .flat_map(|t| [t.schema.as_str(), t.name.as_str()])
                .collect();
            budget
                .wait(
                    transaction.query_one(REWRITE_BEFORE, &[&self.token.as_parameter(), &names]),
                    |e| rewrite_problem(self.migration, e),
                )
                .await?;
        }
        // One statement per extended protocol Parse. Pipeline the key
        // check, but report the statement's own failure first.
        let written = Verbatim::as_written(statement.sql());
        let (ran, after) = budget.host(async {
            Ok(tokio::join!(
                transaction.unprepared().query_typed(written.sql(), &[]),
                transaction.unprepared().query_typed_one(
                    "SELECT vm.transaction_key() AS transaction_key, vm.rewrites_seen() AS rewrites_seen",
                    &[]
                ),
            ))
        }).await?;
        ran.map_err(|e| failed(self.migration, &e))?;
        let after = after
            .ok()
            .as_ref()
            .map(After::from_row)
            .transpose()
            .map_err(|e| unavailable(&e))?;
        let Some(after) =
            after.filter(|row| row.key.as_deref() == Some(self.session.key.0.as_str()))
        else {
            return Err(Problem::refused(
                self.migration,
                MigrationRule::TransactionControl,
                "a statement of the migration ended the platform's transaction: the platform applies all of a Version's migrations in one transaction that it begins and commits itself; remove whatever ends, commits or chains it".to_owned(),
            ));
        };
        if after.seen {
            self.rewritten(&statement, at, rewrites).await?;
        }
        if reading.is_some() {
            budget
                .migration(
                    self.migration,
                    transaction.query_one(REWRITE_DONE, &[&self.token.as_parameter()]),
                )
                .await?;
        }
        Ok(())
    }

    async fn rewritten(
        &self,
        statement: &Statement<'_>,
        at: StatementAt,
        rewrites: &mut Rewrites<'_>,
    ) -> Result<(), Problem> {
        let transaction = self.session.transaction;
        let migration = self.migration;
        let remembered = rewrites.learnt.get(&at);
        // A block can create a partition and write through the parent.
        // Its triggers already saw those rows. Only a standalone ATTACH
        // identifies incoming rows independently of a rewrite.
        let standalone = matches!(
            statement.kind,
            migration_text::StatementKind::AttachPartition
        );
        let rewritten = self
            .session
            .budget
            .migration(
                migration,
                transaction.query(REWRITE_AFTER, &[&self.token.as_parameter()]),
            )
            .await?;
        let mut rows = Vec::with_capacity(rewritten.len());
        for row in &rewritten {
            rows.push(ScannedRow::from_row(row).map_err(|e| unavailable(&e))?);
        }
        for row in &rows {
            let Some(audit) = &row.audit else {
                continue;
            };
            // A touched partition is a statement that changed rows before
            // capture was installed: even a standalone ATTACH is refused
            // then. Only an untouched populated partition is exempt for a
            // standalone ALTER TABLE ... ATTACH PARTITION that changes no
            // row.
            let touched = matches!(audit.effect, PartitionEffect::Touched);
            if touched {
                return Err(self.partition_capture(migration, statement, &row.table));
            }
            if standalone {
                continue;
            }
            let populated = matches!(audit.rows, PartitionRows::Maybe)
                && self.partition_has_rows(migration, row.relid).await?;
            if populated {
                return Err(self.partition_capture(migration, statement, &row.table));
            }
        }
        let mut read = Vec::with_capacity(rows.len());
        let mut new = BTreeSet::new();
        for row in rows {
            let Some(part) = row.rewrite else {
                continue;
            };
            match part {
                RewritePart::Read => read.push(row.relid),
                RewritePart::Attached => {
                    if standalone {
                        read.push(row.relid);
                    }
                }
                RewritePart::New => {
                    if !remembered.is_some_and(|known| known.contains(&row.table)) {
                        new.insert(row.table);
                    }
                }
            }
        }
        if !new.is_empty() {
            if rewrites.round == Round::Last {
                let line = statement.description(migration);
                let mut tables: Vec<String> = remembered
                    .into_iter()
                    .flatten()
                    .chain(&new)
                    .map(|t| format!("{}.{}", t.schema, t.name))
                    .collect();
                tables.sort();
                tables.dedup();
                return Err(Problem::refused(
                    migration,
                    MigrationRule::RewriteUnsteady,
                    format!(
                        "{line} of the migration {} wrote anew, in each of the platform's {RUNS} runs of it, a table with history it had not written anew in an earlier run, so the platform never had that table's rows from before it to record each row it changed; tables it was seen to write anew: {}. Make it write the same tables each time it runs",
                        migration.name,
                        tables.join(", ")
                    ),
                ));
            }
            rewrites.found.entry(at).or_default().extend(new);
        } else if !read.is_empty() && rewrites.found.is_empty() {
            self.session
                .budget
                .wait(
                    transaction
                        .query_one(REWRITE_RECORD_AFTER, &[&self.token.as_parameter(), &read]),
                    |e| rewrite_problem(migration, e),
                )
                .await?;
        }
        Ok(())
    }

    fn partition_capture(
        &self,
        migration: &Migration,
        statement: &Statement<'_>,
        partition: &TableName,
    ) -> Problem {
        let line = statement.description(migration);
        let partition = format!("{}.{}", partition.schema, partition.name);
        Problem::refused(
            migration,
            MigrationRule::PartitionCapture,
            format!(
                "{line} of the migration {} created or attached the partition {partition} and, in that same statement, changed its rows or brought populated rows into it before the platform had installed its capture: split the work into separate statements, making or attaching the partition in a statement that changes no row (for a populated table, a standalone ALTER TABLE ... ATTACH PARTITION), then write rows in later statements once capture is installed",
                migration.name
            ),
        )
    }

    async fn partition_has_rows(&self, migration: &Migration, relid: u32) -> Result<bool, Problem> {
        let row = self
            .session
            .budget
            .migration(
                migration,
                self.session
                    .transaction
                    .query_one(PARTITION_HAS_ROWS, &[&relid]),
            )
            .await?;
        row.try_get("has_rows").map_err(|e| unavailable(&e))
    }
}

/// Once a run learns anything, the remaining statements only learn.
/// Nothing from this run can be committed.
struct Rewrites<'a> {
    learnt: &'a Learnt,
    round: Round,
    found: Learnt,
}

/// The most runs of a Version's migrations (blackbox/CONTRACT.md, "A
/// statement may run more than once").
const RUNS: usize = 5;

/// Which run of [`RUNS`] one is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Round {
    /// One that learns what it can and is undone.
    Learning,
    /// The one before giving up: a statement seen to write anew a table it
    /// was not known to is refused.
    Last,
}

/// What runs of a Version's migrations learnt: for each statement (the
/// migration's place in the list, the statement's in the migration, its
/// `SET CONSTRAINTS ALL IMMEDIATE` after the last), the tables with history
/// it was seen to write anew, by schema and name as the migration began.
type Learnt = BTreeMap<StatementAt, BTreeSet<TableName>>;

/// Where a statement is: the migration's place in the list, and the
/// statement's in the migration.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct StatementAt {
    migration: usize,
    statement: usize,
}

/// How a run of [`Deployment::apply`] ended, when no rule was broken.
enum Ran {
    /// Another transaction already recorded this complete list.
    Current,
    Committed,
    /// Undone, having seen statements write anew tables it had not the
    /// rows of from before them.
    Learnt(Learnt),
}

// The host's statements that keep in `vm` what a rewrite's readings read,
// and record it, each with the migration's [`executor::RewriteToken`] as
// `$1`. `vm.rewrite_who` accepts the token only while one of these very
// texts is the statement running: change them together.
const REWRITE_BEGIN: &str = "SELECT vm.rewrite_begin($1)";
const REWRITE_BEFORE: &str = "SELECT vm.rewrite_before($1, $2::pg_catalog.text[])";
const REWRITE_AFTER: &str = "SELECT r.relid, r.s, r.n, coalesce(r.read, true) AS read, r.rewrite_row, r.new_partition, r.touched, r.attached, r.maybe_rows FROM vm.rewrite_after($1) r WHERE r.rewrite_row OR r.new_partition";
const REWRITE_RECORD_AFTER: &str = "SELECT vm.rewrite_record_after($1, $2::pg_catalog.oid[])";
const REWRITE_DONE: &str = "SELECT vm.rewrite_done($1, false)";
const REWRITE_END: &str = "SELECT vm.rewrite_done($1, true)";
const PARTITION_HAS_ROWS: &str = "SELECT vm.partition_has_rows($1) AS has_rows";

words! {
    /// The SQLSTATEs of the platform's own (`own_db_schema.sql`) that a
    /// rewrite's reading can raise and a migration is refused for.
    VmState {
        /// A cast to json of the Application's.
        JsonCast => "VM003",
        /// Row security that applies to a rewrite's reading.
        RowSecurity => "VM006",
        /// A rewrite of a table whose rows cannot be paired.
        NoKey => "VM005",
    }
}

/// A reading's or a recording's failure as the Version's answer: what
/// makes the reading untrue (a cast to json the Application made, row
/// security that applies to the migration role) and a table whose rows
/// cannot be paired are refusals by their rule; anything else is the
/// migration's failure.
///
/// The SQLSTATEs of the platform's own (`own_db_schema.sql`), each with
/// one meaning: `VM001` no verifiable identity, or a call of the
/// platform's that is not the host's; `VM002` `TRUNCATE` of a table with
/// history; `VM003` a cast to json of the Application's; `VM004` a commit
/// refused while a strong lock is held (at run time, never here); `VM005`
/// a rewrite of a table whose rows cannot be paired; `VM006` row security
/// that applies to a rewrite's reading; `VM007` a partitioned update that
/// moved a row between partitions.
fn rewrite_problem(migration: &Migration, error: &tokio_postgres::Error) -> Problem {
    let refusal = error.as_db_error().and_then(|db| match VmState::of(db.code().code())? {
        VmState::JsonCast => Some((
            MigrationRule::JsonCast,
            "a cast to json or jsonb from a type of the Application's, whose function is not Postgres's own, exists when the platform reads the rows of a table the migration writes anew, to record each row it changed: reading them would run it. Drop the cast before the statement that writes the table anew".to_owned(),
        )),
        VmState::RowSecurity => Some((MigrationRule::RewriteRowSecurity, db.message().to_owned())),
        VmState::NoKey => Some((MigrationRule::RewriteWithoutKey, db.message().to_owned())),
    });
    match refusal {
        Some((rule, message)) => Problem::refused(migration, rule, message),
        None => failed(migration, error),
    }
}

/// A row of one column `transaction_key`.
struct TransactionKey(String);

impl FromRow for TransactionKey {
    type Error = tokio_postgres::Error;

    fn from_row(row: &Row) -> Result<Self, tokio_postgres::Error> {
        row.try_get("transaction_key").map(Self)
    }
}

/// A row of one column `structure_snapshot`.
struct StructureSnapshot<T>(T);

impl<T: tokio_postgres::types::FromSqlOwned> FromRow for StructureSnapshot<T> {
    type Error = tokio_postgres::Error;

    fn from_row(row: &Row) -> Result<Self, tokio_postgres::Error> {
        row.try_get("structure_snapshot").map(Self)
    }
}

/// A row of `vm.applied_migrations()`.
struct AppliedRow {
    place: i32,
    recorded: Recorded,
    sql_sha256: String,
}

impl FromRow for AppliedRow {
    type Error = tokio_postgres::Error;

    fn from_row(row: &Row) -> Result<Self, tokio_postgres::Error> {
        Ok(Self {
            place: row.try_get("place")?,
            recorded: Recorded::from_row(row)?,
            sql_sha256: row.try_get("sql_sha256")?,
        })
    }
}

/// A row of `vm.capture_state()`: [`CaptureRow`].
impl FromRow for CaptureRow {
    type Error = tokio_postgres::Error;

    fn from_row(row: &Row) -> Result<Self, tokio_postgres::Error> {
        Ok(Self {
            table_oid: row.try_get("table_oid")?,
            table_name: row.try_get("table_name")?,
            triggers: row.try_get("triggers")?,
        })
    }
}

/// What one row of `vm.rewrite_after($1)` asks of the host for a rewrite.
enum RewritePart {
    /// Read after the statement: a before image exists.
    Read,
    /// A new leaf a standalone `ATTACH PARTITION` brought in; its rows are
    /// read after the statement alone.
    Attached,
    /// A table whose before reading an earlier run learnt; this run learns
    /// it.
    New,
}

/// Whether the statement changed rows of a new partition, observed by the
/// partition's row-touch trigger.
enum PartitionEffect {
    Touched,
    Untouched,
}

/// Whether a new partition has a nonempty heap that may hold rows.
enum PartitionRows {
    Maybe,
    None,
}

/// The effect of the statement on one newly created or attached partition.
struct PartitionAudit {
    effect: PartitionEffect,
    rows: PartitionRows,
}

/// A row of `vm.rewrite_after($1)`: a rewrite root or attached leaf, and
/// a newly created or attached partition whose effect the host audits.
struct ScannedRow {
    relid: u32,
    table: TableName,
    rewrite: Option<RewritePart>,
    audit: Option<PartitionAudit>,
}

impl FromRow for ScannedRow {
    type Error = tokio_postgres::Error;

    fn from_row(row: &Row) -> Result<Self, tokio_postgres::Error> {
        let rewrite_row: bool = row.try_get("rewrite_row")?;
        let was_read: bool = row.try_get("read")?;
        let attached: bool = row.try_get("attached")?;
        let rewrite = if rewrite_row {
            Some(if attached {
                RewritePart::Attached
            } else if was_read {
                RewritePart::Read
            } else {
                RewritePart::New
            })
        } else {
            None
        };
        let new_partition: bool = row.try_get("new_partition")?;
        let audit = if new_partition {
            let touched: bool = row.try_get("touched")?;
            let maybe_rows: bool = row.try_get("maybe_rows")?;
            Some(PartitionAudit {
                effect: if touched {
                    PartitionEffect::Touched
                } else {
                    PartitionEffect::Untouched
                },
                rows: if maybe_rows {
                    PartitionRows::Maybe
                } else {
                    PartitionRows::None
                },
            })
        } else {
            None
        };
        Ok(Self {
            relid: row.try_get("relid")?,
            table: TableName {
                schema: row.try_get("s")?,
                name: row.try_get("n")?,
            },
            rewrite,
            audit,
        })
    }
}

/// A row of `vm.capture_problems()`: the `rule` and the `message`.
struct CaptureProblem {
    /// The rule's word; [`MigrationRule::of`] says whether it is one we know.
    rule: String,
    message: String,
}

impl FromRow for CaptureProblem {
    type Error = tokio_postgres::Error;

    fn from_row(row: &Row) -> Result<Self, tokio_postgres::Error> {
        Ok(Self {
            rule: row.try_get("rule")?,
            message: row.try_get("message")?,
        })
    }
}

/// What the question after a migration's statement answers: the
/// transaction's key (`transaction_key`; `None` if it cannot be read) and
/// whether a table was rewritten (`rewrites_seen`).
struct After {
    key: Option<String>,
    seen: bool,
}

impl FromRow for After {
    type Error = tokio_postgres::Error;

    fn from_row(row: &Row) -> Result<Self, tokio_postgres::Error> {
        Ok(Self {
            key: row.try_get("transaction_key").ok(),
            seen: row.try_get("rewrites_seen")?,
        })
    }
}

/// The record of migrations as `vm.applied_migrations()` reads it: place,
/// name, sha256 recorded, sha256 of the text kept; in order of place.
async fn read_record(
    transaction: &Transaction<'_>,
) -> Result<Vec<AppliedRow>, tokio_postgres::Error> {
    let rows = transaction
        .query("SELECT * FROM vm.applied_migrations()", &[])
        .await?;
    let mut record = all::<AppliedRow>(&rows)?;
    record.sort_by_key(|r| r.place);
    Ok(record)
}

/// The capture triggers' catalog rows of every table, as
/// `vm.capture_state()` reads them on the migration role's session.
async fn capture_state(
    transaction: &Transaction<'_>,
) -> Result<CaptureState, tokio_postgres::Error> {
    let rows = transaction
        .query("SELECT * FROM vm.capture_state()", &[])
        .await?;
    let mut state: CaptureState = all::<CaptureRow>(&rows)?;
    state.sort_by_key(|r| r.table_oid);
    Ok(state)
}

/// The first table, by name, whose capture triggers are not the very rows
/// they were `before`, among those that still exist `after` (a table
/// dropped takes its triggers with it; that is a change of structure).
/// A partition-touch trigger is added to a table attached as a partition
/// and removed when it is detached; the other triggers must be unchanged,
/// and every touch trigger that was there before must still be there as
/// it was (a changed, dropped or replaced one is caught; the missing
/// touch trigger of a partition is `capture_problems`').
pub(super) fn changed<'a>(before: &'a CaptureState, after: &CaptureState) -> Option<&'a str> {
    let now: HashMap<u32, &str> = after
        .iter()
        .map(|r| (r.table_oid, r.triggers.as_str()))
        .collect();
    before
        .iter()
        .find(|r| {
            let Some(after) = now.get(&r.table_oid) else {
                return false;
            };
            let before = capture_parts(&r.triggers);
            let after = capture_parts(after);
            before.fixed != after.fixed
                || (!after.touch.is_empty()
                    && before
                        .touch
                        .iter()
                        .any(|touch| !after.touch.contains(touch)))
        })
        .map(|r| r.table_name.as_str())
}

/// The fixed capture triggers and the partition-touch triggers of one
/// `vm.capture_state()` row's `triggers` text.
struct CaptureParts<'a> {
    fixed: Vec<&'a str>,
    touch: Vec<&'a str>,
}

fn capture_parts(triggers: &str) -> CaptureParts<'_> {
    let mut parts = CaptureParts {
        fixed: Vec::new(),
        touch: Vec::new(),
    };
    for entry in triggers.split(';').filter(|entry| !entry.is_empty()) {
        let name = entry.split('|').next().unwrap_or_default();
        if name.starts_with("vm_capture_touch_") {
            parts.touch.push(entry);
        } else {
            parts.fixed.push(entry);
        }
    }
    parts
}

/// Only an on-time reply counts. Drain cancellation for bounded cleanup:
/// its SQLSTATE cannot replace the deadline or establish a COMMIT outcome.
async fn within<T>(
    deadline: Instant,
    cancel: &CancelToken,
    work: impl Future<Output = Result<T, tokio_postgres::Error>>,
) -> Option<Result<T, tokio_postgres::Error>> {
    let mut work = std::pin::pin!(work);
    if let Ok(done) = tokio::time::timeout_at(deadline, &mut work).await {
        return Some(done);
    }
    tokio::time::timeout(CANCEL_GRACE, cancel.cancel_query(NoTls))
        .await
        .ok();
    drop(tokio::time::timeout(CANCEL_GRACE, work).await);
    None
}

log::record_type! {
    /// The migration role of an own database was not closed.
    MigrationRoleNotClosed<'a> = "own-database-migration-role-not-closed", Error {
        application: &'a str,
        problem: &'a str,
    }
}

log::record_type! {
    /// The structure of an own database after a Version was not kept.
    StructureNotKept<'a> = "own-database-structure-not-kept", Error {
        application: &'a str,
        problem: &'a str,
    }
}
