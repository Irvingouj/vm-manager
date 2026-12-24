//! Drain one bounded outbox batch per turn. The installation login owns
//! both disposable connections; neither uses an expired role's password.
use super::known::Names;
use super::{OwnDatabases, SETUP_TIMEOUT, relay};
use crate::application_name::ApplicationName;
use crate::platform_db::{Client, DbError, FromRow, Ident, Transaction, column, sql};

impl OwnDatabases {
    /// Before readiness, revisit every unfinished claim, even after DROP.
    /// Bound the walk to the ids present at startup. Each page locks one
    /// Application for one pool operation. Never skip a busy row: a timeout
    /// or failed role change must stop startup.
    pub(crate) async fn close_pending_logins(&self) -> Result<(), DbError> {
        let last = self.last_pending_id().await?;
        let mut cursor = 0_i64;
        while cursor < last {
            let next = self
                .platform
                .pool()
                .run(async |client: &mut Client| {
                    let tx = client.transaction().await?;
                    let row = tx
                        .query_opt(
                            "SELECT a.id FROM applications a
                               JOIN own_databases o ON o.application_id = a.id
                              WHERE a.expires_at IS NOT NULL AND a.retiring AND a.name NOT LIKE ':%'
                                AND a.id > $1 AND a.id <= $2
                              ORDER BY a.id LIMIT 1 FOR UPDATE OF a",
                            &[&cursor, &last],
                        )
                        .await?;
                    let Some(row) = row else {
                        return Ok(None);
                    };
                    let number = column(&row, "id")?;
                    self.close_claimed_roles(&tx, number).await?;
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

    async fn last_pending_id(&self) -> Result<i64, DbError> {
        self.platform
            .pool()
            .run(async |client: &mut Client| {
                let row = client
                    .query_one(
                        "SELECT coalesce(max(a.id), 0) AS last_id FROM applications a
                          WHERE a.expires_at IS NOT NULL AND a.retiring AND a.name NOT LIKE ':%'",
                        &[],
                    )
                    .await?;
                column(&row, "last_id")
            })
            .await
    }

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
        if outbox
            && matches!(
                self.courier
                    .drain_once(client, names.number, application)
                    .await?,
                relay::Drain::Retry
            )
        {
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
        // Read the outbox in a *fresh* snapshot after the last writer exited.
        // A crash here is recovered by admit_installer on the next turn.
        if !alone(client).await?
            || (database.has_outbox(client).await? && relay::read_mark(client).await?.is_some())
        {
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
    Ready,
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
                Provision::Ready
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
                          WHERE a.id = $1 AND a.retiring) AS ready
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
        if matches!(self.ready, Provision::Ready) {
            return Ok(true); // A missing outbox is an error for a ready database.
        }
        // Provisioning may have stopped before the vm schema was installed.
        let row = client
            .query_one(
                "SELECT pg_catalog.to_regclass('vm.outbox') IS NOT NULL AS present",
                &[],
            )
            .await?;
        column(&row, "present")
    }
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
