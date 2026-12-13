//! Claim, start, renew and settle. Selection and recovery hold the queue
//! lock. Starting and renewing must also wait for the individual row.

use std::sync::Arc;

use super::*;
use crate::jobs::{Deferral, Event, Input, ResultOfRun};
use crate::tool_credentials::Digest;

const LEASE: Duration = Duration::from_secs(20);

pub(crate) enum Start<'a> {
    Begun {
        event: Event,
        user: User,
        pinned: opening::Pinned<'a>,
    },
    Obsolete,
    AuthorityEnded,
    Denied(opening::Refusal),
    Deferred(Deferral),
}

struct Fence {
    id: JobId,
    lease: LeaseId,
}

pub(crate) struct Claim {
    fence: Fence,
    observed: Observed,
    pub application: ApplicationName,
    pub user: UserId,
    pub authority: Authority,
    pub groups: Vec<String>,
    input: Arc<Input>,
}

impl FromRow for Claim {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        let observed = Observed::from_row(row)?;
        let fence = Fence {
            id: JobId::try_from(column::<String>(row, "id")?)
                .map_err(|_| DbError::unexpected("a Job's id"))?,
            lease: LeaseId::try_from(column::<String>(row, "lease")?)
                .map_err(|_| DbError::unexpected("a Job's lease"))?,
        };
        let (authority, groups) = match (
            column::<Option<i64>>(row, "session_id")?,
            column::<Option<Vec<u8>>>(row, "tool_digest")?,
            column::<Option<Vec<String>>>(row, "stand_in_groups")?,
        ) {
            (Some(id), None, None) if id > 0 => (Authority::Session(id), Vec::new()),
            (None, Some(bytes), None) => {
                let digest = bytes
                    .try_into()
                    .map_err(|_| DbError::unexpected("a Job's digest"))?;
                (Authority::Tool(Digest::stored(digest)), Vec::new())
            }
            (None, None, Some(groups)) => (Authority::StandIn, groups),
            _ => return Err(DbError::unexpected("a Job's sign-in")),
        };
        let payload_json: String = column(row, "payload_json")?;
        if !super::valid_payload(&payload_json) {
            return Err(DbError::unexpected("a Job's payload"));
        }
        Ok(Self {
            fence,
            observed,
            application: column(row, "application")?,
            user: UserId::from_owned(column(row, "user_id")?)
                .map_err(|_| DbError::unexpected("a Job's User"))?,
            authority,
            groups,
            input: Arc::new(Input {
                name: column(row, "name")?,
                payload_json,
            }),
        })
    }
}

/// A row selected under lock can be blocked by primary key even when
/// its Job id, binding or lease is damaged. Never let it win every poll.
struct Selected {
    seq: i64,
    claim: Option<Claim>,
}

impl FromRow for Selected {
    type Error = DbError;

    fn from_row(row: &Row) -> Result<Self, DbError> {
        Ok(Self {
            seq: column(row, "seq")?,
            claim: Claim::from_row(row).ok(),
        })
    }
}

impl Selected {
    async fn checked(self, tx: &Transaction<'_>) -> Result<Option<Claim>, DbError> {
        if self.claim.is_none() {
            tx.execute(
                "UPDATE jobs SET state=$2, reason=$3, next_at=NULL, check_after=NULL,
                   lease=NULL, lease_until=NULL, outcome=CASE WHEN outcome=$4 THEN $2 ELSE outcome END
                 WHERE seq=$1",
                &[&self.seq, &State::Blocked, &crate::jobs::Reason::Access, &State::Running],
            ).await?;
        }
        Ok(self.claim)
    }
}

/// A worker keeps the reservation through settlement. Only a refreshed
/// User matching the original identity can present it to Ingress.
pub(crate) struct Dispatch<'a> {
    claim: &'a Claim,
    user: User,
}

impl<'d> Dispatch<'d> {
    pub(crate) fn application(&self) -> &ApplicationName {
        &self.claim.application
    }

    pub(crate) fn user(&self) -> &User {
        &self.user
    }

    pub(crate) async fn open<'a>(
        self,
        opening: opening::Opening<'a>,
    ) -> Result<CheckedDispatch<'a, 'd>, opening::Denied<Self>> {
        match opening.job(self.application(), &self.user).await {
            Ok(pinned) => Ok(CheckedDispatch {
                dispatch: self,
                pinned,
            }),
            Err(reason) => Err(opening::Denied {
                reason,
                source: self,
            }),
        }
    }
}

/// Neither another request's pin nor a caller-supplied User can be
/// substituted between admission and the locked decision.
pub(crate) struct CheckedDispatch<'a, 'd> {
    dispatch: Dispatch<'d>,
    pinned: opening::Pinned<'a>,
}

impl<'a> CheckedDispatch<'a, '_> {
    pub(crate) async fn begin(self, database: &PlatformDatabase, request: &RequestId) -> Start<'a> {
        let Self {
            dispatch: Dispatch { claim, user },
            pinned,
        } = self;
        if !pinned.serving().declared.jobs.contains(&claim.input.name) {
            return Start::Denied(opening::Refusal::Missing);
        }
        let Ok(fresh) = crate::random::uuid().map(RunId::from) else {
            return Start::Deferred(Deferral::Dispatch);
        };
        // Selection observed the due time in Postgres. A later management
        // write changes the revision and makes this decision obsolete.
        // The request record shares the id's Arc with this attempt.
        let Ok(running) =
            claim
                .observed
                .workflow
                .dispatch(claim.observed.now, fresh, request.clone())
        else {
            return Start::Obsolete;
        };
        let Some(attempt) = running.into_attempt() else {
            return Start::Obsolete;
        };
        // The pool or the outer timeout can drop this future during any
        // await. Keep the active operation outside it so a timed-out live
        // check and an unanswered commit have distinct meanings.
        let mut failure = Deferral::Dispatch;
        let result = within(database, async |client: &mut Client| {
            let tx = client.transaction().await?;
            tx.batch_execute(platform_db::statement_timeout(WAIT).sql()).await?;
            failure = Deferral::Authorization;
            let Some(locked) = claim.authority.lock(&tx, &user).await? else {
                return Ok(Start::AuthorityEnded);
            };
            failure = Deferral::Dispatch;
            if locked.changed.is_some() {
                // Admit the new membership from scratch on the next check.
                return Ok(Start::Deferred(Deferral::Dispatch));
            }
            // Use one post-lock instant for the reservation and the
            // authority. A missing eligible row means the claim lost its
            // right to start, independently of the sign-in's lifetime.
            let decision = tx.query_opt(
                concat!(include_str!("../live_lease.sql"),
                    ", eligible AS MATERIALIZED (
                        SELECT seq, ($9::timestamptz IS NULL OR $9 > checked_at) AS authorized
                        FROM held WHERE revision=$3 AND state=$10 AND ended_at IS NULL
                    ), started AS (
                        UPDATE jobs SET state=$4, run_id=$5, attempt=$6, request=$7, outcome=$4, reason=NULL,
                            scheduled_at=$8, retry=false, next_at=NULL, check_after=NULL
                        WHERE seq=(SELECT seq FROM eligible WHERE authorized)
                        RETURNING seq
                    )
                    SELECT authorized FROM eligible WHERE NOT authorized OR EXISTS (SELECT FROM started)"),
                &[&claim.fence.id.as_str(), &claim.fence.lease.as_str(), &claim.observed.revision.stored(),
                  &State::Running, &attempt.run_id().as_str(), &attempt.number().number(),
                  &attempt.request_id().as_str(), &attempt.scheduled(), &locked.expires_at, &State::Queued],
            ).await?;
            let Some(row) = decision else { return Ok(Start::Obsolete) };
            if !column::<bool>(&row, "authorized")? {
                return Ok(Start::AuthorityEnded);
            }
            // Both rows are now locked. Dropping the transaction rolls back
            // the provisional start and leaves this attempt unspent.
            let current = match pinned.current(&user) {
                Ok(serving) => serving,
                Err(refused) => return Ok(Start::Denied(refused)),
            };
            if !current.declared.jobs.contains(&claim.input.name) {
                return Ok(Start::Denied(opening::Refusal::Missing));
            }
            if current.version != pinned.serving().version {
                return Ok(Start::Deferred(Deferral::Dispatch));
            }
            tx.commit().await?;
            Ok(Start::Begun { event: Event { input: Arc::clone(&claim.input), attempt }, user, pinned })
        }).await;
        result.unwrap_or(Start::Deferred(failure))
    }
}

impl Claim {
    pub(crate) fn for_user(&self, user: User) -> Option<Dispatch<'_>> {
        (user.id == self.user).then_some(Dispatch { claim: self, user })
    }

    pub(crate) async fn take(database: &PlatformDatabase) -> Result<Option<Self>, DbError> {
        within(database, async |client: &mut Client| {
            // The common idle path takes no lock and writes nothing.
            if client.query_opt(
                "SELECT 1 AS waiting WHERE
                    EXISTS (SELECT FROM jobs WHERE next_at <= now() AND lease IS NULL
                            AND (check_after IS NULL OR check_after <= now()))
                 OR EXISTS (SELECT FROM jobs WHERE lease_until <= now())
                 OR EXISTS (SELECT FROM jobs WHERE lease IS NULL AND ended_at <= now() - $1::interval)",
                &[&KEEP],
            ).await?.is_none() { return Ok(None); }
            let tx = writing(client).await?;
            tx.execute(
                "DELETE FROM jobs WHERE seq IN (SELECT j.seq FROM jobs j
                    WHERE j.lease IS NULL AND j.ended_at <= now() - $1::interval
                    ORDER BY j.ended_at LIMIT 128)",
                &[&KEEP],
            ).await?;
            // Recover one interrupted worker per turn. A crash after
            // begin counts as a failed attempt, even on the final try.
            if let Some(row) = tx.query_opt(
                "SELECT seq, id, lease, revision, application, user_id, tool_digest, session_id, stand_in_groups,
                        every_seconds, state, run_id, attempt, request, outcome, scheduled_at, name, payload_json,
                        next_at, check_after, ended_at, reason, retry, TRUE AS occupied, clock_timestamp() AS observed
                 FROM jobs j WHERE lease_until <= now() AND state=$1
                 ORDER BY j.lease_until LIMIT 1 FOR UPDATE",
                &[&State::Running],
            ).await? && let Some(claim) = Selected::from_row(&row)?.checked(&tx).await? {
                claim.complete(&tx, &claim.observed, ResultOfRun::Failed).await?;
            }
            tx.execute(
                "UPDATE jobs SET lease=NULL, lease_until=NULL, reason=NULL,
                    outcome=CASE WHEN outcome=$1 THEN $2 ELSE outcome END
                 WHERE lease_until <= now() AND state<>$1",
                &[&State::Running, &State::Failed],
            ).await?;
            let Ok(lease) = LeaseId::fresh() else { return Ok(None) };
            let row = tx.query_opt(
                "UPDATE jobs SET lease=$1, lease_until=clock_timestamp() + $2::interval
                 WHERE seq=(SELECT j.seq FROM jobs j WHERE j.state=$3 AND j.lease IS NULL AND j.next_at <= now()
                             AND (j.check_after IS NULL OR j.check_after <= now())
                             ORDER BY j.next_at, j.seq LIMIT 1 FOR UPDATE)
                   AND (SELECT count(*) FROM jobs WHERE lease_until IS NOT NULL) < 4
                 RETURNING seq, id, lease, revision, application, user_id, tool_digest, session_id, stand_in_groups,
                           every_seconds, name, payload_json, state, run_id, attempt, request, outcome,
                           scheduled_at, next_at, check_after, ended_at, reason, retry, FALSE AS occupied, clock_timestamp() AS observed",
                &[&lease.as_str(), &Interval(LEASE), &State::Queued],
            ).await?;
            let claim = match row {
                Some(row) => Selected::from_row(&row)?.checked(&tx).await?,
                None => None,
            };
            tx.commit().await?;
            Ok(claim)
        }).await
    }

    pub(crate) async fn extend(&self, database: &PlatformDatabase) -> Result<bool, DbError> {
        within(database, async |client: &mut Client| {
            Ok(client
                .execute(
                    // Management may have changed the revision while
                    // the worker still occupies an installation place.
                    concat!(
                        include_str!("../live_lease.sql"),
                        "UPDATE jobs SET lease_until=clock_timestamp() + $3::interval
                         WHERE seq=(SELECT seq FROM held)"
                    ),
                    &[
                        &self.fence.id.as_str(),
                        &self.fence.lease.as_str(),
                        &Interval(LEASE),
                    ],
                )
                .await?
                == 1)
        })
        .await
    }

    pub(crate) async fn finish(
        &self,
        database: &PlatformDatabase,
        result: ResultOfRun,
    ) -> Result<(), DbError> {
        within(database, async |client: &mut Client| {
            let tx = writing(client).await?;
            // A lost reply to a committed start must go through recovery.
            let held = tx
                .query_opt(
                    concat!(
                        include_str!("../live_lease.sql"),
                        "SELECT held.*, TRUE AS occupied, checked_at AS observed FROM held
                     WHERE NOT $3 OR state<>$4"
                    ),
                    &[
                        &self.fence.id.as_str(),
                        &self.fence.lease.as_str(),
                        &matches!(result, ResultOfRun::Later(_) | ResultOfRun::Obsolete),
                        &State::Running,
                    ],
                )
                .await?;
            if let Some(row) = held {
                let revision = Revision::new(column(&row, "revision")?)
                    .ok_or_else(|| DbError::unexpected("a Job's revision"))?;
                if revision != self.observed.revision || matches!(result, ResultOfRun::Obsolete) {
                    // This lease still occupies a place but no longer
                    // owns the schedule. Only settle its outstanding run.
                    tx.execute(
                        "UPDATE jobs SET lease=NULL, lease_until=NULL,
                            outcome=CASE WHEN outcome=$3 THEN coalesce($4, outcome) ELSE outcome END
                         WHERE id=$1 AND lease=$2",
                        &[
                            &self.fence.id.as_str(),
                            &self.fence.lease.as_str(),
                            &State::Running,
                            &result.outcome(),
                        ],
                    )
                    .await?;
                } else {
                    self.complete(&tx, &Observed::from_row(&row)?, result)
                        .await?;
                }
            }
            tx.commit().await?;
            Ok(())
        })
        .await
    }

    async fn complete(
        &self,
        tx: &Transaction<'_>,
        observed: &Observed,
        result: ResultOfRun,
    ) -> Result<(), DbError> {
        let next = observed
            .workflow
            .finish(result, observed.now)
            .map_err(|_| DbError::unexpected("a Job's completion"))?;
        let outcome = observed
            .workflow
            .running()
            .and_then(|_| next.settled_outcome(result));
        let written = tx
            .execute(
                "UPDATE jobs SET lease=NULL, lease_until=NULL, state=$4, reason=$5,
               check_after=$6, next_at=$7, retry=$8, outcome=coalesce($9, outcome), ended_at=$10,
               payload_json=CASE WHEN $10::timestamptz IS NULL THEN payload_json END,
               stand_in_groups=CASE WHEN $10::timestamptz IS NULL THEN stand_in_groups END,
               session_id=CASE WHEN $10::timestamptz IS NULL THEN session_id END,
               tool_digest=CASE WHEN $10::timestamptz IS NULL THEN tool_digest END
             WHERE id=$1 AND lease=$2 AND revision=$3",
                &[
                    &self.fence.id.as_str(),
                    &self.fence.lease.as_str(),
                    &self.observed.revision.stored(),
                    &next.state(),
                    &next.reason(),
                    &next.check_after(),
                    &next.next_at(),
                    &next.retry(),
                    &outcome,
                    &next.ended_at(),
                ],
            )
            .await?;
        if written == 1 && next.ended_at().is_some() {
            trim(tx, &self.application, &self.user).await?;
        }
        Ok(())
    }
}
