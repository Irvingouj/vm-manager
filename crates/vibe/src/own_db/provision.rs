use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use tokio::time::Instant;
use tokio_postgres::{Config, Row};

use crate::application_name::ApplicationName;
use crate::calendar::{Interval, Timestamp};
use crate::credentials::{
    NotServed, Password as WhichPassword, open_own_password, seal_own_password,
};
use crate::executor::{Repair, RuntimeLogin};
use crate::log;
use crate::platform_db::{
    Client, Connection, DbError, FromRow, Ident, Literal, PlatformDatabase, SearchPath,
    Transaction, Verbatim, sql, statement_timeout,
};

use super::known::{FACTS, Facts, Known, Names, REPLACEMENT_EVERY, Secret};
use super::problem::{Problem, steps};
use super::{
    CLOSE_TIMEOUT, CONNECT_TIMEOUT, FORM, KnownOwn, LOGIN_VALID, MAX_IDENTIFIER, MIGRATION_TIMEOUT,
    MIGRATIONS_LOCK, OwnDatabases, PLATFORM_SCHEMA, SETUP_TIMEOUT, TAKE_OVER_VM, TERMINATE_WAIT,
    vm_grants,
};

/// An own database's sealed passwords and whether it is `ready`: the
/// columns `platform_password`, `runtime_password` and `ready`.
struct StoredPasswords {
    platform: String,
    runtime: String,
    ready: bool,
}

impl FromRow for StoredPasswords {
    type Error = tokio_postgres::Error;

    fn from_row(row: &Row) -> Result<Self, tokio_postgres::Error> {
        Ok(Self {
            platform: row.try_get("platform_password")?,
            runtime: row.try_get("runtime_password")?,
            ready: row.try_get("ready")?,
        })
    }
}

/// The pool can restore only its own role's password. Holding the platform
/// pool and verifier permits directly avoids a cycle through OwnDatabases.
pub(super) struct RestoreLogin {
    pub(super) platform: Arc<PlatformDatabase>,
    pub(super) deriving: Arc<tokio::sync::Semaphore>,
    pub(super) known: Arc<Known>,
    pub(super) role: Ident,
}

impl RuntimeLogin for RestoreLogin {
    fn at_open(&self, deadline: Instant) -> Pin<Box<dyn Future<Output = Repair> + Send + '_>> {
        // A slow refusal must see the result of a repair that finished
        // while its login was in flight. Only later opens get a new cell.
        let generation = Arc::clone(&self.known.repair.lock());
        Box::pin(async move {
            // Cancellation releases initialization to another waiter.
            // No lock or background task owns the database transaction.
            *generation
                .get_or_init(|| async {
                    let result = match self.restore(deadline).await {
                        Ok(()) => Repair::Restored,
                        Err(_) => Repair::Failed,
                    };
                    *self.known.repair.lock() = Arc::default();
                    result
                })
                .await
        })
    }
}

/// Serialize every write that can enable a login or install a password
/// with the worker marking this immutable Application id as retiring.
/// A repair already in progress finishes first; a late one cannot reopen it.
async fn lock_for_login(tx: &Transaction<'_>, number: i64) -> Result<(), DbError> {
    let found = tx
        .query_opt(
            "SELECT id FROM applications WHERE id = $1 AND NOT retiring FOR SHARE",
            &[&number],
        )
        .await?;
    if found.is_none() {
        return Err(DbError::unexpected(
            "own database no longer accepts login changes",
        ));
    }
    Ok(())
}

impl RestoreLogin {
    async fn restore(&self, deadline: Instant) -> Result<(), Problem> {
        let [verifier] =
            OwnDatabases::verifiers(&self.deriving, [&self.known.runtime_password]).await?;
        self.platform
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                // A dropped connection may leave Postgres waiting on the
                // role lock. Bound that wait on the server too. Zero would
                // turn both timeouts off.
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.as_millis() == 0 {
                    return Err(DbError::timed_out("restoring the runtime login", remaining));
                }
                transaction
                    .batch_execute(statement_timeout(remaining).sql())
                    .await?;
                lock_for_login(&transaction, self.known.number).await?;
                transaction
                    .batch_execute(
                        sql!(
                            "ALTER ROLE {role} PASSWORD {verifier}",
                            role = self.role,
                            verifier = Literal::quote(verifier.as_str())
                        )
                        .sql(),
                    )
                    .await?;
                transaction.commit().await.map_err(DbError::from)
            })
            .await
            .map_err(|e| Problem::unavailable(steps::PASSWORDS_REPLACED, &e))
    }
}

struct EarlyApplication {
    number: i64,
    name: ApplicationName,
}

impl FromRow for EarlyApplication {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            number: row.try_get("id")?,
            name: row.try_get("name")?,
        })
    }
}

impl OwnDatabases {
    /// Step 3 introduced own databases. Only a complete Version history
    /// from before that step can establish that an empty database is safe.
    /// A non-ready row holds the passwords of an interrupted attempt.
    pub(super) async fn provision_early_applications(&self) -> Result<(), DbError> {
        // One Application at a time, releasing the platform connection
        // before provisioning. Advance even on failure; retry at next start.
        let mut after = 0_i64;
        loop {
            let next = self
                .platform
                .pool()
                .run(async |client: &mut Client| {
                    let row = client
                        .query_opt(
                            "SELECT a.id, a.name
                             FROM applications a
                             JOIN structure_steps s ON s.number = 3
                             WHERE a.expires_at IS NULL AND a.id > $1
                               AND NOT EXISTS (SELECT 1 FROM own_databases o
                                               WHERE o.application_id = a.id AND o.ready)
                               AND EXISTS (SELECT 1 FROM versions v WHERE v.application_id = a.id)
                               AND NOT EXISTS (SELECT 1 FROM versions v
                                               WHERE v.application_id = a.id
                                                 AND (v.created_at >= s.applied_at
                                                      OR v.migrations <> '[]'::jsonb))
                             ORDER BY a.id LIMIT 1",
                            &[&after],
                        )
                        .await?;
                    row.as_ref().map(EarlyApplication::from_row).transpose()
                })
                .await?;
            let Some(EarlyApplication { number, name }) = next else {
                return Ok(());
            };
            after = number;
            let work = self.provision(number, &name);
            let result = Problem::within(steps::SET_UP, SETUP_TIMEOUT, work)
                .await
                .and_then(|result| result);
            if let Err(problem) = result {
                log::report(&super::OwnDatabaseNotInForm {
                    application: name.as_str(),
                    problem: problem.step(),
                });
            }
        }
    }

    /// An own database that is not served, at its next use — a request that
    /// uses it, or a Version sent to it: without the key it stays so
    /// (`unavailable`, nothing sent, nothing recorded); with a password that
    /// does not open, the platform chooses new passwords, sets them on the
    /// roles as the platform's own role (within [`SETUP_TIMEOUT`]), seals
    /// them for the Application's row, keeps them, writes
    /// `own-database-passwords-replaced`, and serves it. A replacement that
    /// fails is tried again at a later use, at most once in
    /// [`REPLACEMENT_EVERY`]; the use that found it failing is
    /// `unavailable`. `None` when `application` has no own database held as
    /// not served, or once another use has replaced its passwords (then the
    /// known one).
    pub(super) async fn replace_at_use(
        &self,
        application: &ApplicationName,
    ) -> Result<Option<KnownOwn>, Problem> {
        let Some((name, held)) = self.unusable(application) else {
            return Ok(self.known(application));
        };
        // The forgetting `forget` last did: a replacement began before it
        // must not put the own database back.
        let generation = self.generation(application);
        held.mention(application, crate::log::Mention::OncePerMinute);
        if held.problem != NotServed::DoesNotOpen {
            return Err(Problem::NotServed);
        }
        let Some(vault) = &self.vault else {
            return Err(Problem::NotServed);
        };
        // One at a time: two operations that meet it together choose once.
        let _turn = Problem::within(steps::TURN, SETUP_TIMEOUT, held.replacing.lock()).await?;
        if let Some(known) = self.known(application) {
            return Ok(Some(known));
        }
        if self.generation(application) != generation {
            return Err(Problem::NotServed);
        }
        // At most one attempt in `REPLACEMENT_EVERY`, whatever became of it:
        // a failed replacement is tried again at a later use, never on every
        // use.
        if !held.attempted.claim(REPLACEMENT_EVERY) {
            return Err(Problem::NotServed);
        }
        let platform_password =
            Secret::generate().map_err(|_| Problem::internal(steps::PASSWORDS_REPLACED))?;
        let runtime_password =
            Secret::generate().map_err(|_| Problem::internal(steps::PASSWORDS_REPLACED))?;
        let names = self.names(held.number)?;
        Problem::within(
            steps::PASSWORDS_REPLACED,
            SETUP_TIMEOUT,
            self.set_passwords(&names, &platform_password, &runtime_password),
        )
        .await??;
        let sealed_platform = seal_own_password(
            vault,
            held.number,
            WhichPassword::Platform,
            platform_password.expose(),
        )
        .ok_or_else(|| Problem::internal(steps::PASSWORDS_REPLACED))?;
        let sealed_runtime = seal_own_password(
            vault,
            held.number,
            WhichPassword::Runtime,
            runtime_password.expose(),
        )
        .ok_or_else(|| Problem::internal(steps::PASSWORDS_REPLACED))?;
        self.platform
            .pool()
            .run(async |client: &mut Client| {
                client
                    .execute(
                        "UPDATE own_databases
                            SET platform_password = $2, runtime_password = $3
                          WHERE application_id = $1",
                        &[&held.number, &sealed_platform, &sealed_runtime],
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await
            .map_err(|e| Problem::unavailable(steps::PASSWORDS_REPLACED, &e))?;
        log::report(&OwnDatabasePasswordsReplaced {
            application: application.as_str(),
            reason: held.problem.word(),
        });
        let known = Arc::new(Known::new(held.number, platform_password, runtime_password));
        // Under the known map's lock, as `forget` takes it: an own database
        // it let go is not put back.
        let mut all = self.known.write();
        if self.generation(application) != generation {
            return Err(Problem::NotServed);
        }
        self.unusable.write().remove(application);
        let known = Arc::clone(all.entry(name).or_insert(known));
        Ok(Some(KnownOwn {
            name: Arc::new(application.clone()),
            known,
        }))
    }

    /// Sets the two logging-in role passwords on the roles, as the
    /// platform's own role: the SCRAM verifiers are derived in the program
    /// and Postgres is sent those, never the passwords. The roles are not
    /// created, and nothing of the database or its data is touched.
    async fn set_passwords(
        &self,
        names: &Names,
        platform_password: &Secret,
        runtime_password: &Secret,
    ) -> Result<(), Problem> {
        let [platform_verifier, runtime_verifier] =
            Self::verifiers(&self.deriving, [platform_password, runtime_password]).await?;
        self.platform
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                lock_for_login(&transaction, names.number).await?;
                for (role, verifier) in [
                    (&names.platform, &platform_verifier),
                    (&names.runtime, &runtime_verifier),
                ] {
                    transaction
                        .batch_execute(
                            sql!(
                                "ALTER ROLE {role} LOGIN PASSWORD {verifier}",
                                role = Ident::quote(role),
                                verifier = Literal::quote(verifier.as_str())
                            )
                            .sql(),
                        )
                        .await?;
                }
                transaction.commit().await.map_err(DbError::from)
            })
            .await
            .map_err(|e| Problem::unavailable(steps::PASSWORDS_REPLACED, &e))
    }

    pub(super) fn names(&self, number: i64) -> Result<Names, Problem> {
        let database = format!("{}_app_{number}", self.prefix);
        let names = Names {
            number,
            platform: format!("{database}_platform"),
            owner: format!("{database}_owner"),
            runtime: format!("{database}_runtime"),
            database,
        };
        if names.platform.len() > MAX_IDENTIFIER {
            return Err(Problem::internal(steps::NAME.said(
                "naming the own database: the platform database's name is too long for its own databases' names (at most 63 bytes with _app_<n>_platform)",
            )));
        }
        Ok(names)
    }

    /// Creates the own database of `name` and its roles, or finishes what
    /// an earlier attempt left half done.
    pub(super) async fn provision(
        &self,
        number: i64,
        name: &ApplicationName,
    ) -> Result<Arc<Known>, Problem> {
        // The forgetting `forget` last did: a provisioning begun before one
        // must not put the own database back, its rows having been deleted.
        let generation = self.generation(name);
        let names = self.names(number)?;
        let (known, ready) = self.passwords(number).await?;
        if !ready {
            self.roles(&names, &known).await?;
            self.create_database(&names).await?;
            self.give_database(&names).await?;
            self.set_up(&names, name, &known).await?;
            self.keep_found(&names, &known).await?;
            self.platform
                .pool()
                .run(async |client: &mut Client| {
                    client
                        .execute(
                            "UPDATE own_databases SET ready = true, form = $2 WHERE application_id = $1",
                            &[&number, &FORM],
                        )
                        .await
                        .map_err(DbError::from)
                })
                .await
                .map_err(|e| Problem::unavailable(steps::RECORD_READY, &e))?;
            known.in_form.store(true, Ordering::Release);
            log::report(&OwnDatabaseCreated {
                application: name.as_str(),
                database: &names.database,
            });
        }
        let known = Arc::new(known);
        // Under the known map's lock, as `forget` takes it: what it let go
        // while this was under way is not put back, and this use is given
        // what memory holds (or what it made, for this answer only).
        let mut all = self.known.write();
        if self.generation(name) != generation {
            return Ok(match all.get(name) {
                Some(known) => Arc::clone(known),
                None => known,
            });
        }
        let known = all.entry(Arc::new(name.clone())).or_insert(known);
        Ok(Arc::clone(known))
    }

    /// The Application's passwords as stored, choosing and storing new ones
    /// first if it has none or they do not open (sealed for its row, before
    /// any statement carries them); and whether its own database is ready.
    async fn passwords(&self, number: i64) -> Result<(Known, bool), Problem> {
        // Without the key no own database is made. A first Version, which
        // makes one with or without migrations, is `409` `no-secret-key`
        // and nothing of it is kept; a Version to an own database that
        // exists but is not served is `503` `unavailable`
        // (blackbox/CONTRACT.md, "Resources and Grants in full: At start").
        let Some(vault) = self.vault.as_ref() else {
            let exists = self
                .platform
                .pool()
                .run(async |client: &mut Client| {
                    client
                        .query_opt(
                            "SELECT 1 FROM own_databases WHERE application_id = $1",
                            &[&number],
                        )
                        .await
                        .map(|row| row.is_some())
                        .map_err(DbError::from)
                })
                .await
                .map_err(|e| Problem::unavailable(steps::PASSWORDS, &e))?;
            return Err(if exists {
                Problem::NotServed
            } else {
                Problem::NoSecretKey
            });
        };
        let generate = || Secret::generate().map_err(|_| Problem::internal(steps::PASSWORDS));
        let fresh = (generate()?, generate()?);
        let seal = |which: WhichPassword, password: &Secret| {
            seal_own_password(vault, number, which, password.expose())
                .ok_or_else(|| Problem::internal(steps::PASSWORDS))
        };
        let (fresh_platform, fresh_runtime) = (
            seal(WhichPassword::Platform, &fresh.0)?,
            seal(WhichPassword::Runtime, &fresh.1)?,
        );
        let fresh_again = (generate()?, generate()?);
        let (again_platform, again_runtime) = (
            seal(WhichPassword::Platform, &fresh_again.0)?,
            seal(WhichPassword::Runtime, &fresh_again.1)?,
        );
        self.platform
            .pool()
            .run(async |client: &mut Client| {
                client
                    .execute(
                        "INSERT INTO own_databases (application_id, platform_password, runtime_password, form)
                         VALUES ($1, $2, $3, $4) ON CONFLICT (application_id) DO NOTHING",
                        &[&number, &fresh_platform, &fresh_runtime, &FORM],
                    )
                    .await
                    ?;
                // A row from before ADR 0017 has no platform password yet.
                client
                    .execute(
                        "UPDATE own_databases SET platform_password = $2
                         WHERE application_id = $1 AND platform_password IS NULL",
                        &[&number, &fresh_platform],
                    )
                    .await
                    ?;
                // A statement of its own, so that it sees the row whichever
                // of two attempts at once wrote it.
                let row = client
                    .query_one(
                        "SELECT platform_password, runtime_password, ready
                         FROM own_databases WHERE application_id = $1",
                        &[&number],
                    )
                    .await
                    ?;
                let StoredPasswords {
                    platform: stored_platform,
                    runtime: stored_runtime,
                    ready,
                } = StoredPasswords::from_row(&row)?;
                let opened = open_own_password(vault, number, WhichPassword::Platform, &stored_platform)
                    .zip(open_own_password(vault, number, WhichPassword::Runtime, &stored_runtime));
                let (platform_password, runtime_password) = match opened {
                    Some((platform_password, runtime_password)) => {
                        (Secret::new(platform_password), Secret::new(runtime_password))
                    }
                    // Stored under another key, or in the clear form of
                    // before: this program chooses new ones, and the roles
                    // are given them next.
                    None => {
                        client
                            .execute(
                                "UPDATE own_databases
                                    SET platform_password = $2, runtime_password = $3
                                  WHERE application_id = $1",
                                &[&number, &again_platform, &again_runtime],
                            )
                            .await
                            ?;
                        (fresh_again.0, fresh_again.1)
                    }
                };
                Ok((
                    Known::new(number, platform_password, runtime_password),
                    ready,
                ))
            })
            .await
            .map_err(|e| Problem::unavailable(steps::PASSWORDS, &e))
    }

    /// The three roles, as the platform's role, with the stored passwords,
    /// whether or not an earlier attempt or an earlier form made them: the
    /// platform's role and the runtime role log in, the migration role does
    /// not and has no password. The platform's role may become the
    /// database's platform role (to create or take the database for it)
    /// and nothing else of it; the database's platform role inherits the
    /// migration role's rights (to put the capture on its tables) and may
    /// not become it.
    async fn roles(&self, names: &Names, known: &Known) -> Result<(), Problem> {
        let [platform_verifier, runtime_verifier] = Self::verifiers(
            &self.deriving,
            [&known.platform_password, &known.runtime_password],
        )
        .await?;
        let number = known.number;
        self.platform
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                lock_for_login(&transaction, number).await?;
                // Two at once take turns here.
                transaction
                    .execute(
                        "SELECT pg_advisory_xact_lock(hashtextextended('vm own database ' || $1::bigint::text, 0))",
                        &[&number],
                    )
                    .await
                    ?;
                for (role, rest) in [
                    (
                        &names.platform,
                        sql!(
                            "LOGIN PASSWORD {verifier}",
                            verifier = Literal::quote(platform_verifier.as_str())
                        ),
                    ),
                    (
                        &names.runtime,
                        sql!(
                            "LOGIN PASSWORD {verifier}",
                            verifier = Literal::quote(runtime_verifier.as_str())
                        ),
                    ),
                    (&names.owner, sql!("NOLOGIN PASSWORD NULL")),
                ] {
                    let exists: bool = transaction
                        .query_one(
                            "SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1) AS present",
                            &[role],
                        )
                        .await
                        .and_then(|row| row.try_get("present"))
                        ?;
                    // What an earlier attempt or form made is set again: a
                    // role of this name is this platform's, by its name.
                    let verb = if exists { "ALTER" } else { "CREATE" };
                    transaction
                        .batch_execute(
                            sql!(
                                "{verb} ROLE {role} {rest}",
                                verb = verb,
                                role = Ident::quote(role),
                                rest = rest
                            )
                            .sql(),
                        )
                        .await
                        ?;
                }
                transaction
                    .batch_execute(
                        sql!(
                            "GRANT {platform} TO CURRENT_USER WITH INHERIT FALSE, SET TRUE;
                         GRANT {owner} TO {platform} WITH INHERIT TRUE, SET FALSE;",
                            platform = Ident::quote(&names.platform),
                            owner = Ident::quote(&names.owner),
                        )
                        .sql(),
                    )
                    .await
                    ?;
                transaction.commit().await.map_err(DbError::from)
            })
            .await
            .map_err(|e| Problem::unavailable(steps::ROLES, &e))
    }

    /// `CREATE DATABASE`, from `template0` so that nothing is in it, owned
    /// by the platform's role of it; one an earlier attempt made is taken
    /// as it is.
    async fn create_database(&self, names: &Names) -> Result<(), Problem> {
        let statement = sql!(
            "CREATE DATABASE {database} OWNER {platform} TEMPLATE template0",
            database = Ident::quote(&names.database),
            platform = Ident::quote(&names.platform)
        );
        let created = self
            .platform
            .pool()
            .run(async |client: &mut Client| {
                client
                    .batch_execute(statement.sql())
                    .await
                    .map_err(DbError::from)
            })
            .await;
        match created {
            Ok(()) => Ok(()),
            // Made meanwhile by another: `duplicate_database` (42P04), or
            // the catalog's `unique_violation` (23505) when two make it at once.
            Err(error)
                if error.code().is_some_and(|c| {
                    *c == tokio_postgres::error::SqlState::DUPLICATE_DATABASE
                        || *c == tokio_postgres::error::SqlState::UNIQUE_VIOLATION
                }) =>
            {
                Ok(())
            }
            Err(error) => Err(Problem::unavailable(steps::CREATE, &error)),
        }
    }

    /// Gives the database to its platform role if the migration role owns
    /// it (the form before ADR 0017, or a database an earlier program
    /// began to make). The platform's role may give away only what it
    /// owns, so for this one transaction it inherits the migration role's
    /// rights, then gives that membership up again.
    async fn give_database(&self, names: &Names) -> Result<(), Problem> {
        self.platform
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                let owner: Option<String> = transaction
                    .query_opt(
                        "SELECT pg_get_userbyid(datdba)::text AS owner FROM pg_database WHERE datname = $1",
                        &[&names.database],
                    )
                    .await
                    ?
                    .map(|row| row.try_get("owner"))
                    .transpose()
                    ?;
                match owner {
                    Some(owner) if owner == names.platform => {}
                    Some(owner) if owner == names.owner => {
                        transaction
                            .batch_execute(
                                sql!(
                                    "GRANT {owner} TO CURRENT_USER WITH INHERIT TRUE, SET FALSE;
                                 ALTER DATABASE {database} OWNER TO {platform};
                                 REVOKE {owner} FROM CURRENT_USER;",
                                    owner = Ident::quote(&names.owner),
                                    database = Ident::quote(&names.database),
                                    platform = Ident::quote(&names.platform),
                                )
                                .sql(),
                            )
                            .await
                            ?;
                    }
                    _ => {
                        return Err(DbError::unexpected(
                            "the own database is missing or owned by a role that is not the platform's",
                        ));
                    }
                }
                transaction.commit().await.map_err(DbError::from)
            })
            .await
            .map_err(|e| Problem::unavailable(steps::OWNER, &e))
    }

    /// As the platform's role of the database, in it, in one transaction
    /// within [`SETUP_TIMEOUT`]: its comment, `PUBLIC`'s rights taken away,
    /// the migration role's and the runtime role's rights, now and on what
    /// the migration role makes later; whatever in `vm` the migration role
    /// owns (the earlier form) taken over; the platform's schema `vm` made
    /// sure of, and the grants in it.
    async fn set_up(
        &self,
        names: &Names,
        application: &ApplicationName,
        known: &Known,
    ) -> Result<(), Problem> {
        let step = steps::PRIVILEGES;
        Problem::within(steps::SET_UP, SETUP_TIMEOUT, async {
            let mut connection = self.connect_platform(names, known).await?;
            let database = Ident::quote(&names.database);
            let owner = Ident::quote(&names.owner);
            let runtime = Ident::quote(&names.runtime);
            let privileges = sql!(
                "COMMENT ON DATABASE {database} IS {comment};
                 ALTER DATABASE {database} RESET ALL;
                 REVOKE ALL ON DATABASE {database} FROM PUBLIC;
                 GRANT CONNECT, CREATE ON DATABASE {database} TO {owner};
                 GRANT CONNECT ON DATABASE {database} TO {runtime};
                 REVOKE ALL ON SCHEMA public FROM PUBLIC;
                 GRANT USAGE, CREATE ON SCHEMA public TO {owner};
                 GRANT USAGE ON SCHEMA public TO {runtime};
                 ALTER DEFAULT PRIVILEGES FOR ROLE {owner}
                     GRANT SELECT, INSERT, UPDATE, DELETE ON TABLES TO {runtime};
                 ALTER DEFAULT PRIVILEGES FOR ROLE {owner}
                     GRANT USAGE, SELECT ON SEQUENCES TO {runtime};
                 ALTER DEFAULT PRIVILEGES FOR ROLE {owner}
                     GRANT USAGE ON SCHEMAS TO {runtime};",
                database = database,
                owner = owner,
                runtime = runtime,
                comment = Literal::quote(&format!("vibe application {application}")),
            );
            let fail = |e: &tokio_postgres::Error| Problem::postgres(step, e);
            let transaction = connection
                .client_mut()
                .transaction()
                .await
                .map_err(|e| fail(&e))?;
            transaction
                .execute(
                    "SELECT pg_catalog.pg_advisory_xact_lock($1)",
                    &[&MIGRATIONS_LOCK],
                )
                .await
                .map_err(|e| fail(&e))?;
            transaction
                .batch_execute(privileges.sql())
                .await
                .map_err(|e| fail(&e))?;
            let take_over = transaction
                .query(TAKE_OVER_VM, &[&names.owner])
                .await
                .map_err(|e| fail(&e))?;
            for row in &take_over {
                let statement: &str = row.try_get("s").map_err(|e| fail(&e))?;
                transaction
                    .batch_execute(Verbatim::quoted_by_postgres(statement).sql())
                    .await
                    .map_err(|e| fail(&e))?;
            }
            transaction
                .batch_execute(PLATFORM_SCHEMA)
                .await
                .map_err(|e| Problem::postgres(steps::SCHEMA, &e))?;
            transaction
                .batch_execute(vm_grants(&owner, &runtime).sql())
                .await
                .map_err(|e| fail(&e))?;
            transaction.commit().await.map_err(|e| fail(&e))
        })
        .await?
    }

    /// Brings the own database of `application` to [`FORM`] and closes its
    /// migration role, unless this program has already; one at a time per
    /// own database.
    pub(super) async fn ensure_form(
        &self,
        application: &ApplicationName,
        known: &Known,
    ) -> Result<(), Problem> {
        if known.in_form.load(Ordering::Acquire) {
            return Ok(());
        }
        let _turn = Problem::within(steps::TURN, SETUP_TIMEOUT, known.turn.lock()).await?;
        // Each of its steps has a time limit of its own; the whole of it
        // too, so that the turn is never held past one.
        Problem::within(
            steps::FORM,
            MIGRATION_TIMEOUT,
            self.ensure_form_in_turn(application, known),
        )
        .await?
    }

    /// [`Self::ensure_form`], its turn already held.
    pub(super) async fn ensure_form_in_turn(
        &self,
        application: &ApplicationName,
        known: &Known,
    ) -> Result<(), Problem> {
        if known.in_form.load(Ordering::Acquire) {
            return Ok(());
        }
        let names = self.names(known.number)?;
        let prefix = self.prefix.as_str();
        let number = known.number;
        let facts = self
            .platform
            .pool()
            .run(async |client: &mut Client| {
                let row = client.query_opt(FACTS, &[&prefix, &Some(number)]).await?;
                row.map(|row| Facts::from_row(&row))
                    .transpose()
                    .map_err(DbError::from)
            })
            .await
            .map_err(|e| Problem::unavailable(steps::FORM_READ, &e))?
            .ok_or(Problem::internal(
                steps::FORM_READ.said("reading the own database's form: it is not ready"),
            ))?;
        if facts.earlier() {
            self.roles(&names, known).await?;
            self.give_database(&names).await?;
            self.set_up(&names, application, known).await?;
            // What the earlier form's tables are now, the platform's own
            // capture made whole on them, is the baseline: nothing was kept
            // of them before (blackbox/CONTRACT.md, "What something else
            // changed").
            self.keep_found(&names, known).await?;
            self.platform
                .pool()
                .run(async |client: &mut Client| {
                    client
                        .execute(
                            "UPDATE own_databases SET form = $2, owner_password = NULL
                             WHERE application_id = $1",
                            &[&number, &FORM],
                        )
                        .await
                        .map_err(DbError::from)
                })
                .await
                .map_err(|e| Problem::unavailable(steps::FORM_RECORD, &e))?;
            log::report(&OwnDatabaseBroughtToForm {
                application: application.as_str(),
                database: &names.database,
                form: FORM,
            });
        }
        if facts.earlier() || facts.open() {
            Problem::within(
                steps::MIGRATION_ROLE_CLOSE,
                CLOSE_TIMEOUT,
                self.close_owner(&names, known),
            )
            .await??;
        }
        known.in_form.store(true, Ordering::Release);
        Ok(())
    }

    /// A connection to the own database, logged in as its platform role.
    pub(super) async fn connect_platform(
        &self,
        names: &Names,
        known: &Known,
    ) -> Result<Connection, Problem> {
        self.connect(
            names,
            &names.platform,
            &known.platform_password,
            SearchPath::Pinned,
        )
        .await
        .map_err(|e| Problem::unavailable(steps::CONNECT, &e))
    }

    /// A connection to the own database, logged in as `role`.
    /// `search_path`: [`SearchPath::Pinned`] sets the session's search path in
    /// the startup packet to the catalog alone (`pg_catalog, pg_temp`), which no setting of the
    /// database's or the role's (`ALTER DATABASE ... SET`, `ALTER ROLE ...
    /// SET`) overrides, so that nothing of the Application's (a function,
    /// an operator or a type in `public`) is found by a statement of the
    /// platform's. Every session as the platform's role is; the migration
    /// role's is not, since migrations are written for the usual path.
    pub(super) async fn connect(
        &self,
        names: &Names,
        role: &str,
        password: &Secret,
        search_path: SearchPath,
    ) -> Result<Connection, DbError> {
        let mut config = Config::new();
        config
            .host(&self.host)
            .port(self.port)
            .user(role)
            .password(password.expose())
            .dbname(&names.database)
            .application_name("vibe")
            .connect_timeout(CONNECT_TIMEOUT);
        crate::platform_db::detect_dead_peers(&mut config);
        config.options(crate::platform_db::startup_options(search_path, None));
        Connection::open(&config, CONNECT_TIMEOUT).await
    }

    /// Lets the migration role log in with a fresh password, valid for
    /// [`LOGIN_VALID`], its own settings (which a migration may have
    /// changed) reset; answers the password, which is kept nowhere else.
    pub(super) async fn open_owner(&self, names: &Names) -> Result<Secret, Problem> {
        let fresh = Secret::generate().map_err(|_| Problem::internal(steps::PASSWORDS))?;
        let [verifier] = Self::verifiers(&self.deriving, [&fresh]).await?;
        self.platform
            .pool()
            .run(async |client: &mut Client| {
                let transaction = client.transaction().await?;
                lock_for_login(&transaction, names.number).await?;
                let until: Timestamp = transaction
                    .query_one(
                        "SELECT pg_catalog.clock_timestamp() + $1::pg_catalog.interval AS until",
                        &[&Interval(LOGIN_VALID)],
                    )
                    .await
                    .and_then(|row| row.try_get("until"))?;
                transaction
                    .batch_execute(
                        sql!(
                            "ALTER ROLE {owner} RESET ALL;
                         ALTER ROLE {owner} IN DATABASE {database} RESET ALL;
                         ALTER ROLE {owner} LOGIN PASSWORD {verifier} VALID UNTIL {until};",
                            owner = Ident::quote(&names.owner),
                            database = Ident::quote(&names.database),
                            verifier = Literal::quote(verifier.as_str()),
                            // `VALID UNTIL` takes the ISO 8601 text of the instant (checked
                            // against Postgres 18: the same instant in any session time zone).
                            until = Literal::quote(&until.text()),
                        )
                        .sql(),
                    )
                    .await?;
                transaction.commit().await.map_err(DbError::from)
            })
            .await
            .map_err(|e| Problem::unavailable(steps::MIGRATION_ROLE_OPEN, &e))?;
        Ok(fresh)
    }

    /// Closes the migration role: it may no longer log in and has no
    /// password; then every session of it is ended, as the database's
    /// platform role (which may, inheriting its rights): one opened while
    /// it could log in, by whoever learnt a password a migration gave it,
    /// would otherwise outlive this.
    pub(super) async fn close_owner(&self, names: &Names, known: &Known) -> Result<(), Problem> {
        self.platform
            .pool()
            .run(async |client: &mut Client| {
                client
                    .batch_execute(
                        sql!(
                            "ALTER ROLE {owner} NOLOGIN PASSWORD NULL",
                            owner = Ident::quote(&names.owner)
                        )
                        .sql(),
                    )
                    .await
                    .map_err(DbError::from)
            })
            .await
            .map_err(|e| Problem::unavailable(steps::MIGRATION_ROLE_CLOSE, &e))?;
        let connection = self.connect_platform(names, known).await?;
        connection
            .client()
            .query(
                "SELECT pg_catalog.pg_terminate_backend(s.pid, $2)
                   FROM pg_catalog.pg_stat_activity s WHERE s.usename = $1",
                &[
                    &names.owner,
                    &i64::try_from(TERMINATE_WAIT.as_millis()).unwrap_or(i64::MAX),
                ],
            )
            .await
            .map_err(|e| Problem::postgres(steps::MIGRATION_ROLE_SESSIONS, &e))?;
        Ok(())
    }
}

log::record_type! {
    /// An own database's passwords were not readable and were replaced.
    OwnDatabasePasswordsReplaced<'a> = "own-database-passwords-replaced", Info {
        application: &'a str,
        reason: &'a str,
    }
}

log::record_type! {
    /// An Application's own database was created.
    OwnDatabaseCreated<'a> = "own-database-created", Info {
        application: &'a str,
        database: &'a str,
    }
}

log::record_type! {
    /// An own database was brought to the form this program expects.
    OwnDatabaseBroughtToForm<'a> = "own-database-brought-to-form", Info {
        application: &'a str,
        database: &'a str,
        form: i32,
    }
}

impl OwnDatabases {
    /// Close logins in the first claim, before a busy database can delay
    /// DROP. The claim and all role changes roll back together on failure.
    pub(crate) async fn close_claimed_roles(
        &self,
        tx: &Transaction<'_>,
        number: i64,
    ) -> Result<(), DbError> {
        let names = self
            .names(number)
            .map_err(|_| DbError::unexpected("invalid own database identity"))?;
        let database = tx
            .query_opt(
                "SELECT pg_catalog.pg_get_userbyid(datdba)::text AS owner
                   FROM pg_catalog.pg_database WHERE datname = $1",
                &[&names.database],
            )
            .await?;
        if let Some(row) = database
            && row.try_get::<_, &str>("owner")? != names.platform
        {
            return Err(DbError::unexpected(
                "unexpected owner of expired own database",
            ));
        }
        Self::close_roles(tx, &names).await
    }

    /// Called only in the final name-release transaction. A previous turn
    /// may already have dropped the database. Its reserved role names
    /// still belong to the provisioned id, including a partial setup.
    pub(crate) async fn close_retired_roles(
        &self,
        tx: &Transaction<'_>,
        number: i64,
    ) -> Result<(), DbError> {
        let names = self
            .names(number)
            .map_err(|_| DbError::unexpected("invalid own database identity"))?;
        let absent = tx
            .query_opt(
                "SELECT o.application_id FROM own_databases o
                  JOIN applications a ON a.id = o.application_id
                  WHERE o.application_id = $1 AND a.retiring
                    AND NOT EXISTS (SELECT FROM pg_catalog.pg_database WHERE datname = $2)",
                &[&number, &names.database],
            )
            .await?;
        if absent.is_none() {
            return Err(DbError::unexpected(
                "expired own database removal not confirmed",
            ));
        }
        Self::close_roles(tx, &names).await
    }

    async fn close_roles(tx: &Transaction<'_>, names: &Names) -> Result<(), DbError> {
        for role in [&names.runtime, &names.platform, &names.owner] {
            let present = tx
                .query_opt(
                    "SELECT oid FROM pg_catalog.pg_roles WHERE rolname = $1",
                    &[role],
                )
                .await?;
            if present.is_some() {
                tx.batch_execute(
                    sql!(
                        "ALTER ROLE {role} NOLOGIN PASSWORD NULL",
                        role = Ident::quote(role)
                    )
                    .sql(),
                )
                .await?;
            }
        }
        Ok(())
    }

    /// Only a previously provisioned, expired id reaches this point.
    /// Use its exact owner on a disposable connection. DROP cannot run in
    /// a transaction, so a lost reply is reconciled by checking pg_database
    /// on the next turn. A foreign owner always blocks name release.
    pub(crate) async fn retire(
        &self,
        application: &ApplicationName,
        number: i64,
    ) -> Result<(), DbError> {
        self.let_go(application);
        self.courier.release(number).await;
        let names = self
            .names(number)
            .map_err(|_| DbError::unexpected("invalid own database identity"))?;
        let connection = self.platform.pool().maintenance().await?;
        let client = connection.client();
        let operation = async {
            let found = client.query_opt(
                "SELECT pg_get_userbyid(datdba)::text AS owner FROM pg_database WHERE datname=$1",
                &[&names.database],
            ).await?;
            let Some(row) = found else { return Ok(()) };
            let owner: String = row.try_get("owner")?;
            if owner != names.platform {
                return Err(DbError::unexpected(
                    "unexpected owner of expired own database",
                ));
            }
            client
                .batch_execute(sql!("SET ROLE {role}", role = Ident::quote(&names.platform)).sql())
                .await?;
            client
                .batch_execute(
                    sql!(
                        "DROP DATABASE {database}",
                        database = Ident::quote(&names.database)
                    )
                    .sql(),
                )
                .await?;
            Ok(())
        };
        tokio::time::timeout(SETUP_TIMEOUT, operation)
            .await
            .map_err(|_| DbError::timed_out("dropping an expired own database", SETUP_TIMEOUT))?
    }
}
