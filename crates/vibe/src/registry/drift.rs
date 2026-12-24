//! Select a page from one database snapshot. Read each pair separately
//! by immutable key so even a full page needs only two structures at once.

use std::sync::{Arc, LazyLock};

use tokio::sync::Semaphore;
use tokio_postgres::Row;

use super::{ApplicationName, Registry, rows::number_of};
use crate::platform_db::{Client, DbError, FromRow, column};
use crate::resource_name::ResourceName;
use crate::structure::{Fingerprint, snapshot};
use crate::version_number::VersionNumber;

pub(crate) struct Cursor {
    pub application: ApplicationName,
    pub resource: ResourceName,
}

pub(crate) struct Finding {
    pub application: ApplicationName,
    pub version: VersionNumber,
    pub resource: ResourceName,
    pub resource_id: i64,
    pub built: Fingerprint,
    pub current: Fingerprint,
}

impl FromRow for Finding {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let invalid = |_| DbError::unexpected("invalid structure fingerprint");
        Ok(Self {
            application: column(row, "application")?,
            version: VersionNumber::new(number_of(column(row, "number")?)?)
                .map_err(|_| DbError::unexpected("invalid serving Version"))?,
            resource: column(row, "resource")?,
            resource_id: column(row, "resource_id")?,
            built: Fingerprint::try_from(column::<String>(row, "built")?).map_err(invalid)?,
            current: Fingerprint::try_from(column::<String>(row, "current")?).map_err(invalid)?,
        })
    }
}

pub(crate) const PAGE: usize = 10;

impl Registry {
    pub(crate) async fn drift(
        &self,
        application: Option<&ApplicationName>,
        application_id: Option<i64>,
        after: Option<&Cursor>,
        limit_time: std::time::Duration,
    ) -> Result<Vec<Finding>, DbError> {
        let only = application.map(ApplicationName::as_str);
        let start = after.map_or("", |c| c.application.as_str());
        let resource = after.map_or("", |c| c.resource.as_str());
        let limit =
            i64::try_from(PAGE + 1).map_err(|_| DbError::unexpected("invalid drift page size"))?;
        // Before Storage, declarations omitted kind. Versions before
        // fingerprints have an empty structures object and produce no rows.
        self.database.pool().run(async |client: &mut Client| {
            let transaction = crate::platform_db::read_only_within(client, limit_time).await?;
            let rows = transaction.query(
                "SELECT a.name AS application, v.number, r.id AS resource_id,
                        r.name AS resource, s.value AS built, p.fingerprint AS current
                   FROM applications a
                   JOIN versions v ON v.application_id = a.id AND v.number = a.serving_version
                   CROSS JOIN LATERAL jsonb_each_text(v.structures) s
                   JOIN resources r ON r.name = s.key AND r.kind = 'postgres'
                   JOIN latest_pulls p ON p.resource_id = r.id
                  WHERE a.expires_at IS NULL AND ($1::text IS NULL OR a.name = $1)
                    AND ($5::bigint IS NULL OR a.id = $5)
                    AND (a.name COLLATE \"C\", r.name COLLATE \"C\") > ($2, $3)
                    AND v.declared_access->'resources'->r.name->>'access' IN ('structure', 'read', 'write')
                    AND coalesce(v.declared_access->'resources'->r.name->>'kind', 'postgres') = 'postgres'
                    AND s.value <> p.fingerprint
                  ORDER BY a.name COLLATE \"C\", r.name COLLATE \"C\" LIMIT $4",
                &[&only, &start, &resource, &limit, &application_id],
            ).await?;
            transaction.commit().await?;
            crate::platform_db::all(&rows)
        }).await
    }

    pub(crate) async fn compare(
        &self,
        finding: &Finding,
    ) -> Result<Option<snapshot::Summary>, DbError> {
        // Bound memory across requests, including workers whose callers
        // timed out. Never queue comparisons behind a busy installation.
        static PLACES: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(2)));
        let place = Arc::clone(&PLACES)
            .try_acquire_owned()
            .map_err(|_| DbError::unexpected("structure comparisons busy"))?;
        let pair = self
            .database
            .pool()
            .run(async |client: &mut Client| {
                Ok(client
                    .query_opt(
                        "SELECT b.snapshot AS built, c.snapshot AS current
                           FROM pulled_structures b JOIN pulled_structures c USING (resource_id)
                          WHERE b.resource_id = $1 AND b.fingerprint = $2 AND c.fingerprint = $3",
                        &[
                            &finding.resource_id,
                            &finding.built.as_str(),
                            &finding.current.as_str(),
                        ],
                    )
                    .await?)
            })
            .await?;
        let Some(row) = pair else { return Ok(None) };
        let mut workers = tokio::task::JoinSet::new();
        #[expect(
            clippy::disallowed_methods,
            reason = "owner: report JoinSet; bound: two snapshot pairs through worker exit"
        )]
        let _worker = workers.spawn_blocking(move || {
            let _place = place;
            Pair::from_row(&row)
        });
        let pair = workers
            .join_next()
            .await
            .ok_or_else(DbError::closed)?
            .map_err(|_| DbError::closed())??;
        Ok(Some(pair.0))
    }
}

struct Pair(snapshot::Summary);

impl FromRow for Pair {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        snapshot::compare(row.try_get("built")?, row.try_get("current")?)
            .map(Self)
            .map_err(|_| DbError::unexpected("invalid stored structure"))
    }
}
