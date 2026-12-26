//! Persist destination changes under the same Application lock as publication.
//! A process with stale configuration can still read hosted history.
use super::Registry;
use crate::credentials::Vault;
use crate::hosted_git::external::{self, Destination, Network, Remote};
use crate::platform_db::{Client, DbError, FromRow, Prepared, Transaction, column};
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Active {
    remote: Remote,
    generation: String,
}

pub(super) enum Target<'a> {
    Hosted,
    External(&'a Active),
    Disabled,
}

impl Active {
    pub(super) fn destination(&self, application_id: i64, actor: &str) -> Destination {
        // The response owns these short strings independently of the registry.
        Destination {
            application_id,
            actor: actor.to_owned(),
            generation: self.generation.clone(),
            repository: self.remote.repository().to_owned(),
        }
    }
    pub(super) fn remote(&self) -> &Remote {
        &self.remote
    }
}

struct Accepted {
    revision: i64,
    sealed: Vec<u8>,
}

impl FromRow for Accepted {
    type Error = DbError;
    fn from_row(row: &tokio_postgres::Row) -> Result<Self, DbError> {
        Ok(Self {
            revision: column(row, "external_revision")?,
            sealed: column(row, "external_snapshot")?,
        })
    }
}

struct Comparison {
    unchanged: BTreeSet<i64>,
    replacement: Option<Vec<u8>>,
}

async fn compare(
    tx: &Transaction<'_>,
    vault: &Vault,
    bindings: &external::Bindings,
) -> Result<Comparison, DbError> {
    let namespace = super::ensure_git_namespace(tx).await?;
    let accepted = tx
        .query_opt(
            "SELECT external_revision, external_snapshot FROM hosted_git_store
         WHERE scope=0 AND external_revision IS NOT NULL",
            &[],
        )
        .await?
        .as_ref()
        .map(Accepted::from_row)
        .transpose()?;
    let revision = bindings.revision;
    let current: Vec<_> = bindings
        .remotes
        .iter()
        .map(|(&id, remote)| remote.comparison(id))
        .collect();
    let mut unchanged = BTreeSet::new();
    if let Some(accepted) = accepted {
        if revision < accepted.revision {
            return Err(DbError::unexpected("obsolete Git revision"));
        }
        // Open even for a higher revision that removes every binding. The
        // snapshot survives retirement of individual Application rows.
        let previous = vault
            .open_git_snapshot(&namespace, accepted.revision, &accepted.sealed)
            .ok_or_else(|| DbError::unexpected("cannot open Git snapshot"))?;
        // Each comparison includes the immutable id. At most 256 entries
        // per file; only the ids of matches leave this function.
        for (&id, comparison) in bindings.remotes.keys().zip(&current) {
            if previous.iter().any(|old| old.same(comparison)) {
                unchanged.insert(id);
            }
        }
        if revision == accepted.revision {
            if previous.len() != current.len() || unchanged.len() != current.len() {
                return Err(DbError::unexpected("conflicting Git revision"));
            }
            return Ok(Comparison {
                unchanged,
                replacement: None,
            });
        }
    }
    let sealed = vault
        .seal_git_snapshot(&namespace, revision, &current)
        .ok_or_else(|| DbError::unexpected("cannot seal Git snapshot"))?;
    Ok(Comparison {
        unchanged,
        replacement: Some(sealed),
    })
}

async fn activate(
    tx: &Transaction<'_>,
    id: i64,
    remote: Remote,
    comparison: &Comparison,
) -> Result<Option<Active>, DbError> {
    let row = tx
        .query_opt(
            "SELECT CASE WHEN retiring AND name=$2 THEN NULL ELSE name END AS stored
             FROM applications WHERE id=$1 FOR UPDATE",
            &[&id, &remote.application.as_str()],
        )
        .await?;
    // Retirement can already have deleted the binding or the whole row
    // while the name is being released. An expired Application cannot be
    // bound again.
    let Some(row) = row else {
        return Ok(None);
    };
    let Some(stored) = column::<Option<String>>(&row, "stored")? else {
        return Ok(None);
    };
    if stored == super::retention::quarantined(id, &remote.application) {
        return Ok(None);
    }
    if stored != remote.application.as_str() {
        return Err(DbError::unexpected("Git Application mismatch"));
    }
    let generation = record_destination(tx, id, remote.repository(), comparison).await?;
    Ok(Some(Active { remote, generation }))
}

async fn record_destination(
    tx: &Transaction<'_>,
    id: i64,
    repository: &str,
    comparison: &Comparison,
) -> Result<String, DbError> {
    if comparison.unchanged.contains(&id) {
        let row = tx.query_one(
            "SELECT generation FROM external_git_bindings WHERE application_id=$1 AND repository=$2",
            &[&id, &repository],
        ).await?;
        return column(&row, "generation");
    }
    let fresh = crate::random::hex::<16>()
        .map_err(|_| DbError::unexpected("no randomness for Git binding"))?;
    tx.execute(
        "INSERT INTO external_git_bindings (application_id, repository, generation)
         VALUES ($1, $2, $3) ON CONFLICT (application_id) DO UPDATE SET
         repository = excluded.repository, generation = excluded.generation",
        &[&id, &repository, &fresh],
    )
    .await?;
    Ok(fresh)
}

async fn disable_missing(tx: &Transaction<'_>, ids: &[i64]) -> Result<(), DbError> {
    tx.execute(
        "WITH missing AS (
            SELECT a.id FROM applications a JOIN external_git_bindings b ON b.application_id = a.id
            WHERE b.repository IS NOT NULL AND NOT (a.id = ANY($1)) ORDER BY a.id FOR UPDATE OF a
         ) UPDATE external_git_bindings SET repository = NULL
           WHERE application_id IN (SELECT id FROM missing)",
        &[&ids],
    )
    .await?;
    Ok(())
}

impl Registry {
    pub(crate) async fn configure_git(
        &self,
        network: Network,
        vault: Option<&Vault>,
    ) -> Result<(), DbError> {
        let Some(bindings) = external::load(network)
            .await
            .map_err(|_| DbError::unexpected("invalid Git bindings"))?
        else {
            // No file means this instance has no external write authority.
            return Ok(());
        };
        let vault = vault.ok_or_else(|| DbError::unexpected("Git bindings require a Vault"))?;
        let active = self
            .database
            .pool()
            .run(async move |client: &mut Client| {
                let tx = client.transaction().await?;
                // Serialize simultaneous starts, including two first bindings.
                tx.query_one("SELECT pg_advisory_xact_lock(2094488531) AS locked", &[])
                    .await?;
                let comparison = compare(&tx, vault, &bindings).await?;
                let ids: Vec<_> = bindings.remotes.keys().copied().collect();
                disable_missing(&tx, &ids).await?;
                let mut active = BTreeMap::new();
                for (id, remote) in bindings.remotes {
                    if let Some(binding) = activate(&tx, id, remote, &comparison).await? {
                        active.insert(id, binding);
                    }
                }
                // Take the store row lock last, as first hosted publication
                // takes its Application lock before binding the mount.
                if let Some(sealed) = comparison.replacement {
                    tx.execute("UPDATE hosted_git_store SET external_revision=$1, external_snapshot=$2 WHERE scope=0",
                        &[&bindings.revision, &sealed]).await?;
                }
                tx.commit().await?;
                Ok(active)
            })
            .await?;
        self.bindings
            .set(active)
            .map_err(|_| DbError::unexpected("Git bindings already loaded"))
    }

    pub(super) async fn target(&self, db: &impl Prepared, id: i64) -> Result<Target<'_>, DbError> {
        let Some(row) = db
            .query_opt(
                "SELECT CASE WHEN repository IS NOT NULL THEN generation END AS active
             FROM external_git_bindings WHERE application_id = $1",
                &[&id],
            )
            .await?
        else {
            return Ok(Target::Hosted);
        };
        let current: Option<String> = column(&row, "active")?;
        Ok(match self.bindings.get().and_then(|all| all.get(&id)) {
            Some(binding) if Some(&binding.generation) == current.as_ref() => {
                Target::External(binding)
            }
            _ => Target::Disabled,
        })
    }

    pub(super) async fn verified_source(
        &self,
        db: &impl Prepared,
        id: i64,
        tip: &str,
        actor: &str,
        receipt: Option<&str>,
    ) -> Result<bool, DbError> {
        let (repository, generation) = match self.target(db, id).await? {
            Target::Disabled => return Ok(false),
            Target::Hosted if receipt.is_none() => return Ok(true),
            Target::Hosted => (None, None),
            Target::External(binding) => {
                (Some(binding.remote.repository()), Some(&binding.generation))
            }
        };
        Ok(db
            .query_opt(
                "SELECT seq FROM hosted_git_pushes WHERE application_id = $1 AND git_commit = $2
             AND pushed_by = $3 AND receipt = $4 AND external_repository IS NOT DISTINCT FROM $5
             AND external_generation IS NOT DISTINCT FROM $6",
                &[&id, &tip, &actor, &receipt, &repository, &generation],
            )
            .await?
            .is_some())
    }
}
