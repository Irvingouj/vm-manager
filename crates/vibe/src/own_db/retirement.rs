//! Drain one bounded outbox batch per turn. The installation login owns
//! both disposable connections; neither uses an expired role's password.
use super::known::Names;
use super::{KEY_ROTATIONS_FORM, OwnDatabases, SETUP_TIMEOUT, drain_pending_key_rotations, relay};
use crate::application_name::ApplicationName;
use crate::calendar::Timestamp;
use crate::executor::AuditMore;
use crate::platform_db::{Client, DbError, FromRow, Ident, Transaction, column, sql};

struct StartupScan {
    cutoff: Timestamp,
    last_id: i64,
}

impl FromRow for StartupScan {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            cutoff: column(row, "cutoff")?,
            last_id: column(row, "last_id")?,
        })
    }
}

pub(crate) enum Claim {
    Startup(Timestamp),
    Worker,
}

impl OwnDatabases {
    /// Claim offline expirations and revisit unfinished claims, even after
    /// DROP. Never skip a busy Application row: a timeout or failed role
    /// change stops startup. The worker handles the own database itself.
    pub(crate) async fn close_pending_logins(&self) -> Result<(), DbError> {
        let scan = self.startup_scan().await?;
        let mut cursor = 0_i64;
        while cursor < scan.last_id {
            let next = self
                .platform
                .pool()
                .run(async |client: &mut Client| {
                    let tx = client.transaction().await?;
                    let row = tx
                        .query_opt(
                            "SELECT a.id FROM applications a
                              WHERE a.expires_at IS NOT NULL AND a.name NOT LIKE ':%'
                                AND a.id > $1 AND a.id <= $2
                                AND (a.retiring OR a.expires_at <= $3)
                              ORDER BY a.id LIMIT 1 FOR UPDATE OF a",
                            &[&cursor, &scan.last_id, &scan.cutoff],
                        )
                        .await?;
                    let Some(row) = row else {
                        return Ok(None);
                    };
                    let number = column(&row, "id")?;
                    self.claim_locked(&tx, number, Claim::Startup(scan.cutoff))
                        .await?;
                    tx.commit().await?;
                    Ok(Some(number))
                })
                .await?;
            let Some(number) = next else {
                break;
            };
            cursor = number;
        }
        Ok(())
    }

    async fn startup_scan(&self) -> Result<StartupScan, DbError> {
        self.platform
            .pool()
            .run(async |client: &mut Client| {
                let row = client
                    .query_one(
                        "SELECT now() AS cutoff, coalesce(max(a.id), 0) AS last_id
                           FROM applications a",
                        &[],
                    )
                    .await?;
                StartupScan::from_row(&row)
            })
            .await
    }

    /// Both selectors hold the same Application lock as restore. Recheck
    /// against the selector's clock: now() is fixed for the worker's
    /// transaction, while startup spans many transactions.
    pub(crate) async fn claim_locked(
        &self,
        tx: &Transaction<'_>,
        number: i64,
        claim: Claim,
    ) -> Result<(), DbError> {
        let cutoff = match claim {
            Claim::Startup(at) => Some(at),
            Claim::Worker => None,
        };
        let claimed = tx
            .execute(
                "UPDATE applications SET retiring = true, serving_version = NULL
                  WHERE id = $1 AND NOT retiring AND name NOT LIKE ':%'
                    AND expires_at <= coalesce($2::timestamptz, now())",
                &[&number, &cutoff],
            )
            .await?;
        // Require a durable claim even when UPDATE affected no rows.
        let row = tx
            .query_one(
                "SELECT EXISTS (SELECT FROM own_databases o WHERE o.application_id = a.id)
                        AS provisioned
                   FROM applications a WHERE a.id = $1 AND a.retiring AND a.name NOT LIKE ':%'",
                &[&number],
            )
            .await?;
        // Reclose once per restart, never once per cleanup batch.
        if column::<bool>(&row, "provisioned")?
            && (claimed == 1 || matches!(claim, Claim::Startup(_)))
        {
            self.close_claimed_roles(tx, number).await?;
        }
        Ok(())
    }

    async fn close_claimed_roles(&self, tx: &Transaction<'_>, number: i64) -> Result<(), DbError> {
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

    /// True only after DROP succeeded or its effect was observed on retry.
    pub(crate) async fn retire(
        &self,
        application: &ApplicationName,
        number: i64,
    ) -> Result<bool, DbError> {
        let names = self
            .names(number)
            .map_err(|_| DbError::unexpected("invalid own database identity"))?;
        tokio::time::timeout(SETUP_TIMEOUT, self.retire_turn(application, &names))
            .await
            .map_err(|_| DbError::timed_out("retiring an own database", SETUP_TIMEOUT))?
    }

    async fn retire_turn(
        &self,
        application: &ApplicationName,
        names: &Names,
    ) -> Result<bool, DbError> {
        let pool = self.platform.pool();
        let control = pool.maintenance().await?;
        let admin = control.client();
        // A second worker must never undo the connection fence between
        // the final empty read and DROP. Only this disposable session can
        // reopen or drop the database, and disconnect releases its lock.
        if !take_turn(admin, names.number, application).await? {
            return Ok(false);
        }
        self.let_go(application);
        self.courier.release(names.number).await;
        let Some(database) = Database::find(admin, names).await? else {
            // A previous DROP may have lost its reply.
            return Ok(true);
        };
        database.admit_installer(admin, names).await?;
        let target = pool
            .retirement_target(&names.database, relay::STEP_TIMEOUT)
            .await?;
        let client = target.client();
        client
            .batch_execute(sql!("SET ROLE {role}", role = Ident::quote(&names.platform)).sql())
            .await?;

        let outbox = database.has_outbox(client).await?;
        let outbox_retry = outbox
            && matches!(
                self.courier
                    .drain_once(client, names.number, application)
                    .await?,
                relay::Drain::Retry
            );
        let rotations_more = matches!(
            drain_rotations(application, &database, client).await?,
            AuditMore::More
        );
        if outbox_retry || rotations_more {
            return Ok(false);
        }
        // Leave inspection possible during shipment failures and while an
        // existing session might still commit. Do not wait inside DROP:
        // the last writer could commit and disconnect during that wait.
        if !alone(client).await? {
            return Ok(false);
        }
        admin
            .batch_execute(
                sql!(
                    "ALTER DATABASE {database} ALLOW_CONNECTIONS false",
                    database = Ident::quote(&names.database)
                )
                .sql(),
            )
            .await?;
        // Once the fence commits, recheck backends and prepared transactions.
        // Read the outbox and whether pending rotation audits remain in a
        // *fresh* snapshot after the last writer exited: a late committed
        // rotation must be reported before the database is dropped. The
        // bounded drain already ran above; only its leftover is checked here
        // so this turn keeps to its batch bound and a retry drains it. A
        // crash here is recovered by admit_installer on the next turn.
        if !alone(client).await? {
            return Ok(false);
        }
        let outbox_pending =
            database.has_outbox(client).await? && relay::read_mark(client).await?.is_some();
        let rotations_pending = has_pending_rotations(&database, client).await?;
        if outbox_pending || rotations_pending {
            return Ok(false);
        }
        drop(target);
        admin
            .batch_execute(
                sql!(
                    "DROP DATABASE {database}",
                    database = Ident::quote(&names.database)
                )
                .sql(),
            )
            .await?;
        Ok(true)
    }
}

async fn take_turn(
    admin: &Client,
    number: i64,
    application: &ApplicationName,
) -> Result<bool, DbError> {
    // Share provisioning's id key. Recheck the claim after acquisition:
    // another worker may already have released and reused the name.
    let lock = admin
        .query_one(
            "SELECT pg_catalog.pg_try_advisory_lock(
                pg_catalog.hashtextextended('vm own database ' || $1::bigint::text, 0)
             ) AS acquired",
            &[&number],
        )
        .await?;
    if !column::<bool>(&lock, "acquired")? {
        return Ok(false);
    }
    let current = admin
        .query_opt(
            "SELECT a.id FROM applications a JOIN own_databases o ON o.application_id = a.id
              WHERE a.id = $1 AND a.name = $2 AND a.retiring",
            &[&number, &application.as_str()],
        )
        .await?;
    Ok(current.is_some())
}

struct Database {
    owner: String,
    accepting: bool,
    installer: Connect,
    ready: Provision,
}

enum Connect {
    Granted,
    Needed,
}

enum Provision {
    Partial,
    Ready { form: i32 },
}

impl FromRow for Database {
    type Error = DbError;
    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            owner: column(row, "owner")?,
            accepting: column(row, "datallowconn")?,
            installer: if column(row, "can_connect")? {
                Connect::Granted
            } else {
                Connect::Needed
            },
            ready: if column(row, "ready")? {
                Provision::Ready {
                    form: column(row, "form")?,
                }
            } else {
                Provision::Partial
            },
        })
    }
}

impl Database {
    async fn find(admin: &Client, names: &Names) -> Result<Option<Self>, DbError> {
        let found = admin
            .query_opt(
                "SELECT pg_catalog.pg_get_userbyid(d.datdba)::text AS owner, d.datallowconn,
                        pg_catalog.has_database_privilege(d.oid, 'CONNECT') AS can_connect,
                        (SELECT o.ready FROM own_databases o
                           JOIN applications a ON a.id = o.application_id
                          WHERE a.id = $1 AND a.retiring) AS ready,
                        (SELECT o.form FROM own_databases o
                           JOIN applications a ON a.id = o.application_id
                          WHERE a.id = $1 AND a.retiring) AS form
                   FROM pg_catalog.pg_database d WHERE d.datname = $2",
                &[&names.number, &names.database],
            )
            .await?;
        found.as_ref().map(Self::from_row).transpose()
    }

    async fn admit_installer(&self, admin: &Client, names: &Names) -> Result<(), DbError> {
        if self.owner != names.platform {
            return Err(DbError::unexpected(
                "unexpected owner of expired own database",
            ));
        }
        admin
            .batch_execute(sql!("SET ROLE {role}", role = Ident::quote(&names.platform)).sql())
            .await?;
        if matches!(self.installer, Connect::Needed) {
            admin
                .batch_execute(
                    sql!(
                        "GRANT CONNECT ON DATABASE {database} TO SESSION_USER",
                        database = Ident::quote(&names.database)
                    )
                    .sql(),
                )
                .await?;
        }
        if !self.accepting {
            // Re-read from scratch after an interrupted fence. The three
            // Application roles stay NOLOGIN throughout recovery.
            admin
                .batch_execute(
                    sql!(
                        "ALTER DATABASE {database} ALLOW_CONNECTIONS true",
                        database = Ident::quote(&names.database)
                    )
                    .sql(),
                )
                .await?;
        }
        Ok(())
    }

    async fn has_outbox(&self, client: &Client) -> Result<bool, DbError> {
        if matches!(self.ready, Provision::Ready { .. }) {
            return Ok(true); // A missing outbox is an error for a ready database.
        }
        // Provisioning may have stopped before the vm schema was installed.
        has_table(client, "vm.outbox").await
    }

    async fn has_key_rotations(&self, client: &Client) -> Result<bool, DbError> {
        match &self.ready {
            // A ready form that added rotation support keeps its audit table;
            // missing it is an error, as for the outbox.
            Provision::Ready { form } if *form >= KEY_ROTATIONS_FORM => Ok(true),
            // An earlier form has no rotation records to drain.
            Provision::Ready { .. } => Ok(false),
            // Provisioning may have stopped before the vm schema was installed.
            Provision::Partial => has_table(client, "vm.key_rotations").await,
        }
    }
}

async fn has_table(client: &Client, table: &str) -> Result<bool, DbError> {
    let row = client
        .query_one(
            "SELECT pg_catalog.to_regclass($1) IS NOT NULL AS present",
            &[&table],
        )
        .await?;
    column(&row, "present")
}

/// One bounded turn of the pending rotation audit, when this own database
/// has rotation support. An earlier database has none to drain.
async fn drain_rotations(
    application: &ApplicationName,
    database: &Database,
    client: &Client,
) -> Result<AuditMore, DbError> {
    if !database.has_key_rotations(client).await? {
        return Ok(AuditMore::Done);
    }
    drain_pending_key_rotations(application, client).await
}

/// Whether an unemitted rotation audit remains, without draining or logging.
/// An earlier form has none; a partial database without the table has none;
/// a ready form with rotation support fails closed when its table is missing.
async fn has_pending_rotations(database: &Database, client: &Client) -> Result<bool, DbError> {
    if !database.has_key_rotations(client).await? {
        return Ok(false);
    }
    let row = client
        .query_one(
            "SELECT EXISTS (SELECT 1 FROM vm.key_rotations WHERE NOT emitted) AS pending",
            &[],
        )
        .await?;
    column(&row, "pending")
}

async fn alone(client: &Client) -> Result<bool, DbError> {
    let row = client
        .query_one(
            "SELECT pg_catalog.pg_stat_get_db_numbackends(d.oid) = 1
            AND NOT EXISTS (SELECT FROM pg_catalog.pg_prepared_xacts p WHERE p.database = d.datname)
            AS alone
           FROM pg_catalog.pg_database d WHERE d.datname = pg_catalog.current_database()",
            &[],
        )
        .await?;
    column(&row, "alone")
}
