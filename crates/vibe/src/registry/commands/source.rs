//! All hosted reads and writes use the Application lock and a fresh
//! Contributor decision. Hold that lock across the bounded repository
//! operation so recovery and the expected-tip comparison see one state.
use serde::{Deserialize, Serialize};
use tokio_postgres::Row;

use super::{Decision, Editor};
use crate::calendar::Timestamp;
use crate::hosted_git::{Locked, Outcome, Problem, Request, Snapshot, Tip};
use crate::platform_db::{Client, DbError, FromRow, column};
use crate::registry::contributor::Contributor;

#[derive(Serialize, Deserialize)]
pub(crate) struct Push {
    pub git_commit: String,
    pub pushed_by: String,
    pub pushed_at: Timestamp,
}

impl FromRow for Push {
    type Error = DbError;
    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            git_commit: column(row, "git_commit")?,
            pushed_by: column(row, "pushed_by")?,
            pushed_at: column(row, "pushed_at")?,
        })
    }
}

struct Entry {
    seq: i64,
    tip: Tip,
}

impl FromRow for Entry {
    type Error = DbError;
    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            seq: column(row, "seq")?,
            tip: Tip {
                git_commit: column(row, "git_commit")?,
                new_pack: column(row, "new_pack")?,
            },
        })
    }
}

impl Editor<'_> {
    async fn source<T>(
        &self,
        operation: impl AsyncFnOnce(&Contributor<'_, '_>) -> Result<T, DbError>,
    ) -> Result<Decision<T>, DbError> {
        self.registry
            .database
            .pool()
            .run(async |client: &mut Client| {
                let tx = client.transaction().await?;
                let editor = match self.registry.contributor(tx, self.name, self.user).await? {
                    Decision::Refused(why) => return Ok(Decision::Refused(why)),
                    Decision::Allowed(editor) => editor,
                };
                let result = operation(&editor).await?;
                // Directory Groups came from this sign-in. Check in-memory
                // platform Groups once more after a potentially slow RPC.
                let editor = match self
                    .registry
                    .contributor(editor.into_transaction(), self.name, self.user)
                    .await?
                {
                    Decision::Refused(why) => return Ok(Decision::Refused(why)),
                    Decision::Allowed(editor) => editor,
                };
                editor.into_transaction().commit().await?;
                Ok(Decision::Allowed(result))
            })
            .await
    }

    pub(crate) async fn git(
        self,
        request: Request,
        receipt: Option<String>,
    ) -> Result<Decision<Result<Outcome, Problem>>, DbError> {
        // Autocommit the namespace before any filesystem effect. Retrying
        // even a rolled-back first push finds the same private directory.
        let namespace = self.registry.database.pool().run(namespace).await?;
        let result = self.operation(&namespace, request, receipt).await?;
        if matches!(&result, Decision::Allowed(Ok(Outcome::Published { .. }))) {
            // The SQL commit is final. A failed eager installation (including
            // disconnect here) is retried before serving any subsequent RPC.
            let _recovery = self.operation(&namespace, Request::Reconcile, None).await;
        }
        Ok(result)
    }

    async fn operation(
        &self,
        namespace: &str,
        request: Request,
        receipt: Option<String>,
    ) -> Result<Decision<Result<Outcome, Problem>>, DbError> {
        let repositories = &self.registry.git;
        self.source(async move |editor| {
            // A lost SQL session may release its row lock while the worker
            // is queued. Read the authoritative state only *after* taking
            // the filesystem lock, then transfer that lock to the worker.
            let locked = match Locked::acquire(namespace, editor.id()).await {
                Ok(locked) => locked,
                Err(problem) => return Ok(Err(problem)),
            };
            let snapshot = match snapshot(editor, locked).await? {
                Ok(snapshot) => snapshot,
                Err(problem) => return Ok(Err(problem)),
            };
            let result = repositories.perform(snapshot, request).await;
            if let Ok(Outcome::Published { tip, .. }) = &result {
                let Some(receipt) = receipt else {
                    return Ok(Err(Problem::Invalid));
                };
                editor.transaction().execute(
                    "INSERT INTO hosted_git_pushes (application_id, git_commit, pushed_by, receipt, new_pack)
                     VALUES ($1, $2, $3, $4, $5)",
                    &[&editor.id(), &tip.git_commit, &editor.actor(), &receipt, &tip.new_pack],
                ).await?;
            }
            Ok(result)
        })
        .await
    }

    pub(crate) async fn pushes(self) -> Result<Decision<Vec<Push>>, DbError> {
        self.source(async |editor| {
            editor
                .transaction()
                .query(
                    "SELECT git_commit, pushed_by, pushed_at FROM hosted_git_pushes h
                 WHERE h.application_id = $1 ORDER BY h.seq DESC LIMIT 50",
                    &[&editor.id()],
                )
                .await?
                .iter()
                .map(Push::from_row)
                .collect()
        })
        .await
    }
}

async fn namespace(client: &mut Client) -> Result<String, DbError> {
    if let Some(row) = client
        .query_opt("SELECT namespace FROM hosted_git_store", &[])
        .await?
    {
        return column(&row, "namespace");
    }
    let candidate = crate::random::hex::<16>()
        .map_err(|_| DbError::unexpected("no randomness for Git storage"))?;
    client
        .execute(
            "INSERT INTO hosted_git_store (namespace) VALUES ($1) ON CONFLICT DO NOTHING",
            &[&candidate],
        )
        .await?;
    let namespace = client
        .query_one("SELECT namespace FROM hosted_git_store", &[])
        .await?;
    column(&namespace, "namespace")
}

async fn snapshot(
    editor: &Contributor<'_, '_>,
    locked: Locked,
) -> Result<Result<Snapshot, Problem>, DbError> {
    let tx = editor.transaction();
    let mut current = None;
    let mut ceiling = i64::MAX;
    // Walk the (application_id, seq) index in descending order, one
    // bounded page at a time within the pool's operation deadline.
    loop {
        let page = tx
            .query(
                "SELECT seq, git_commit, new_pack FROM hosted_git_pushes h
             WHERE h.application_id = $1 AND h.seq <= $2 ORDER BY h.seq DESC LIMIT 128",
                &[&editor.id(), &ceiling],
            )
            .await?;
        for row in &page {
            let Entry { seq, tip } = Entry::from_row(row)?;
            ceiling = seq
                .checked_sub(1)
                .ok_or_else(|| DbError::unexpected("invalid Git push sequence"))?;
            if current.is_none() {
                current = Some(tip);
            } else if let Some(hash) = tip.new_pack
                && let Err(problem) = locked.check_installed(&hash).await
            {
                return Ok(Err(problem));
            }
        }
        if page.len() < 128 {
            return Ok(Ok(Snapshot { locked, current }));
        }
    }
}
