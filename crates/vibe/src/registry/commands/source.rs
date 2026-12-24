//! All hosted reads and writes use the Application lock and a fresh
//! Contributor decision. Hold that lock across the bounded repository
//! operation so recovery and the expected-tip comparison see one state.
use std::collections::HashSet;

use bytes::Bytes;
use serde::{Deserialize, Serialize};
use tokio_postgres::Row;

use super::{Decision, Editor};
use crate::calendar::Timestamp;
use crate::hosted_git::{
    Access, Locked, Outcome, Problem, Request, Service, Snapshot, Tip, Work,
    external::{Publication, RefUpdate},
};
use crate::platform_db::{Client, DbError, FromRow, column};
use crate::registry::{contributor::Contributor, ensure_git_namespace, git_bindings::Target};

/// The digest covers the exact decoded publication, including expected tip
/// and external approval. User and Application are checked separately.
pub(crate) struct Attempt {
    pub request_id: String,
    pub digest: String,
    pub receipt: String,
}

impl Attempt {
    async fn prior(
        &self,
        editor: &Contributor<'_, '_>,
    ) -> Result<Option<Result<Outcome, Problem>>, DbError> {
        let tx = editor.transaction();
        // Different Applications can present the same request id concurrently.
        // Serialize them before any external effect. A hash collision only waits;
        // the lookup compares the full id and the full publication digest.
        tx.query_one(
            "SELECT pg_advisory_xact_lock(hashtextextended($1, 52))",
            &[&self.request_id],
        )
        .await?;
        let found = tx
            .query_opt(
                "SELECT CASE WHEN application_id=$2 AND pushed_by=$3 AND request_digest=$4
                         THEN receipt END AS prior
             FROM hosted_git_pushes WHERE request_id=$1",
                &[
                    &self.request_id,
                    &editor.id(),
                    &editor.actor(),
                    &self.digest,
                ],
            )
            .await?;
        let Some(row) = found else { return Ok(None) };
        let prior: Option<String> = column(&row, "prior")?;
        Ok(Some(prior.map(Outcome::Recovered).ok_or(Problem::Invalid)))
    }
}

pub(crate) struct History {
    pub pushes: Vec<Push>,
    pub destination: Option<Publication>,
}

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
                let editor = match self
                    .registry
                    .contributor(tx, self.name, self.user, self.id)
                    .await?
                {
                    Decision::Refused(why) => return Ok(Decision::Refused(why)),
                    Decision::Allowed(editor) => editor,
                };
                let result = operation(&editor).await?;
                // Directory Groups came from this sign-in. Check in-memory
                // platform Groups once more after a potentially slow RPC.
                let editor = match self
                    .registry
                    .contributor(editor.into_transaction(), self.name, self.user, self.id)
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

    pub(crate) async fn external(
        &self,
        tip: String,
        pack: Bytes,
        attempt: &Attempt,
        confirmation: String,
        domain: &str,
        update: &mut RefUpdate,
    ) -> Result<Decision<Result<Outcome, Problem>>, DbError> {
        // Finish offline validation before acquiring the publication lock and
        // taking the current Group membership. A disconnect ends the worker.
        let verified = self.registry.git.perform(Work::Verify { tip, pack }).await;
        self.source(async move |editor| {
            let (git_commit, pack) = match verified {
                Ok(Outcome::Checkout { git_commit, pack }) => (git_commit, pack),
                Err(problem) => return Ok(Err(problem)),
                _ => return Ok(Err(Problem::Invalid)),
            };
            let tx = editor.transaction();
            let Target::External(active) = self.registry.target(tx, editor.id()).await? else {
                return Ok(Err(Problem::External));
            };
            let destination = active.destination(editor.id(), editor.actor());
            if destination.confirmation(&self.registry.source_installation, domain, self.name, &git_commit) != confirmation {
                return Ok(Err(Problem::External));
            }
            if let Some(prior) = attempt.prior(editor).await? {
                return Ok(prior);
            }
            let remote = active.remote();
            match remote.advertised(&git_commit).await {
                Err(problem) => return Ok(Err(problem)),
                Ok(true) => (),
                Ok(false) => {
                    if !self.registry.still_contributes(editor).await? {
                        return Ok(Err(Problem::External));
                    }
                    if let Err(problem) = remote.create(&git_commit, pack, update).await {
                        return Ok(Err(problem));
                    }
                }
            }
            tx.execute(
                "INSERT INTO hosted_git_pushes (application_id, git_commit, pushed_by, receipt,
                                               external_repository, external_generation, request_id, request_digest)
                 VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
                &[
                    &editor.id(),
                    &git_commit,
                    &editor.actor(),
                    &attempt.receipt,
                    &destination.repository,
                    &destination.generation, &attempt.request_id, &attempt.digest,
                ],
            )
            .await?;
            Ok(Ok(Outcome::Published {
                tip: Tip {
                    git_commit,
                    new_pack: None,
                },
                reply: Bytes::new(),
            }))
        })
        .await
    }

    pub(crate) async fn git(
        self,
        request: Request,
        attempt: Option<&Attempt>,
    ) -> Result<Decision<Result<Outcome, Problem>>, DbError> {
        // Autocommit the namespace before any filesystem effect. Retrying
        // even a rolled-back first push finds the same private directory.
        let namespace = self
            .registry
            .database
            .pool()
            .run(async |client: &mut Client| ensure_git_namespace(client).await)
            .await?;
        // Commit ownership before Git can write even its first HEAD. The
        // actual operation takes fresh locks and checks standing again.
        match self.bind_repository(&namespace, &request).await? {
            Decision::Allowed(Ok(())) => (),
            Decision::Allowed(Err(problem)) => return Ok(Decision::Allowed(Err(problem))),
            Decision::Refused(why) => return Ok(Decision::Refused(why)),
        }
        let result = self.operation(&namespace, request, attempt).await?;
        if matches!(&result, Decision::Allowed(Ok(Outcome::Published { .. }))) {
            // The SQL commit is final. A failed eager installation (including
            // disconnect here) is retried before serving any subsequent RPC.
            let _recovery = self.operation(&namespace, Request::Reconcile, None).await;
        }
        Ok(result)
    }

    async fn bind_repository(
        &self,
        namespace: &str,
        request: &Request,
    ) -> Result<Decision<Result<(), Problem>>, DbError> {
        self.source(async |editor| {
            let tx = editor.transaction();
            if registered(editor, namespace).await? {
                return Ok(Ok(()));
            }
            if matches!(
                request,
                Request::Publish { .. } | Request::Receive(_) | Request::Discover(Service::Receive)
            ) && !matches!(self.registry.target(tx, editor.id()).await?, Target::Hosted)
            {
                return Ok(Err(Problem::External));
            }
            let root = tx
                .query_one(
                    "SELECT bound FROM hosted_git_store WHERE scope=0 AND namespace=$1 FOR UPDATE",
                    &[&namespace],
                )
                .await?;
            let access = if column::<bool>(&root, "bound")? {
                Access::FirstRepository
            } else {
                Access::FirstStore
            };
            let _locked = match self
                .registry
                .git
                .acquire(namespace, editor.id(), access)
                .await
            {
                Ok(locked) => locked,
                Err(problem) => return Ok(Err(problem)),
            };
            if access == Access::FirstStore {
                tx.execute("UPDATE hosted_git_store SET bound=true WHERE scope=0", &[])
                    .await?;
            }
            tx.execute(
                "INSERT INTO hosted_git_store (scope, namespace, bound) VALUES ($1,$2,true)",
                &[&editor.id(), &namespace],
            )
            .await?;
            Ok(Ok(()))
        })
        .await
    }

    async fn operation(
        &self,
        namespace: &str,
        request: Request,
        attempt: Option<&Attempt>,
    ) -> Result<Decision<Result<Outcome, Problem>>, DbError> {
        let repositories = &self.registry.git;
        self.source(async move |editor| {
            if matches!(request, Request::Publish { .. } | Request::Receive(_) | Request::Discover(Service::Receive))
                && !matches!(self.registry.target(editor.transaction(), editor.id()).await?, Target::Hosted)
            {
                return Ok(Err(Problem::External));
            }
            if let Some(attempt) = attempt && let Some(prior) = attempt.prior(editor).await? {
                return Ok(prior);
            }
            // A lost SQL session may release its row lock while the worker
            // is queued. Read the authoritative state only *after* taking
            // the filesystem lock, then transfer that lock to the worker.
            if !registered(editor, namespace).await? {
                return Ok(Err(Problem::Busy));
            }
            let locked = match repositories.acquire(namespace, editor.id(), Access::Existing).await {
                Ok(locked) => locked,
                Err(problem) => return Ok(Err(problem)),
            };
            let snapshot = match snapshot(editor, locked).await? {
                Ok(snapshot) => snapshot,
                Err(problem) => return Ok(Err(problem)),
            };
            let result = repositories.perform(Work::Hosted { snapshot, request }).await;
            if let Ok(Outcome::Published { tip, .. }) = &result {
                let native;
                let receipt = if let Some(attempt) = attempt {
                    &attempt.receipt
                } else {
                    native = crate::random::hex::<16>()
                        .map_err(|_| DbError::unexpected("no randomness for native push"))?;
                    &native
                };
                editor.transaction().execute(
                    "INSERT INTO hosted_git_pushes (application_id, git_commit, pushed_by, receipt, new_pack, request_id, request_digest)
                     VALUES ($1, $2, $3, $4, $5, $6, $7)",
                    &[&editor.id(), &tip.git_commit, &editor.actor(), &receipt, &tip.new_pack,
                      &attempt.map(|a| &a.request_id), &attempt.map(|a| &a.digest)],
                ).await?;
            }
            Ok(result)
        })
        .await
    }

    pub(crate) async fn pushes(self) -> Result<Decision<History>, DbError> {
        self.source(async |editor| {
            let destination = match self
                .registry
                .target(editor.transaction(), editor.id())
                .await?
            {
                Target::External(active) => Some(Publication::External(
                    active.destination(editor.id(), editor.actor()),
                )),
                Target::Disabled => Some(Publication::Disabled),
                Target::Hosted => None,
            };
            let pushes = editor
                .transaction()
                .query(
                    "SELECT git_commit, pushed_by, pushed_at FROM hosted_git_pushes h
                 WHERE h.application_id = $1 ORDER BY h.seq DESC LIMIT 50",
                    &[&editor.id()],
                )
                .await?
                .iter()
                .map(Push::from_row)
                .collect::<Result<_, _>>()?;
            Ok(History {
                pushes,
                destination,
            })
        })
        .await
    }
}

async fn registered(editor: &Contributor<'_, '_>, namespace: &str) -> Result<bool, DbError> {
    Ok(editor.transaction().query_opt(
        "SELECT 1 FROM hosted_git_store WHERE scope=$1 AND namespace=$2 AND bound AND NOT drained",
        &[&editor.id(), &namespace],
    ).await?.is_some())
}

async fn snapshot(
    editor: &Contributor<'_, '_>,
    locked: Locked,
) -> Result<Result<Snapshot, Problem>, DbError> {
    let tx = editor.transaction();
    let mut current = None;
    let mut ceiling = i64::MAX;
    let mut push_rows = 0usize;
    // Walk the (application_id, seq) index in descending order, one
    // bounded page at a time within the pool's operation deadline.
    loop {
        let page = tx
            .query(
                "SELECT seq, git_commit, new_pack FROM hosted_git_pushes h
             WHERE h.application_id = $1 AND h.external_repository IS NULL AND h.seq <= $2 ORDER BY h.seq DESC LIMIT 128",
                &[&editor.id(), &ceiling],
            )
            .await?;
        push_rows = match push_rows.checked_add(page.len()) {
            Some(count) => count,
            None => return Ok(Err(Problem::Busy)),
        };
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
            break;
        }
    }
    let mut refs = match locked.ref_scan(push_rows).await {
        Ok(refs) => refs,
        Err(problem) => return Ok(Err(problem)),
    };
    loop {
        let batch = match refs.next_batch().await {
            Ok(Some(batch)) => batch,
            Ok(None) => break,
            Err(problem) => return Ok(Err(problem)),
        };
        if !check_ref_batch(editor, batch.as_slice()).await? {
            return Ok(Err(Problem::Busy));
        }
    }
    drop(refs);
    Ok(Ok(Snapshot { locked, current }))
}

async fn check_ref_batch(
    editor: &Contributor<'_, '_>,
    commits: &[String],
) -> Result<bool, DbError> {
    let rows = editor
        .transaction()
        .query(
            "SELECT DISTINCT h.git_commit AS git_commit FROM hosted_git_pushes h
              WHERE h.application_id = $1 AND h.external_repository IS NULL
                AND h.git_commit = ANY ($2)",
            &[&editor.id(), &commits],
        )
        .await?;
    let mut registered = HashSet::with_capacity(rows.len());
    for row in &rows {
        registered.insert(column::<String>(row, "git_commit")?);
    }
    Ok(commits.iter().all(|commit| registered.contains(commit)))
}
