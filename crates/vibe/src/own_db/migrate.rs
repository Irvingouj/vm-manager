use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::future::Future;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use tokio::time::Instant;
use tokio_postgres::{CancelToken, NoTls, Row, Transaction};

use crate::executor::{self, IdentityKey};
use crate::log;
use crate::migration_text;
use crate::platform_db::{FromRow, SearchPath, all};

use super::known::{Known, Names, Secret};
use super::problem::{Migration, Problem, Recorded, continues, steps};
use super::structure::{Occasion, record_digest, structure_rows};
use super::{
    CANCEL_GRACE, CLOSE_TIMEOUT, CaptureState, MIGRATION_TIMEOUT, MIGRATIONS_LOCK, OwnDatabases,
    read_key,
};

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
    ///    ([`Self::apply`]);
    /// 4. whatever became of them, the migration role closed again.
    pub(super) async fn migrate(
        &self,
        known: &Known,
        application: &str,
        sender: &str,
        list: &[Migration],
    ) -> Result<(), Problem> {
        let deadline = Instant::now() + MIGRATION_TIMEOUT;
        let timed_out = || Problem::timed_out(steps::MIGRATE, MIGRATION_TIMEOUT);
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
        tokio::time::timeout_at(
            deadline,
            self.compare_logged(application, known, Occasion::Version),
        )
        .await
        .ok();
        let names = self.names(known.number)?;
        let (key, applied) = tokio::time::timeout_at(deadline, async {
            let connection = self.connect_platform(&names, known).await?;
            let key = match known.key.get() {
                Some(key) => Arc::clone(key),
                None => Arc::new(read_key(connection.client()).await?),
            };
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
            Ok::<_, Problem>((key, applied))
        })
        .await
        .map_err(|_| timed_out())??;
        if !continues(&applied, list) {
            return Err(Problem::Diverged);
        }
        let pending = list.get(applied.len()..).unwrap_or_default();
        if pending.is_empty() {
            known.key.get_or_init(|| key);
            return Ok(());
        }
        let plans = tokio::time::timeout_at(deadline, plan(pending))
            .await
            .map_err(|_| timed_out())??;
        let outcome = match tokio::time::timeout_at(deadline, self.open_owner(&names))
            .await
            .map_err(|_| timed_out())
        {
            Ok(Ok(password)) => {
                let work = Work {
                    names: &names,
                    known,
                    password: &password,
                    key: &key,
                    application,
                    sender,
                    list,
                    checked_from: applied.len(),
                    plans: &plans,
                    deadline,
                };
                self.apply(&work).await
            }
            Ok(Err(problem)) | Err(problem) => Err(problem),
        };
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
                application,
                problem: problem.step(),
            });
        }
        if outcome.is_ok() {
            known.key.get_or_init(|| key);
        }
        outcome
    }

    /// The migrations' transaction, on the migration role's own session,
    /// run up to [`RUNS`] times ([`Self::run`]): a run that saw a statement
    /// write anew a table with history whose rows it had not read before
    /// the statement is undone, and the next reads them. Each run:
    ///
    /// - the advisory lock, then the record of migrations read again (as
    ///   `vm.applied_migrations()`); the list must still continue it;
    /// - per pending migration: its identity attached (`actor`
    ///   `migration`); the capture triggers' catalog rows read
    ///   (`vm.capture_state()`) and kept here; the tables with history
    ///   noted (`vm.rewrite_begin`); each statement sent alone over the
    ///   extended protocol, the transaction's key (`vm.transaction_key()`)
    ///   asked after each and required unchanged, a table it wrote anew
    ///   recorded row by row as [`Self::run`] says;
    ///   `SET CONSTRAINTS ALL IMMEDIATE` and `CLOSE ALL`, so that nothing of
    ///   the migration's is left to run at the commit; the capture
    ///   triggers' rows read again and compared (`capture-changed`); the
    ///   capture put on the tables it made (`vm.capture_new_tables()`); the
    ///   rest of the checks (`vm.capture_problems()`);
    /// - the platform's own identity attached (`actor` `platform`), the
    ///   pending migrations recorded (`vm.record_migration`), the record
    ///   read back and compared with what was written; the commit.
    ///
    /// Every statement the host sends here calls a function by its schema,
    /// or is `SET CONSTRAINTS` or `CLOSE`, with values as parameters: no
    /// name, operator or type a migration could put first on the search
    /// path is looked up.
    async fn apply(&self, work: &Work<'_>) -> Result<(), Problem> {
        let mut learnt = Learnt::new();
        for run in 1..=RUNS {
            match self
                .run(
                    work,
                    &learnt,
                    if run == RUNS {
                        Round::Last
                    } else {
                        Round::Learning
                    },
                )
                .await?
            {
                Ran::Committed => return Ok(()),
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

    /// One run of [`Self::apply`], on a session of its own: committed, or
    /// undone with what it learnt of the statements that write tables anew
    /// (blackbox/CONTRACT.md, "A statement may run more than once").
    /// `learnt` is what earlier runs did; in the [`Round::Last`] run, a statement
    /// seen to write anew a table it was not known to is refused
    /// (`rewrite-unsteady`).
    ///
    /// Before a statement an earlier run saw write tables anew (`learnt`:
    /// nothing is guessed from its text), their rows are read
    /// (`vm.rewrite_before`); after every statement, whether a table with
    /// history was written anew, or a partition made under one, is asked
    /// with the transaction's key (`vm.rewrites_seen()`); if one was, which
    /// (`vm.rewrite_after`, each as the highest table above it in its
    /// partition tree that had history when the migration began), and
    /// those read before are read again and their changed rows recorded
    /// (`vm.rewrite_record_after`). One not read before is learnt: the
    /// rest of the run only learns (nothing is read), and is undone.
    ///
    /// The readings run as the migration role with the migration's own
    /// identity attached, as its statements do, never the platform's: a
    /// reading can run code of the Application's (a policy, a cast), which
    /// would run with the reader's rights. What they read is kept in `vm`
    /// by functions that need the migration's [`executor::RewriteToken`],
    /// which only these statements carry, as a parameter.
    async fn run(&self, work: &Work<'_>, learnt: &Learnt, round: Round) -> Result<Ran, Problem> {
        let deadline = work.deadline;
        let timed_out = || Problem::timed_out(steps::MIGRATE, MIGRATION_TIMEOUT);
        let unwritten = || Problem::Unavailable {
            step: steps::MIGRATE,
            cause: crate::platform_db::Cause::Unwritten,
        };
        let unavailable = |e: &tokio_postgres::Error| Problem::postgres(steps::MIGRATE, e);
        let mut connection = tokio::time::timeout_at(
            deadline,
            self.connect(
                work.names,
                &work.names.owner,
                work.password,
                SearchPath::Usual,
            ),
        )
        .await
        .map_err(|_| timed_out())?
        .map_err(|e| Problem::unavailable(steps::MIGRATION_CONNECT, &e))?;
        let cancel = connection.client().cancel_token();
        let client = connection.client_mut();
        let transaction = within(deadline, &cancel, client.transaction())
            .await
            .ok_or_else(timed_out)?
            .map_err(|e| unavailable(&e))?;
        within(
            deadline,
            &cancel,
            transaction.execute(
                "SELECT pg_catalog.pg_advisory_xact_lock($1)",
                &[&MIGRATIONS_LOCK],
            ),
        )
        .await
        .ok_or_else(timed_out)?
        .map_err(|e| unavailable(&e))?;
        let applied = within(deadline, &cancel, read_record(&transaction))
            .await
            .ok_or_else(timed_out)?
            .map_err(|e| unavailable(&e))?;
        let recorded: Vec<Recorded> = applied
            .iter()
            .map(|(_, name, sha256, _)| Recorded {
                name: name.clone(),
                sha256: sha256.clone(),
            })
            .collect();
        if !continues(&recorded, work.list) {
            return Err(Problem::Diverged);
        }
        // Only what was checked is sent: the record cannot have shrunk
        // since it was read (the turn is held), but if it had, what is now
        // pending was not all checked.
        let skip = applied
            .len()
            .checked_sub(work.checked_from)
            .ok_or(Problem::internal(steps::MIGRATE.said(
                "applying migrations: the record of migrations changed meanwhile",
            )))?;
        let pending = work.list.get(applied.len()..).unwrap_or_default();
        let plans = work.plans.get(skip..).unwrap_or_default();
        if pending.is_empty() {
            return Ok(Ran::Committed);
        }
        let transaction_key: String = within(
            deadline,
            &cancel,
            transaction.query_one("SELECT vm.transaction_key() AS transaction_key", &[]),
        )
        .await
        .ok_or_else(timed_out)?
        .and_then(|row| TransactionKey::from_row(&row))
        .map(|key| key.0)
        .map_err(|e| unavailable(&e))?;
        let failed = |migration: &Migration, error: tokio_postgres::Error| match error.as_db_error()
        {
            Some(db) => Problem::Failed {
                migration: migration.name.clone(),
                code: db.code().code().to_owned(),
                message: db.message().to_owned(),
            },
            None => unavailable(&error),
        };
        // What this run found that earlier ones had not; once anything is,
        // the rest of the run only learns.
        let mut found = Learnt::new();
        // The last migration's token, to leave nothing of the rewrites in
        // `vm` once all have run.
        let mut last_token = None;
        for (index, (migration, statements)) in pending.iter().zip(plans).enumerate() {
            let place = applied.len().saturating_add(index);
            // The migration's own identity, valid in this transaction only.
            let who = executor::identity(
                work.sender,
                work.application,
                "migration",
                None,
                Some(&migration.name),
            )
            .map_err(|_| unwritten())?;
            let ctx = work.key.attach(&transaction_key, &who);
            within(
                deadline,
                &cancel,
                transaction.execute("SELECT pg_catalog.set_config('vm.ctx', $1, true)", &[&ctx]),
            )
            .await
            .ok_or_else(timed_out)?
            .map_err(|e| unavailable(&e))?;
            // The tables with history as the migration begins, which its
            // statements' rewrites are seen against.
            let token = work.key.rewrite_token(&transaction_key, &who);
            // Brought up to date, not made anew: the first migration of
            // the run notes every table, each next one only what changed.
            within(
                deadline,
                &cancel,
                transaction.query_one(REWRITE_BEGIN, &[&token.as_parameter()]),
            )
            .await
            .ok_or_else(timed_out)?
            .map_err(|e| failed(migration, e))?;
            let before = within(deadline, &cancel, capture_state(&transaction))
                .await
                .ok_or_else(timed_out)?
                .map_err(|e| failed(migration, e))?;
            // What the tables are as the migration begins: what its changes
            // of structure are found against at its end.
            let structure_before: tokio_postgres::types::Json<crate::open::Open> = within(
                deadline,
                &cancel,
                transaction.query_one("SELECT vm.structure_snapshot() AS structure_snapshot", &[]),
            )
            .await
            .ok_or_else(timed_out)?
            .and_then(|row| StructureSnapshot::from_row(&row))
            .map(|snapshot| snapshot.0)
            .map_err(|e| failed(migration, e))?;
            // Each statement, then `SET CONSTRAINTS ALL IMMEDIATE`: the
            // deferred triggers the migration left run there, and may
            // write tables anew as a statement may. Nothing of the
            // migration's may be left to run at the commit, after the
            // checks.
            let steps = statements.iter().map(Some).chain([None]);
            for (number, planned) in steps.enumerate() {
                let (statement, line) = match planned {
                    Some(range) => {
                        let Some(statement) = migration.sql.get(range.clone()) else {
                            return Err(Problem::internal(steps::MIGRATE.said(
                                "applying migrations: a statement's place in its migration was lost",
                            )));
                        };
                        (
                            statement,
                            format!(
                                "the statement on line {}",
                                migration_text::line_of(&migration.sql, range.start)
                            ),
                        )
                    }
                    None => (
                        "SET CONSTRAINTS ALL IMMEDIATE",
                        "a deferred trigger it left to run at its end".to_owned(),
                    ),
                };
                let remembered = learnt.get(&(place, number));
                let reading = found.is_empty() && remembered.is_some();
                if reading {
                    let names: Vec<&str> = remembered
                        .into_iter()
                        .flatten()
                        .flat_map(|(schema, table)| [schema.as_str(), table.as_str()])
                        .collect();
                    within(
                        deadline,
                        &cancel,
                        transaction.query_one(REWRITE_BEFORE, &[&token.as_parameter(), &names]),
                    )
                    .await
                    .ok_or_else(timed_out)?
                    .map_err(|e| rewrite_problem(migration, e, &failed))?;
                }
                // The statement and the question of the transaction's key
                // after it (and whether it wrote a table with history anew)
                // travel together: each its own extended-protocol exchange
                // (one statement per Parse, which Postgres refuses to hold
                // two), sent at once, answered in order. If the statement
                // fails, the question fails after it.
                let (ran, after) = within(deadline, &cancel, async {
                    let (ran, after) = tokio::join!(
                        transaction.query_typed(statement, &[]),
                        transaction.query_typed_one(
                            "SELECT vm.transaction_key() AS transaction_key, vm.rewrites_seen() AS rewrites_seen",
                            &[]
                        ),
                    );
                    Ok((ran, after))
                })
                .await
                .ok_or_else(timed_out)?
                .map_err(|e| unavailable(&e))?;
                ran.map_err(|e| failed(migration, e))?;
                let (key_now, seen): (Option<String>, bool) = match after {
                    Ok(row) => {
                        let After { key, seen } =
                            After::from_row(&row).map_err(|e| unavailable(&e))?;
                        (key, seen)
                    }
                    Err(_) => (None, false),
                };
                if key_now.as_deref() != Some(transaction_key.as_str()) {
                    return Err(Problem::refused(
                        migration,
                        "transaction-control",
                        "a statement of the migration ended the platform's transaction: the platform applies all of a Version's migrations in one transaction that it begins and commits itself; remove whatever ends, commits or chains it".to_owned(),
                    ));
                }
                if seen {
                    let rewritten = within(
                        deadline,
                        &cancel,
                        transaction.query(REWRITE_AFTER, &[&token.as_parameter()]),
                    )
                    .await
                    .ok_or_else(timed_out)?
                    .map_err(|e| failed(migration, e))?;
                    let mut read = Vec::with_capacity(rewritten.len());
                    let mut new = BTreeSet::new();
                    for row in &rewritten {
                        let Rewritten {
                            relid,
                            schema,
                            table,
                            was_read,
                        } = Rewritten::from_row(row).map_err(|e| unavailable(&e))?;
                        let name = (schema, table);
                        if was_read {
                            read.push(relid);
                        } else if !remembered.is_some_and(|known| known.contains(&name)) {
                            new.insert(name);
                        }
                    }
                    if !new.is_empty() {
                        if round == Round::Last {
                            let mut tables: Vec<String> = remembered
                                .into_iter()
                                .flatten()
                                .chain(&new)
                                .map(|(schema, table)| format!("{schema}.{table}"))
                                .collect();
                            tables.sort();
                            tables.dedup();
                            return Err(Problem::refused(
                                migration,
                                "rewrite-unsteady",
                                format!(
                                    "{line} of the migration {} wrote anew, in each of the platform's {RUNS} runs of it, a table with history it had not written anew in an earlier run, so the platform never had that table's rows from before it to record each row it changed; tables it was seen to write anew: {}. Make it write the same tables each time it runs",
                                    migration.name,
                                    tables.join(", ")
                                ),
                            ));
                        }
                        found.entry((place, number)).or_default().extend(new);
                    } else if !read.is_empty() && found.is_empty() {
                        within(
                            deadline,
                            &cancel,
                            transaction
                                .query_one(REWRITE_RECORD_AFTER, &[&token.as_parameter(), &read]),
                        )
                        .await
                        .ok_or_else(timed_out)?
                        .map_err(|e| rewrite_problem(migration, e, &failed))?;
                    }
                }
                if reading {
                    within(
                        deadline,
                        &cancel,
                        transaction.query_one(REWRITE_DONE, &[&token.as_parameter()]),
                    )
                    .await
                    .ok_or_else(timed_out)?
                    .map_err(|e| failed(migration, e))?;
                }
            }
            within(deadline, &cancel, transaction.execute("CLOSE ALL", &[]))
                .await
                .ok_or_else(timed_out)?
                .map_err(|e| failed(migration, e))?;
            let after = within(deadline, &cancel, capture_state(&transaction))
                .await
                .ok_or_else(timed_out)?
                .map_err(|e| failed(migration, e))?;
            if let Some(table) = changed(&before, &after) {
                return Err(Problem::refused(
                    migration,
                    "capture-changed",
                    format!(
                        "a Change history capture trigger of the table {table} was disabled, dropped, renamed or replaced during the migration (also when it is put back as it was, rows changed meanwhile have no history): change rows with the capture as it is, and leave the platform's triggers (named vm_capture_...) alone"
                    ),
                ));
            }
            // The tables it made are captured from its end on.
            within(
                deadline,
                &cancel,
                transaction.query_one("SELECT vm.capture_new_tables()", &[]),
            )
            .await
            .ok_or_else(timed_out)?
            .map_err(|e| failed(migration, e))?;
            let problems = within(
                deadline,
                &cancel,
                transaction.query("SELECT * FROM vm.capture_problems()", &[]),
            )
            .await
            .ok_or_else(timed_out)?
            .map_err(|e| failed(migration, e))?;
            if let Some(row) = problems.first() {
                let CaptureProblem { rule, message } =
                    CaptureProblem::from_row(row).map_err(|e| unavailable(&e))?;
                let Some(rule) = rule.word() else {
                    return Err(Problem::internal(steps::MIGRATE.said(
                        "applying migrations: a check answered a rule the program does not know",
                    )));
                };
                return Err(Problem::refused(migration, rule, message));
            }
            // Its changes of structure that change data, recorded under the
            // platform's own identity, which no migration can attach, naming
            // the migration and its sender (blackbox/CONTRACT.md, "Changes of
            // structure that change data"). Nothing of the migration's runs
            // while it is attached: the next migration attaches its own
            // before its first statement.
            let recording = executor::identity(
                work.sender,
                work.application,
                "platform",
                None,
                Some(&migration.name),
            )
            .map_err(|_| unwritten())?;
            let ctx = work.key.attach(&transaction_key, &recording);
            within(
                deadline,
                &cancel,
                transaction.execute("SELECT pg_catalog.set_config('vm.ctx', $1, true)", &[&ctx]),
            )
            .await
            .ok_or_else(timed_out)?
            .map_err(|e| unavailable(&e))?;
            within(
                deadline,
                &cancel,
                transaction.query_one("SELECT vm.record_structure($1)", &[&structure_before]),
            )
            .await
            .ok_or_else(timed_out)?
            .map_err(|e| failed(migration, e))?;
            last_token = Some((migration, token));
        }
        // A run that learnt is undone; the next knows more.
        if !found.is_empty() {
            within(deadline, &cancel, transaction.rollback())
                .await
                .ok_or_else(timed_out)?
                .map_err(|e| unavailable(&e))?;
            return Ok(Ran::Learnt(found));
        }
        // Nothing of the rewrites is left in `vm` at the commit.
        if let Some((migration, token)) = &last_token {
            within(
                deadline,
                &cancel,
                transaction.query_one(REWRITE_END, &[&token.as_parameter()]),
            )
            .await
            .ok_or_else(timed_out)?
            .map_err(|e| failed(migration, e))?;
        }
        // The record, under the platform's own identity, which no migration
        // can attach; then read back.
        let platform = executor::identity(work.sender, work.application, "platform", None, None)
            .map_err(|_| unwritten())?;
        let ctx = work.key.attach(&transaction_key, &platform);
        within(
            deadline,
            &cancel,
            transaction.execute("SELECT pg_catalog.set_config('vm.ctx', $1, true)", &[&ctx]),
        )
        .await
        .ok_or_else(timed_out)?
        .map_err(|e| unavailable(&e))?;
        let last = pending.last();
        for (index, migration) in pending.iter().enumerate() {
            let position = i32::try_from(applied.len().saturating_add(index)).map_err(|_| {
                Problem::internal(
                    steps::MIGRATE.said("applying migrations: more than 2^31 of them"),
                )
            })?;
            within(
                deadline,
                &cancel,
                transaction.execute(
                    "SELECT vm.record_migration($1, $2, $3)",
                    &[&position, &migration.name, &migration.sql],
                ),
            )
            .await
            .ok_or_else(timed_out)?
            .map_err(|e| failed(migration, e))?;
        }
        let record = within(deadline, &cancel, read_record(&transaction))
            .await
            .ok_or_else(timed_out)?
            .map_err(|e| unavailable(&e))?;
        let expected = applied
            .iter()
            .map(|(_, name, sha256, _)| (name.as_str(), sha256.as_str()))
            .chain(pending.iter().map(|m| (m.name.as_str(), m.sha256.as_str())));
        let as_written = record.len() == applied.len().saturating_add(pending.len())
            && record.iter().zip(expected).enumerate().all(
                |(index, ((place, name, sha256, sql_sha256), (want_name, want_sha256)))| {
                    usize::try_from(*place).is_ok_and(|p| p == index)
                        && name == want_name
                        && sha256 == want_sha256
                        && sql_sha256 == want_sha256
                },
            );
        if !as_written {
            return Err(Problem::internal(steps::MIGRATE.said(
                "applying migrations: the record of migrations did not read back as written",
            )));
        }
        // What the structure and the capture are once this commits, kept
        // in the platform database before the commit with the record it
        // goes with: a comparison after a crash between the two knows by
        // the record whether the commit was made.
        let structure = within(deadline, &cancel, structure_rows(&transaction))
            .await
            .ok_or_else(timed_out)?
            .map_err(|e| unavailable(&e))?;
        let record = record_digest(
            record
                .iter()
                .map(|(_, name, sha256, _)| (name.as_str(), sha256.as_str())),
        );
        // No comparison runs from here until what is kept is settled.
        let _comparing = tokio::time::timeout_at(deadline, work.known.comparing.lock())
            .await
            .map_err(|_| timed_out())?;
        tokio::time::timeout_at(
            deadline,
            self.keep_pending(work.known.number, &structure, &record),
        )
        .await
        .map_err(|_| timed_out())??;
        // The host's last statement before the commit, after everything of
        // the migrations' can no longer run: no password a migration gave
        // the role is good from the commit on (blackbox/CONTRACT.md, "The
        // migration role's password").
        let committed = match within(
            deadline,
            &cancel,
            transaction.batch_execute("ALTER ROLE CURRENT_USER PASSWORD NULL"),
        )
        .await
        {
            Some(Ok(())) => within(deadline, &cancel, transaction.commit())
                .await
                .ok_or_else(timed_out)
                .and_then(|ended| {
                    ended.map_err(|e| match last {
                        // Should something still fail at the commit, the
                        // last migration is named, as the one that left it
                        // so.
                        Some(last) => failed(last, e),
                        None => unavailable(&e),
                    })
                }),
            Some(Err(e)) => Err(unavailable(&e)),
            None => Err(timed_out()),
        };
        // Committed: what was pending is what the own database is. Should
        // that fail, or the commit not be known to have failed, what is
        // pending stays: the next comparison settles it by the record (a
        // pending state whose record never comes to be is never used, and
        // is replaced by the next Version's).
        let committed = committed.map(|()| Ran::Committed);
        if committed.is_ok() {
            let settled = tokio::time::timeout(
                CLOSE_TIMEOUT,
                self.settle_pending(work.known.number, &record),
            )
            .await
            .unwrap_or_else(|_| Err(Problem::timed_out(steps::STRUCTURE_KEEP, CLOSE_TIMEOUT)));
            match settled {
                Ok(()) => work.known.mark_compared(),
                Err(problem) => log::report(&StructureNotKept {
                    application: work.application,
                    problem: problem.step(),
                }),
            }
        }
        committed
    }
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
type Learnt = BTreeMap<(usize, usize), BTreeSet<(String, String)>>;

/// How a run of [`OwnDatabases::apply`] ended, when no rule was broken.
enum Ran {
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
const REWRITE_AFTER: &str = "SELECT r.relid, r.s, r.n, r.read FROM vm.rewrite_after($1) r";
const REWRITE_RECORD_AFTER: &str = "SELECT vm.rewrite_record_after($1, $2::pg_catalog.oid[])";
const REWRITE_DONE: &str = "SELECT vm.rewrite_done($1, false)";
const REWRITE_END: &str = "SELECT vm.rewrite_done($1, true)";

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
/// that applies to a rewrite's reading.
fn rewrite_problem(
    migration: &Migration,
    error: tokio_postgres::Error,
    failed: &impl Fn(&Migration, tokio_postgres::Error) -> Problem,
) -> Problem {
    let refusal = error.as_db_error().and_then(|db| match db.code().code() {
        "VM003" => Some((
            "json-cast",
            "a cast to json or jsonb from a type of the Application's, whose function is not Postgres's own, exists when the platform reads the rows of a table the migration writes anew, to record each row it changed: reading them would run it. Drop the cast before the statement that writes the table anew".to_owned(),
        )),
        "VM006" => Some(("rewrite-row-security", db.message().to_owned())),
        "VM005" => Some(("rewrite-without-key", db.message().to_owned())),
        _ => None,
    });
    match refusal {
        Some((rule, message)) => Problem::refused(migration, rule, message),
        None => failed(migration, error),
    }
}

/// What [`OwnDatabases::apply`] works on.
struct Work<'a> {
    names: &'a Names,
    known: &'a Known,
    /// The migration role's password for this time.
    password: &'a Secret,
    key: &'a IdentityKey,
    application: &'a str,
    sender: &'a str,
    list: &'a [Migration],
    /// The length of the record of migrations when the text was checked:
    /// `plans` are of `list` from there on.
    checked_from: usize,
    /// Each pending migration's statements, as byte ranges of its text.
    plans: &'a [Vec<Range<usize>>],
    deadline: Instant,
}

/// Every pending migration's text split into single statements, as byte
/// ranges of it, off the async workers; or the first rule broken, by the
/// migration that broke it. The task is awaited by the caller, so it has
/// an owner.
async fn plan(pending: &[Migration]) -> Result<Vec<Vec<Range<usize>>>, Problem> {
    // Copied: the parser runs on a blocking thread, which needs the texts
    // as its own; once per Version sent.
    let texts: Vec<(String, String)> = pending
        .iter()
        .map(|m| (m.name.clone(), m.sql.clone()))
        .collect();
    let parsed = tokio::task::spawn_blocking(move || {
        let mut plans = Vec::with_capacity(texts.len());
        for (name, sql) in &texts {
            match migration_text::statements(sql) {
                Ok(statements) => plans.push(statements),
                Err(refusal) => {
                    return Err(Problem::Refused {
                        migration: name.clone(),
                        rule: refusal.rule,
                        message: refusal.message,
                    });
                }
            }
        }
        Ok(plans)
    });
    parsed
        .await
        .map_err(|_| Problem::internal(steps::MIGRATIONS_TEXT))?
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
    name: String,
    sha256: String,
    sql_sha256: String,
}

impl FromRow for AppliedRow {
    type Error = tokio_postgres::Error;

    fn from_row(row: &Row) -> Result<Self, tokio_postgres::Error> {
        Ok(Self {
            place: row.try_get("place")?,
            name: row.try_get("name")?,
            sha256: row.try_get("sha256")?,
            sql_sha256: row.try_get("sql_sha256")?,
        })
    }
}

/// A row of `vm.capture_state()`.
struct CaptureRow {
    table_oid: u32,
    table_name: String,
    triggers: String,
}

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

/// A row of `vm.rewrite_after()`: a table (`relid`, `s`, `n`) and whether
/// the statement read it (`read`).
struct Rewritten {
    relid: u32,
    schema: String,
    table: String,
    was_read: bool,
}

impl FromRow for Rewritten {
    type Error = tokio_postgres::Error;

    fn from_row(row: &Row) -> Result<Self, tokio_postgres::Error> {
        Ok(Self {
            relid: row.try_get("relid")?,
            schema: row.try_get("s")?,
            table: row.try_get("n")?,
            was_read: row.try_get("read")?,
        })
    }
}

/// The rule a check of `vm.capture_problems()` answers. The rules are the
/// ones `own_db_schema.sql` (part of this program) writes, so the set is
/// closed; a word outside it is [`CaptureRule::Unknown`], which is read
/// without failing and refused as an internal problem, as it always was.
#[derive(Clone, Copy)]
enum CaptureRule {
    CaptureMissing,
    Deferrable,
    JsonCast,
    InVm,
    SecurityDefiner,
    IndexCode,
    TypeCode,
    Unknown,
}

impl CaptureRule {
    /// The rule's word, as a refusal names it; `None` for a rule unknown.
    fn word(self) -> Option<&'static str> {
        match self {
            Self::CaptureMissing => Some("capture-missing"),
            Self::Deferrable => Some("deferrable"),
            Self::JsonCast => Some("json-cast"),
            Self::InVm => Some("in-vm"),
            Self::SecurityDefiner => Some("security-definer"),
            Self::IndexCode => Some("index-code"),
            Self::TypeCode => Some("type-code"),
            Self::Unknown => None,
        }
    }
}

impl<'a> tokio_postgres::types::FromSql<'a> for CaptureRule {
    /// A column of text, read once here; a word not known is
    /// [`CaptureRule::Unknown`], not a failed read.
    fn from_sql(
        ty: &tokio_postgres::types::Type,
        raw: &'a [u8],
    ) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        let word = <&str as tokio_postgres::types::FromSql>::from_sql(ty, raw)?;
        Ok(match word {
            "capture-missing" => Self::CaptureMissing,
            "deferrable" => Self::Deferrable,
            "json-cast" => Self::JsonCast,
            "in-vm" => Self::InVm,
            "security-definer" => Self::SecurityDefiner,
            "index-code" => Self::IndexCode,
            "type-code" => Self::TypeCode,
            _ => Self::Unknown,
        })
    }

    fn accepts(ty: &tokio_postgres::types::Type) -> bool {
        <&str as tokio_postgres::types::FromSql>::accepts(ty)
    }
}

/// A row of `vm.capture_problems()`: the `rule` and the `message`.
struct CaptureProblem {
    rule: CaptureRule,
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
) -> Result<Vec<(i32, String, String, String)>, tokio_postgres::Error> {
    let rows = transaction
        .query("SELECT * FROM vm.applied_migrations()", &[])
        .await?;
    let mut record: Vec<(i32, String, String, String)> = all::<AppliedRow>(&rows)?
        .into_iter()
        .map(|r| (r.place, r.name, r.sha256, r.sql_sha256))
        .collect();
    record.sort_by_key(|(place, ..)| *place);
    Ok(record)
}

/// The capture triggers' catalog rows of every table, as
/// `vm.capture_state()` reads them on the migration role's session.
pub(super) async fn capture_state(
    transaction: &Transaction<'_>,
) -> Result<CaptureState, tokio_postgres::Error> {
    let rows = transaction
        .query("SELECT * FROM vm.capture_state()", &[])
        .await?;
    let mut state: CaptureState = all::<CaptureRow>(&rows)?
        .into_iter()
        .map(|r| (r.table_oid, r.table_name, r.triggers))
        .collect();
    state.sort_by_key(|(oid, ..)| *oid);
    Ok(state)
}

/// The first table, by name, whose capture triggers are not the very rows
/// they were `before`, among those that still exist `after` (a table
/// dropped takes its triggers with it; that is a change of structure).
pub(super) fn changed<'a>(before: &'a CaptureState, after: &CaptureState) -> Option<&'a str> {
    let now: HashMap<u32, &str> = after
        .iter()
        .map(|(oid, _, triggers)| (*oid, triggers.as_str()))
        .collect();
    before
        .iter()
        .find(|(oid, _, triggers)| now.get(oid).is_some_and(|t| *t != triggers.as_str()))
        .map(|(_, table, _)| table.as_str())
}

/// `work` until `deadline`; past it the statement running is cancelled and
/// Postgres's answer to that awaited for [`CANCEL_GRACE`]. `None` when there
/// was none, or the statement succeeded anyway: the time is up either way.
pub(super) async fn within<T>(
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
    match tokio::time::timeout(CANCEL_GRACE, work).await {
        Ok(Err(error)) if error.as_db_error().is_some() => Some(Err(error)),
        Ok(_) | Err(_) => None,
    }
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
