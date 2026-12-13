//! Application Secrets (ADR 0043). Only metadata leaves the management
//! interface. A call reads one current row, never a value cached by a Version.

use std::sync::Arc;
use std::time::Duration;

use hyper::header::{AUTHORIZATION, HeaderName, HeaderValue};
use serde::{Deserialize, Serialize};

use crate::application_name::ApplicationName;
use crate::bounded::AtMost;
use crate::credentials::Vault;
use crate::credentials::secret::{Secret, digest};
use crate::platform_db::{self, Client, DbError, FromRow, PlatformDatabase, column};
use crate::resource_name::ResourceName;

pub(crate) const MAX_NAMES: usize = 32;
pub(crate) const MAX_BYTES: usize = 4096;
const WAIT: Duration = Duration::from_secs(10);
pub(crate) const API_KEY: HeaderName = HeaderName::from_static("x-api-key");

fn row_limit() -> i64 {
    i64::try_from(MAX_NAMES).unwrap_or(i64::MAX)
}

type NameList = AtMost<MAX_NAMES, ResourceName>;

/// A Version's declarations, preserving order and an explicitly empty list.
/// Only an omitted field means `None`: JSON null is not a list.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "NameList")]
pub(crate) struct Names(Option<Vec<ResourceName>>);

#[derive(Debug, thiserror::Error)]
#[error("duplicate Secret name")]
pub(crate) struct DuplicateName;

impl TryFrom<NameList> for Names {
    type Error = DuplicateName;

    fn try_from(AtMost(names): NameList) -> Result<Self, DuplicateName> {
        let mut seen = std::collections::BTreeSet::new();
        if names.iter().any(|name| !seen.insert(name)) {
            return Err(DuplicateName);
        }
        Ok(Self(Some(names)))
    }
}

impl Names {
    pub(crate) fn absent(&self) -> bool {
        self.0.is_none()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.as_ref().is_none_or(Vec::is_empty)
    }

    pub(crate) fn contains(&self, name: &ResourceName) -> bool {
        self.0
            .as_ref()
            .is_some_and(|declared| declared.contains(name))
    }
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
    pub name: ResourceName,
    pub host: String,
    pub kind: SecretKind,
}

impl Binding {
    fn bound(&self, id: i64) -> [u8; 32] {
        // No field can contain LF: a number, a checked name, the exact
        // canonical outbound host (also checked on use), and an enum word.
        digest(&format!(
            "vm: Application Secret\n{id}\n{}\n{}\n{}",
            self.name,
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
    Remove(&'a ResourceName),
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
}

impl Secrets {
    pub(crate) fn new(database: Arc<PlatformDatabase>, vault: Option<Arc<Vault>>) -> Self {
        Self { database, vault }
    }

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
                     WHERE a.name = $1 ORDER BY s.name COLLATE \"C\" LIMIT $2",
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
                    "SELECT id FROM applications WHERE name = $1 FOR UPDATE",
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
    pub(crate) async fn header(
        &self,
        app: &ApplicationName,
        name: &ResourceName,
        host: &str,
    ) -> Option<(HeaderName, HeaderValue)> {
        let vault = self.vault.as_ref()?;
        let stored = self
            .run(async |client: &mut Client| {
                let tx = platform_db::read_only_within(client, WAIT).await?;
                let row = tx
                    .query_opt(
                        "SELECT s.application_id, s.name, s.host, s.kind, s.sealed
                         FROM application_secrets s JOIN applications a ON a.id = s.application_id
                         WHERE a.name = $1 AND s.name = $2 AND s.host = $3",
                        &[&app.as_str(), &name.as_str(), &host],
                    )
                    .await?;
                tx.commit().await?;
                row.as_ref().map(Stored::from_row).transpose()
            })
            .await
            .ok()??;
        if stored.binding.host != host || stored.binding.name != *name {
            return None;
        }
        let value = vault
            .application_secrets
            .open(&stored.sealed, &stored.binding.bound(stored.application_id))?;
        let text = value.expose();
        if !valid(text.as_bytes()) {
            return None;
        }
        match stored.binding.kind {
            SecretKind::Bearer => Some((AUTHORIZATION, value.bearer()?)),
            SecretKind::ApiKey => {
                let mut header = HeaderValue::from_str(text).ok()?;
                header.set_sensitive(true);
                Some((API_KEY, header))
            }
        }
    }
}
