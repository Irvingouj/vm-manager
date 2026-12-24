//! Persist destination changes under the same Application lock as publication.
//! A process with stale configuration can still read hosted history.
use super::Registry;
use crate::hosted_git::external::{self, Destination, Network, Remote};
use crate::platform_db::{Client, DbError, Prepared, Transaction, column};
use std::collections::BTreeMap;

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

async fn activate(
    tx: &Transaction<'_>,
    id: i64,
    remote: Remote,
) -> Result<Option<Active>, DbError> {
    let row = tx
        .query_one(
            "SELECT name FROM applications WHERE id=$1 FOR UPDATE",
            &[&id],
        )
        .await?;
    let stored: String = column(&row, "name")?;
    if stored == super::retention::quarantined(id, &remote.application) {
        return Ok(None);
    }
    if stored != remote.application.as_str() {
        return Err(DbError::unexpected("Git Application mismatch"));
    }
    let generation = record_destination(tx, id, remote.repository()).await?;
    Ok(Some(Active { remote, generation }))
}

async fn record_destination(
    tx: &Transaction<'_>,
    id: i64,
    repository: &str,
) -> Result<String, DbError> {
    let fresh = crate::random::hex::<16>()
        .map_err(|_| DbError::unexpected("no randomness for Git binding"))?;
    let row = tx
        .query_one(
            "INSERT INTO external_git_bindings AS b (application_id, repository, generation)
         VALUES ($1, $2, $3) ON CONFLICT (application_id) DO UPDATE SET
             repository = excluded.repository,
             generation = CASE WHEN b.repository = excluded.repository THEN b.generation
                               ELSE excluded.generation END
         RETURNING generation",
            &[&id, &repository, &fresh],
        )
        .await?;
    column(&row, "generation")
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
    pub(crate) async fn configure_git(&self, network: Network) -> Result<(), DbError> {
        let remotes = external::load(network)
            .await
            .map_err(|_| DbError::unexpected("invalid Git bindings"))?;
        let active = self
            .database
            .pool()
            .run(async move |client: &mut Client| {
                let tx = client.transaction().await?;
                // Serialize simultaneous starts, including two first bindings.
                tx.query_one("SELECT pg_advisory_xact_lock(2094488531) AS locked", &[])
                    .await?;
                let ids: Vec<_> = remotes.keys().copied().collect();
                disable_missing(&tx, &ids).await?;
                let mut active = BTreeMap::new();
                for (id, remote) in remotes {
                    if let Some(binding) = activate(&tx, id, remote).await? {
                        active.insert(id, binding);
                    }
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
