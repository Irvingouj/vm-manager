//! Application Secrets (ADR 0043). Only metadata leaves the management
//! interface. A call reads one current row, never a value cached by a Version.

use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;

use crate::application_name::ApplicationName;
use crate::credentials::Vault;
use crate::credentials::secret::{Secret, digest};
use crate::outbound::target::Target;
use crate::outbound::{Program, request, wire};
use crate::platform_db::{self, Client, DbError, FromRow, PlatformDatabase, column};
use crate::resource_name::{MAX_NAMES, SecretName};
use crate::serving::Verifier;

pub(crate) const MAX_BYTES: usize = 4096;
const WAIT: Duration = Duration::from_secs(10);

fn row_limit() -> i64 {
    i64::try_from(MAX_NAMES).unwrap_or(i64::MAX)
}

pub(crate) fn valid(value: &[u8]) -> bool {
    (1..=MAX_BYTES).contains(&value.len()) && value.iter().all(u8::is_ascii_graphic)
}

words! {
    #[derive(clap::ValueEnum)]
    SecretKind {
        Bearer => "bearer",
        ApiKey => "api-key",
    }
}
sql_words!(SecretKind, "an unknown Application Secret scheme");

#[derive(Serialize, Deserialize)]
pub(crate) struct Binding {
    pub name: SecretName,
    pub host: String,
    pub kind: SecretKind,
}

impl Binding {
    fn bound(&self, id: i64) -> [u8; 32] {
        // No field can contain LF: a number, a checked name, the exact
        // canonical outbound host (also checked on use), and an enum word.
        digest(&format!(
            "vm: Application Secret\n{id}\n{}\n{}\n{}",
            self.name.as_str(),
            self.host,
            self.kind.word()
        ))
    }
}

impl FromRow for Binding {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            name: column(row, "name")?,
            host: column(row, "host")?,
            kind: column(row, "kind")?,
        })
    }
}

struct Stored {
    application_id: i64,
    binding: Binding,
    sealed: Vec<u8>,
}

impl FromRow for Stored {
    type Error = DbError;

    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            application_id: column(row, "application_id")?,
            binding: Binding::from_row(row)?,
            sealed: column(row, "sealed")?,
        })
    }
}

pub(crate) enum Change<'a> {
    Set(&'a Binding, Secret),
    Remove(&'a SecretName),
}

#[derive(Clone, Copy)]
pub(crate) enum Changed {
    Done,
    AlreadyAbsent,
    MissingApplication,
    NoKey,
    Full,
    NoRandomness,
}

pub struct Secrets {
    database: Arc<PlatformDatabase>,
    vault: Option<Arc<Vault>>,
    verifier: Verifier,
}

impl Secrets {
    async fn run<T>(
        &self,
        operation: impl AsyncFnOnce(&mut Client) -> Result<T, DbError>,
    ) -> Result<T, DbError> {
        tokio::time::timeout(WAIT, self.database.pool().run(operation))
            .await
            .map_err(|_| DbError::timed_out("accessing Application Secrets", WAIT))?
    }

    pub(crate) async fn list(&self, app: &ApplicationName) -> Result<Vec<Binding>, DbError> {
        self.run(async |client: &mut Client| {
            let tx = platform_db::read_only_within(client, WAIT).await?;
            let rows = tx
                .query(
                    "SELECT s.name, s.host, s.kind FROM application_secrets s
                     JOIN applications a ON a.id = s.application_id
                     WHERE a.expires_at IS NULL AND a.name = $1 ORDER BY s.name COLLATE \"C\" LIMIT $2",
                    &[&app.as_str(), &row_limit()],
                )
                .await?;
            tx.commit().await?;
            rows.iter().map(Binding::from_row).collect()
        })
        .await
    }

    pub(crate) async fn change(
        &self,
        app: &ApplicationName,
        change: Change<'_>,
    ) -> Result<Changed, DbError> {
        self.run(async move |client: &mut Client| {
            let tx = client.transaction().await?;
            tx.batch_execute(platform_db::statement_timeout(WAIT).sql())
                .await?;
            // Serialize writers per Application, even for two new names at
            // the last free place. The count sees the preceding commit.
            let Some(row) = tx
                .query_opt(
                    "SELECT id FROM applications WHERE expires_at IS NULL AND name = $1 FOR UPDATE",
                    &[&app.as_str()],
                )
                .await?
            else {
                return Ok(Changed::MissingApplication);
            };
            let id: i64 = column(&row, "id")?;
            let changed = match change {
                Change::Remove(name) => {
                    let removed = tx.execute(
                        "DELETE FROM application_secrets WHERE application_id = $1 AND name = $2",
                        &[&id, &name.as_str()],
                    )
                    .await?;
                    if removed == 0 { Changed::AlreadyAbsent } else { Changed::Done }
                }
                Change::Set(binding, value) => {
                    let Some(vault) = &self.vault else {
                        return Ok(Changed::NoKey);
                    };
                    let Some(sealed) = vault.application_secrets.seal(&value, &binding.bound(id))
                    else {
                        return Ok(Changed::NoRandomness);
                    };
                    let written = tx.execute(
                        "INSERT INTO application_secrets (application_id, name, host, kind, sealed)
                         SELECT $1, $2, $3, $4, $5
                         WHERE (SELECT count(*) FROM application_secrets
                                WHERE application_id = $1 AND name <> $2) < $6
                         ON CONFLICT (application_id, name) DO UPDATE
                         SET host = excluded.host, kind = excluded.kind, sealed = excluded.sealed",
                        &[&id, &binding.name.as_str(), &binding.host, &binding.kind, &sealed, &row_limit()],
                    )
                    .await?;
                    if written == 0 {
                        return Ok(Changed::Full);
                    }
                    Changed::Done
                }
            };
            tx.commit().await?;
            Ok(changed)
        })
        .await
    }

    /// No connection to the service is made until this succeeds. A missing
    /// key, a bad row and a request to another host all give the same answer.
    async fn authentication(
        &self,
        destination: &wire::Destination,
        message: &wire::Message<'_>,
        name: &SecretName,
    ) -> Option<wire::Authentication> {
        if !destination.installation()
            || !message.subject.declares_secret(&self.verifier, name)
            || message
                .headers
                .iter()
                .any(|(header, _)| request::credential(header) || header == wire::API_KEY)
        {
            return None;
        }
        let app = message.subject.application();
        let host = destination.authority();
        let vault = self.vault.as_ref()?;
        let stored = self
            .run(async |client: &mut Client| {
                let tx = platform_db::read_only_within(client, WAIT).await?;
                let row = tx
                    .query_opt(
                        "SELECT s.application_id, s.name, s.host, s.kind, s.sealed
                         FROM application_secrets s JOIN applications a ON a.id = s.application_id
                         WHERE a.expires_at IS NULL AND a.name = $1 AND s.name = $2 AND s.host = $3",
                        &[&app.as_str(), &name.as_str(), &host],
                    )
                    .await?;
                tx.commit().await?;
                row.as_ref().map(Stored::from_row).transpose()
            })
            .await
            .ok()??;
        if Some(stored.application_id) != message.subject.declared().application_id
            || stored.binding.host != host
            || stored.binding.name != *name
        {
            return None;
        }
        let value = vault
            .application_secrets
            .open(&stored.sealed, &stored.binding.bound(stored.application_id))?;
        if !valid(value.expose().as_bytes()) {
            return None;
        }
        Some(match stored.binding.kind {
            SecretKind::Bearer => wire::Authentication::Bearer(value.into_hidden()),
            SecretKind::ApiKey => wire::Authentication::ApiKey(value.into_hidden()),
        })
    }
}

/// The configured network and credential store are paired once at
/// assembly. Management can neither open a value nor change that pairing.
pub(crate) struct Sender {
    secrets: Arc<Secrets>,
    network: Arc<wire::Network>,
}

impl Sender {
    pub(crate) fn new(
        database: Arc<PlatformDatabase>,
        vault: Option<Arc<Vault>>,
        verifier: Verifier,
        network: wire::Network,
    ) -> Self {
        Self {
            secrets: Arc::new(Secrets {
                database,
                vault,
                verifier,
            }),
            network: Arc::new(network),
        }
    }

    pub(crate) fn management(&self) -> Arc<Secrets> {
        Arc::clone(&self.secrets)
    }

    pub(crate) fn program(&self) -> &Program {
        self.network.program()
    }

    pub(crate) fn check(&self, target: Target) -> Result<Hop, wire::Denied> {
        let destination = self.network.check(target)?;
        Ok(Hop {
            destination,
            secrets: Arc::clone(&self.secrets),
        })
    }
}

/// One use of an allowed destination, including a fresh binding lookup
/// for the exact request when authentication is required.
pub(crate) struct Hop {
    destination: wire::Destination,
    secrets: Arc<Secrets>,
}

pub(crate) enum Refused {
    Secret,
    Network(wire::Failure),
}

impl Hop {
    pub(crate) fn authority(&self) -> &str {
        self.destination.authority()
    }

    pub(crate) async fn send(
        self,
        message: wire::Message<'_>,
        binding: Option<&SecretName>,
        overall: Instant,
    ) -> Result<wire::Head, Refused> {
        let authentication = match binding {
            Some(name) => Some(
                self.secrets
                    .authentication(&self.destination, &message, name)
                    .await
                    .ok_or(Refused::Secret)?,
            ),
            None => None,
        };
        self.destination
            .send(message, authentication, overall)
            .await
            .map_err(Refused::Network)
    }
}
